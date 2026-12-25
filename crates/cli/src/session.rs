//! Which key, workspace and server a command uses, and the connection to it.

use crate::args::Global;
use crate::output::{Code, Error, Result};
use crate::people::People;
use std::sync::Arc;
use war_client::{
    Ack, Client, Config, ConfigStore, ConnectOptions, Endpoint, Mode, Profile, Start, new_id,
};
use war_core::{Command, Id, Invite, Millis, TaskDetail, is_valid_id, is_valid_op_id};
use war_identity::{IdentityStore, PrivateIdentity, ProfileName};
use war_protocol::{Query, QueryResult, Welcome};

pub struct Ctx {
    pub global: Global,
    pub config: ConfigStore,
}

/// Everything needed to open a connection.
#[derive(Clone)]
pub struct Place {
    pub workspace_id: Id,
    pub identity: ProfileName,
    pub endpoint: Endpoint,
}

impl Place {
    pub fn link(&self, destination: war_client::Destination) -> String {
        war_client::Location::new(&self.endpoint, &self.workspace_id, destination).to_string()
    }

    /// A pasted link never changes where the CLI authenticates.
    pub fn destination(&self, reference: &str) -> Result<Option<war_client::Destination>> {
        if !reference.contains("://") {
            return Ok(None);
        }
        let Some(link) = war_client::Location::parse(reference) else {
            return Err(Error::usage("invalid War Room link"));
        };
        if !link.matches(&self.endpoint, &self.workspace_id) {
            return Err(Error::usage(
                "this link belongs to a different workspace or server",
            ));
        }
        Ok(Some(link.destination))
    }
}

impl Ctx {
    pub fn new(global: Global) -> Result<Self> {
        if global
            .op_id
            .as_deref()
            .is_some_and(|id| !is_valid_op_id(id))
        {
            return Err(Error::usage(
                "--op-id needs 16 to 48 letters, digits, '-' or '_'; use a UUID",
            ));
        }
        Ok(Self {
            global,
            config: ConfigStore::open()?,
        })
    }

    /// The caller's operation ID, or a new one.
    pub fn op_id(&self) -> Id {
        self.global.op_id.clone().unwrap_or_else(new_id)
    }

    /// The key for commands that do not need a workspace.
    pub fn profile_name(&self) -> Result<ProfileName> {
        if let Some(name) = &self.global.profile {
            return Ok(name.parse()?);
        }
        let config = self.config.load()?;
        let active = config
            .profiles
            .iter()
            .find(|p| Some(&p.id) == config.active.as_ref());
        Ok(active.map_or("default", |p| &p.identity).parse()?)
    }

    pub fn endpoint(&self, profile: Option<&Profile>) -> Result<Endpoint> {
        match &self.global.endpoint {
            Some(url) => Ok(Endpoint::parse(url)?),
            None => Ok(self.config.load()?.endpoint(profile)?),
        }
    }

    pub fn pinned_place(&self, config: &Config, saved: &Profile, identity: &str) -> Result<Place> {
        let endpoint = config.saved_endpoint(saved)?;
        if let Some(url) = &self.global.endpoint
            && Endpoint::parse(url)? != endpoint
        {
            return Err(Error::usage(
                "this workspace is saved on a different server",
            ));
        }
        Ok(Place {
            identity: identity.parse()?,
            workspace_id: saved.workspace_id.clone(),
            endpoint,
        })
    }

    /// Applies `--workspace` and `--profile` to the configuration.
    pub fn place(&self) -> Result<Place> {
        let config = self.config.load()?;
        let found = choose(
            &config,
            self.global.workspace.as_deref(),
            self.global.profile.as_deref(),
        )?;
        if let Some(p) = found {
            let (workspace_id, identity) = (p.workspace_id.clone(), p.identity.parse()?);
            return Ok(Place {
                workspace_id,
                identity,
                endpoint: self.endpoint(Some(p))?,
            });
        }
        // An agent enrolled on this Mac can use the owner's saved workspace
        // address without adding another entry to the desktop workspace picker.
        // Never copy the key selection or switch the server along with the name.
        if let (Some(name), Some(identity)) = (&self.global.workspace, &self.global.profile)
            && let Some(saved) = saved_workspace(&config, name, None)?
        {
            return self.pinned_place(&config, saved, identity);
        }
        // Lets an automated environment work from variables alone, without any configuration.
        match &self.global.workspace {
            Some(id) if is_valid_id(id) && is_valid_op_id(id) => Ok(Place {
                workspace_id: id.clone(),
                identity: self.profile_name()?,
                endpoint: self.endpoint(None)?,
            }),
            Some(name) => Err(Error::new(
                Code::NotConfigured,
                format!("no workspace {name:?} on this device"),
            )),
            None => Err(Error::new(
                Code::NotConfigured,
                "no workspace is selected; use `war join`, `war workspace create` or --workspace",
            )),
        }
    }

