//! Local enrollment is an explicit operation by the logged-in owner. A remote
//! agent instead brings a short-lived grant and proves its own local key.
use super::*;
use std::io::IsTerminal;
use war_client::{AgentPrompt, Config, agent_label};
use war_identity::{StoreError, decode_agent_pass, verify_agent_pass};

fn owner_place(ctx: &Ctx, config: &Config) -> Result<Place> {
    let name = ctx
        .global
        .workspace
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .ok_or_else(|| Error::usage("name the local workspace with --workspace NAME"))?;
    let Some(saved) = crate::session::saved_workspace(config, name, ctx.global.profile.as_deref())?
    else {
        if ctx.global.profile.is_some()
            && crate::session::saved_workspace(config, name, None)?.is_some()
        {
            // A named agent can use the saved address but never the owner's credentials.
            return Err(owner_only());
        }
        return Err(Error::new(
            Code::NotConfigured,
            "sign in to this workspace on this machine first, or use a one-time agent prompt",
        ));
    };
    ctx.pinned_place(config, saved, &saved.identity)
}

fn profile(name: &str) -> Result<ProfileName> {
    let profile: ProfileName = name.to_ascii_lowercase().parse()?;
    if profile.as_str() == "default" {
        return Err(Error::usage("choose a separate agent profile"));
    }
    Ok(profile)
}

fn owner_only() -> Error {
    Error::new(
        Code::Denied,
        "only a signed-in person can add agents. On another machine, use a one-time agent prompt",
    )
}

pub(super) async fn add(
    ctx: &Ctx,
    names: Vec<String>,
    grant: Grant,
    existing_only: bool,
) -> Result<Out> {
    if std::env::var_os("WAR_INBOX_KIND").is_some() {
        return Err(owner_only());
    }
    let place = owner_place(ctx, &ctx.config.load()?)?;
    AgentPrompt::validate(&place.workspace_id, &place.endpoint).map_err(Error::usage)?;
    let mut profiles = Vec::new();
    for name in names {
        let p = profile(&name)?;
        if p == place.identity {
            return Err(Error::usage(
                "choose a different profile from the workspace owner",
            ));
        }
        if !profiles.contains(&p) {
            profiles.push(p);
        }
    }
    if profiles.len() > 1 && ctx.global.op_id.is_some() {
        return Err(Error::usage("--op-id applies to a single agent"));
    }
    let store = keys()?;
    let owner = store.load(&place.identity)?;
    if owner.kind() != ActorKind::Human {
        return Err(owner_only());
    }
    let conn = ctx
        .connect(&place, owner, Start::Authenticate, Mode::Once)
        .await?;
    let s = Session::new(conn, place).await?;
    if !s.people.me.is_human() {
        return Err(owner_only());
    }
    // Check every requested profile before granting access to any of them.
    let mut ready = Vec::new();
    for p in profiles {
        let key = match store.load(&p) {
            Ok(key) if key.kind() == ActorKind::Agent => Some(key),
            Ok(_) => {
                return Err(Error::new(
                    Code::Conflict,
                    format!("profile {p} is a person's key"),
                ));
            }
            Err(StoreError::ProfileNotFound(_)) if !existing_only => None,
            Err(e) => return Err(e.into()),
        };
        let existing = s
            .people
            .identities
            .iter()
            .find(|i| key.as_ref().is_some_and(|k| &i.public == k.public()));
        if let Some(i) = existing {
            if i.kind != ActorKind::Agent
                || !i.is_active(s.now())
                || i.member_id != s.people.me.member_id
            {
                return Err(Error::new(
                    Code::Conflict,
                    format!("{p} is revoked, expired or registered to another account"),
                ));
            }
        } else if s.people.identities.iter().any(|i| {
            i.member_id == s.people.me.member_id
                && i.kind == ActorKind::Agent
                && i.is_active(s.now())
                && i.label.eq_ignore_ascii_case(p.as_str())
        }) {
            return Err(Error::new(
                Code::Conflict,
                format!(
                    "{p} already has a different key in this workspace. Use the original machine or a different profile"
                ),
            ));
        }
        ready.push((p, key, existing.is_some()));
    }
    // ensure_key reopens the store for each write. Do not keep a stale snapshot
    // alive alongside it on backends that flush their state on drop.
    drop(store);
    let mut agents = Vec::new();
    let mut human = String::new();
    for (p, key, already) in ready {
        let result = add_one(ctx, &s, p.clone(), key, already, grant.clone()).await;
        let row = result.map_err(|mut e| {
            e.message = format!("{p}: {}", e.message);
            if !agents.is_empty() {
                e.message
                    .push_str(" Earlier agents connected. It is safe to repeat this command.");
            }
            e
        })?;
        let status = if already {
            "Already connected"
        } else {
            "Connected"
        };
        human += &format!(
            "{status} {p} to {}.\n  {}\n",
            line(&s.welcome.workspace.name),
            row["resume"].as_str().unwrap_or_default()
        );
        agents.push(row);
    }
    Ok(Out::new(
        json!({"workspace":s.welcome.workspace, "endpoint":s.place.endpoint,"agents":agents}),
        human,
    ))
}