    pub async fn connect(
        &self,
        place: &Place,
        key: PrivateIdentity,
        start: Start,
        mode: Mode,
    ) -> Result<Client> {
        let mut options = ConnectOptions::new(
            place.endpoint.clone(),
            place.workspace_id.clone(),
            Arc::new(key),
        );
        options.timeout = self.global.timeout;
        options.start = start;
        options.mode = mode;
        Ok(Client::connect(options).await?)
    }

    /// Signs in to the selected workspace.
    pub async fn sign_in(&self) -> Result<(Client, Place)> {
        let place = self.place()?;
        let key = keys()?.load(&place.identity)?;
        let client = self
            .connect(&place, key, Start::Authenticate, Mode::Once)
            .await?;
        Ok((client, place))
    }

    /// Signs in to the selected workspace and reads who is in it.
    pub async fn session(&self) -> Result<Session> {
        let (client, place) = self.sign_in().await?;
        Session::new(client, place).await
    }

    /// Remembers a workspace. `activate` makes it the one that commands use.
    pub fn remember(&self, place: &Place, name: &str, activate: bool) -> Result<()> {
        self.config.update(|config| {
            if !activate
                && config.profiles.iter().any(|p| {
                    p.workspace_id == place.workspace_id
                        && p.identity == place.identity.as_str()
                        && !config.saved_endpoint(p).is_ok_and(|e| e == place.endpoint)
                })
            {
                return Err(war_client::Error::Config(
                    "that profile already uses this workspace ID on another server".into(),
                ));
            }
            let same = |p: &&Profile| {
                p.workspace_id == place.workspace_id && p.identity == place.identity.as_str()
            };
            let mut profile = config
                .profiles
                .iter()
                .find(same)
                .cloned()
                .unwrap_or_else(|| {
                    let taken = |name: &str| config.profiles.iter().any(|p| p.name == name);
                    let mut unique = name.to_owned();
                    if taken(&unique) {
                        unique = format!("{name} ({})", place.identity);
                    }
                    if taken(&unique) {
                        unique = format!("{name} ({})", place.workspace_id);
                    }
                    Profile::new(&unique, &place.workspace_id, place.identity.as_str(), None)
                });
            profile.endpoint = Some(place.endpoint.clone());
            if activate {
                config.active = Some(profile.id.clone());
            }
            config.insert(profile)
        })?;
        Ok(())
    }
}

/// Resolve the address even if a local agent has no separate shortcut.
/// An ambiguous name or an ambiguous owner must never pick a server or key.
pub fn saved_workspace<'a>(
    config: &'a Config,
    name: &str,
    owner: Option<&str>,
) -> Result<Option<&'a Profile>> {
    let mut matches = config.profiles.iter().filter(|p| {
        (p.id == name || p.workspace_id == name || p.name.eq_ignore_ascii_case(name))
            && owner.is_none_or(|id| id == p.identity)
    });
    let Some(mut saved) = matches.next() else {
        return Ok(None);
    };
    let endpoint = config.saved_endpoint(saved)?;
    let mut multiple = false;
    for other in matches {
        if saved.workspace_id != other.workspace_id || config.saved_endpoint(other)? != endpoint {
            return Err(Error::usage(
                "more than one workspace matches. Use the exact workspace ID and profile",
            ));
        }
        multiple |= saved.identity != other.identity;
        if other.identity == "default" {
            saved = other;
        }
    }
    if multiple && saved.identity != "default" {
        return Err(Error::usage(
            "several local profiles match. Use the workspace name or name its owner with --profile",
        ));
    }
    Ok(Some(saved))
}

/// `None` if nothing matches. The active workspace wins, then the `default` key; otherwise never guess,
/// because the profiles on one device can belong to a person and to agents.
pub fn choose<'a>(
    config: &'a Config,
    workspace: Option<&str>,
    identity: Option<&str>,
) -> Result<Option<&'a Profile>> {
    let matches = |p: &&Profile| {
        workspace.is_none_or(|w| [&p.workspace_id, &p.name, &p.id].iter().any(|v| *v == w))
            && identity.is_none_or(|i| p.identity == i)
    };
    let found: Vec<&Profile> = config.profiles.iter().filter(matches).collect();
    let mut preferred = found
        .iter()
        .filter(|p| Some(&p.id) == config.active.as_ref());
    if let Some(active) = preferred.next() {
        return Ok(Some(active));
    }
    match found[..] {
        [] => Ok(None),
        [only] => Ok(Some(only)),
        _ => {
            let default: Vec<_> = found.iter().filter(|p| p.identity == "default").collect();
            match (workspace, &default[..]) {
                (Some(_), [only]) => Ok(Some(only)),
                _ => Err(Error::new(
                    Code::NotConfigured,
                    "several workspaces match; use --workspace and --profile, or `war workspace select`",
                )),
            }
        }
    }
}

/// The OS keychain. A development build can use a file instead, so that tests never touch real keys.
pub fn keys() -> Result<IdentityStore> {
    #[cfg(feature = "insecure-loopback")]
    if let Some(path) = std::env::var("WAR_DEV_KEYSTORE")
        .ok()
        .filter(|p| !p.is_empty())
    {
        let store = keyring_core::sample::Store::new_with_backing(&path)
            .map_err(|e| Error::new(Code::NotConfigured, format!("WAR_DEV_KEYSTORE: {e}")))?;
        return Ok(IdentityStore::with_backend(store, format!("{path}.lock")));
    }
    Ok(IdentityStore::open()?)
}

/// An authenticated one-shot connection.
pub struct Session {
    pub client: Client,
    pub place: Place,
    pub welcome: Arc<Welcome>,
    pub people: People,
    pub invites: Vec<Invite>,
}

impl Session {
    // ponytail: every command reads the member list for names. It is bounded (1,000 keys); if that round
    // trip becomes noticeable, let the server send names with its replies.
    pub(crate) async fn new(client: Client, place: Place) -> Result<Self> {
        let welcome = client
            .welcome()
            .ok_or_else(|| Error::new(Code::Internal, "no welcome from the server"))?;
        let QueryResult::Members {
            members,
            identities,
            invites,
        } = client.query(Query::Members).await?
        else {
            return Err(unexpected());
        };
        let people = People {
            me: welcome.identity.actor(),
            members,
            identities,
        };
        Ok(Self {
            client,
            place,
            welcome,
            people,
            invites,
        })
    }

    pub fn now(&self) -> Millis {
        self.client.server_now()
    }

    pub async fn command(&self, op_id: &str, command: Command) -> Result<Ack> {
        // Every failure names the operation, so that the caller can repeat exactly this one.
        self.client
            .command_with_id(op_id, command)
            .await
            .map_err(|e| Error {
                op_id: Some(op_id.to_owned()),
                ..e.into()
            })
    }

    /// The task with its newest entries only. Long histories have more; see [`Session::whole_task`].
    pub async fn task(&self, reference: &str) -> Result<TaskDetail> {
        use war_client::Destination::*;
        let task = match self.place.destination(reference)? {
            None => reference.to_owned(),
            Some(Task(n) | Revision(n, _) | Entry(n, _)) => format!("#{n}"),
            Some(Project(_)) => return Err(Error::usage("expected a task link")),
        };
        match self.client.query(Query::Task { task }).await? {
            QueryResult::Task(detail) => Ok(detail),
            _ => Err(unexpected()),
        }
    }

    /// The task with its complete history, oldest first.
    pub async fn whole_task(&self, reference: &str) -> Result<TaskDetail> {
        let mut detail = self.task(reference).await?;
        while let Some(before) = detail.older.take() {
            let query = Query::TaskHistory {
                task_id: detail.task.id.clone(),
                before,
            };
            let QueryResult::Task(page) = self.client.query(query).await? else {
                return Err(unexpected());
            };
            detail.submissions.splice(..0, page.submissions);
            detail.reviews.splice(..0, page.reviews);
            detail.questions.splice(..0, page.questions);
            detail.comments.splice(..0, page.comments);
            detail.older = page.older;
        }
        Ok(detail)
    }