async fn add_one(
    ctx: &Ctx,
    s: &Session,
    identity: ProfileName,
    key: Option<PrivateIdentity>,
    already: bool,
    grant: Grant,
) -> Result<Value> {
    let key = match key {
        Some(key) => key,
        None => ensure_key(&identity, ActorKind::Agent)?.0,
    };
    let id = key.public().id.clone();
    if !already {
        let command = delegate(
            s,
            key.public().clone(),
            agent_label(identity.as_str()),
            grant,
        );
        let ack = s.command(&ctx.op_id(), command).await?;
        if ack.event.activity.kind != ActivityKind::IdentityAuthorized
            || ack.event.activity.subject_id != id
        {
            return Err(Error::new(
                Code::Conflict,
                "that operation ID was used for another change",
            ));
        }
    }
    let place = Place {
        identity,
        ..s.place.clone()
    };
    let client = ctx
        .connect(&place, key, Start::Authenticate, Mode::Once)
        .await?;
    let agent = Session::new(client, place).await?;
    if agent.welcome.identity.kind != ActorKind::Agent
        || agent.welcome.identity.member_id != s.people.me.member_id
        || agent.welcome.identity.public.id != id
    {
        return Err(owner_only());
    }
    let inbox = inbox::page(&agent.client, false, None, None).await?;
    let resume = format!(
        "war --json --profile={} --workspace={} --endpoint='{}' agent resume --id={id}",
        agent.place.identity, s.place.workspace_id, s.place.endpoint
    );
    Ok(
        json!({"profile":agent.place.identity.as_str(),"identity_id":id,"already_connected":already,
        "capabilities":agent.welcome.identity.capabilities,"expires_at":agent.welcome.identity.expires_at,
        "inbox_count":inbox.items.len(),"more":inbox.next.is_some(),"resume":resume}),
    )
}

pub(super) async fn invite(ctx: &Ctx, profile: Option<&str>, grant: Grant) -> Result<Out> {
    let place = ctx.place()?;
    if profile == Some(place.identity.as_str()) || std::env::var_os("WAR_INBOX_KIND").is_some() {
        return Err(Error::usage(
            "choose a separate profile for a new agent outside a wake run",
        ));
    }
    let owner = keys()?.load(&place.identity)?;
    if owner.kind() != ActorKind::Human {
        return Err(owner_only());
    }
    let s = ctx.session().await?;
    if !s.people.me.is_human()
        || s.welcome.identity.public != *owner.public()
        || place.workspace_id != s.place.workspace_id
        || place.endpoint != s.place.endpoint
    {
        return Err(owner_only());
    }
    let now = s.now();
    let pass = owner.sign_agent_pass(AgentPass {
        id: new_id(),
        workspace_id: place.workspace_id.clone(),
        authority: place.endpoint.authority().into(),
        owner: owner.public().clone(),
        member_id: s.people.me.member_id.clone(),
        issued_at: now,
        capabilities: if grant.capabilities.is_empty() {
            Capability::all()
        } else {
            grant.capabilities.into_iter().map(Into::into).collect()
        },
        agent_expires_at: grant.expires.map(|d| now.saturating_add(millis(d))),
    })?;
    let prompt = AgentPrompt::one_time(&pass, &place.endpoint, profile).map_err(Error::usage)?;
    Ok(Out::new(
        json!({"workspace_id":place.workspace_id,"endpoint":place.endpoint,"profile":prompt.profile,
        "valid_until":pass.grant.valid_until(),"capabilities":pass.grant.capabilities,"agent_expires_at":pass.grant.agent_expires_at,
        "prompt":prompt.text}),
        prompt.text,
    ))
}

pub(super) async fn connect(ctx: &Ctx) -> Result<Out> {
    let (Some(name), Some(id), Some(url)) = (
        &ctx.global.profile,
        &ctx.global.workspace,
        &ctx.global.endpoint,
    ) else {
        return Err(Error::usage(
            "use the --profile, --workspace ID and --endpoint from the setup prompt",
        ));
    };
    if !is_valid_op_id(id) || ctx.global.op_id.is_some() || std::io::stdin().is_terminal() {
        return Err(Error::usage(
            "use the workspace ID and pass the one-time setup code on stdin",
        ));
    }
    let place = Place {
        workspace_id: id.clone(),
        endpoint: Endpoint::parse(url)?,
        identity: profile(name)?,
    };
    let pass = decode_agent_pass(&input::read(Path::new("-"), 4096)?)?;
    verify_agent_pass(&pass, id, place.endpoint.authority(), pass.grant.issued_at)?;
    let (key, _) = ensure_key(&place.identity, ActorKind::Agent)?;
    let fingerprint = key.public().id.clone();
    let member = pass.grant.member_id.clone();
    let start = Start::EnrollAgent {
        pass: Box::new(pass),
        label: agent_label(place.identity.as_str()),
    };
    let client = ctx.connect(&place, key, start, Mode::Once).await?;
    let agent = Session::new(client, place).await?;
    if agent.welcome.identity.member_id != member {
        return Err(owner_only());
    }
    let mut out = connected_agent(&agent, &fingerprint).await?;
    ctx.remember(&agent.place, &agent.welcome.workspace.name, false)?;
    out.data["endpoint"] = json!(agent.place.endpoint);
    Ok(out)
}