    /// Commands need the ID. Only a task number costs a query.
    pub async fn task_id(&self, reference: &str) -> Result<Id> {
        if is_valid_op_id(reference) {
            return Ok(reference.to_owned());
        }
        Ok(self.task(reference).await?.task.id)
    }

    /// A project by ID, or by name if exactly one project has it. Active projects win over archived ones.
    pub async fn project_id(&self, reference: &str) -> Result<Id> {
        let destination = self.place.destination(reference)?;
        let reference = match &destination {
            None => reference,
            Some(war_client::Destination::Project(id)) => id.as_str(),
            Some(_) => return Err(Error::usage("expected a project link")),
        };
        let QueryResult::Projects { projects } = self
            .client
            .query(Query::Projects {
                include_archived: true,
            })
            .await?
        else {
            return Err(unexpected());
        };
        if projects.iter().any(|p| p.id == reference) {
            return Ok(reference.to_owned());
        }
        if destination.is_some() {
            return Err(Error::usage("project not found"));
        }
        let named = |archived: bool| {
            let same = |name: &str| name.to_lowercase() == reference.to_lowercase();
            let found = projects
                .iter()
                .filter(|p| p.archived_at.is_some() == archived && same(&p.name));
            found.map(|p| p.id.clone()).collect::<Vec<_>>()
        };
        let mut found = named(false);
        if found.is_empty() {
            found = named(true);
        }
        match found.len() {
            0 => Err(Error::new(
                Code::NotFound,
                format!("no project {reference:?}; see `war projects`"),
            )),
            1 => Ok(found.remove(0)),
            _ => Err(Error::usage(format!(
                "{reference:?} is ambiguous; use one of these IDs: {}",
                found.join(", ")
            ))),
        }
    }
}

pub fn unexpected() -> Error {
    Error::new(
        Code::Internal,
        "the server answered with something else; run `war update`",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrollment_requires_one_saved_workspace_and_one_owner() {
        let mut config = Config::default();
        for (name, identity) in [("One", "claude"), ("Two", "codex")] {
            config
                .insert(Profile::new(name, "w1", identity, None))
                .unwrap();
        }
        assert!(saved_workspace(&config, "w1", None).is_err());
        config
            .insert(Profile::new("Studio", "w1", "default", None))
            .unwrap();
        assert_eq!(
            saved_workspace(&config, "w1", None)
                .unwrap()
                .unwrap()
                .identity,
            "default"
        );
        config
            .insert(Profile::new("STUDIO", "w2", "default", None))
            .unwrap();
        assert!(saved_workspace(&config, "studio", None).is_err());
        config
            .insert(Profile::new(
                "Other",
                "w1",
                "other",
                Some(Endpoint::parse("wss://elsewhere.invalid").unwrap()),
            ))
            .unwrap();
        assert!(saved_workspace(&config, "w1", None).is_err());
        assert_eq!(
            saved_workspace(&config, "w1", Some("default"))
                .unwrap()
                .unwrap()
                .name,
            "Studio"
        );
    }

    #[test]
    fn an_agent_profile_is_never_picked_by_accident() {
        let mut config = Config::default();
        for (name, workspace, identity) in [
            ("Lab", "w1", "default"),
            ("Lab (bot)", "w1", "bot"),
            ("Home", "w2", "default"),
        ] {
            config
                .insert(Profile::new(name, workspace, identity, None))
                .unwrap();
        }
        let pick = |c: &Config, w, i| {
            choose(c, w, i)
                .map(|p| p.map(|p| p.name.clone()))
                .map_err(|e| e.code)
        };
        assert_eq!(pick(&config, None, None), Err(Code::NotConfigured));
        assert_eq!(
            pick(&config, None, Some("bot")),
            Ok(Some("Lab (bot)".into()))
        );
        assert_eq!(pick(&config, Some("w1"), None), Ok(Some("Lab".into())));
        assert_eq!(pick(&config, Some("w2"), Some("bot")), Ok(None));
        assert_eq!(pick(&config, Some("lab"), Some("bot")), Ok(None));
        assert_eq!(
            saved_workspace(&config, "lab", None)
                .unwrap()
                .unwrap()
                .workspace_id,
            "w1"
        );
        config.active = Some(config.profiles[2].id.clone());
        assert_eq!(pick(&config, None, None), Ok(Some("Home".into())));
        assert_eq!(
            pick(&config, None, Some("bot")),
            Ok(Some("Lab (bot)".into()))
        );
    }
}
