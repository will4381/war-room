use super::*;

fn pass(owner: &Peer) -> SignedAgentPass {
    let grant = AgentPass {
        id: owner.world.op(),
        workspace_id: WORKSPACE.into(),
        authority: AUTHORITY.into(),
        owner: owner.key.public().clone(),
        member_id: owner.actor().member_id,
        issued_at: owner.world.now(),
        capabilities: [Capability::Discuss].into(),
        agent_expires_at: Some(owner.world.now() + DAY),
    };
    owner.key.sign_agent_pass(grant).unwrap()
}

fn enroll(world: &World, key: &Rc<PrivateIdentity>, pass: &SignedAgentPass) -> Peer {
    let peer = world.dial(key);
    peer.say(&ClientMessage::EnrollAgent {
        proof: peer.proof(AuthPurpose::EnrollAgent),
        pass: Box::new(pass.clone()),
        label: "Scholar".into(),
        sync: Sync::Snapshot,
    });
    peer
}

#[test]
fn one_pass_one_agent_even_after_a_lost_welcome() {
    let world = World::new();
    let mut owner = world.found();
    let signed = pass(&owner);
    let key = agent();
    let mut peer = enroll(&world, &key, &signed);
    peer.welcomed();
    let identity = &peer.state.identities[peer.id()];
    assert_eq!(identity.kind, ActorKind::Agent);
    assert_eq!(identity.member_id, owner.actor().member_id);
    assert_eq!(identity.authorized_by, owner.id());
    assert_eq!(identity.capabilities, signed.grant.capabilities);
    assert_eq!(identity.expires_at, signed.grant.agent_expires_at);
    let changes = owner.read();
    assert!(!format!("{changes:?}").contains(&signed.signature));
    assert_eq!(owner.state.seq, 2);
    assert_eq!(owner.state.identities[peer.id()], *identity);
    enroll(&world, &key, &signed).welcomed();
    assert_eq!(
        enroll(&world, &agent(), &signed).refused().0,
        ErrorCode::InviteUnavailable
    );
    assert_eq!(world.count("activity"), 2);
    assert_eq!(
        code(peer.run(new_task("Not allowed", "", None))),
        ErrorCode::Forbidden
    );
    owner
        .run(Command::RevokeIdentity {
            identity_id: key.public().id.clone(),
        })
        .unwrap();
    assert_eq!(
        enroll(&world, &key, &signed).refused().0,
        ErrorCode::Revoked
    );
    assert_eq!(world.count("activity"), 3);
}

#[test]
fn passes_require_the_original_scope_and_a_current_human_owner() {
    let world = World::new();
    let mut owner = world.found();
    let signed = pass(&owner);
    let attempt = |pass: &SignedAgentPass| enroll(&world, &agent(), pass).refused().0;
    let mut forged = signed.clone();
    forged.grant.capabilities = Capability::all();
    assert_eq!(attempt(&forged), ErrorCode::Unauthenticated);
    let mut forged = signed.clone();
    forged.grant.agent_expires_at = None;
    assert_eq!(attempt(&forged), ErrorCode::Unauthenticated);
    for (workspace, host) in [
        (WORKSPACE, "different.test"),
        ("another-workspace", AUTHORITY),
    ] {
        let mut g = signed.grant.clone();
        g.workspace_id = workspace.into();
        g.authority = host.into();
        let other = owner.key.sign_agent_pass(g).unwrap();
        assert_eq!(attempt(&other), ErrorCode::Forbidden);
    }
    let mut peer = world.dial(&agent());
    peer.say(&ClientMessage::EnrollAgent {
        proof: peer.proof(AuthPurpose::Authenticate),
        pass: Box::new(signed.clone()),
        label: "Bot".into(),
        sync: Sync::None,
    });
    assert_eq!(peer.refused().0, ErrorCode::Unauthenticated);
    assert_eq!(world.count("activity"), 1);
    let replacement = person();
    owner
        .run(Command::ReplaceKey {
            identity_id: owner.id().to_owned(),
            replacement: replacement.public().clone(),
        })
        .unwrap();
    assert_eq!(attempt(&signed), ErrorCode::InviteUnavailable);
    world.wait(limits::AGENT_PASS_MS);
    assert_eq!(attempt(&signed), ErrorCode::InviteExpired);
    assert_eq!(world.count("activity"), 2);
}

#[test]
fn an_agent_with_a_key_locally_marked_human_cannot_delegate() {
    let world = World::new();
    let mut owner = world.found();
    let fake = person();
    owner
        .run(Command::AuthorizeAgent {
            identity: fake.public().clone(),
            label: "Untrusted".into(),
            capabilities: Capability::all(),
            expires_at: None,
        })
        .unwrap();
    let agent_peer = world.login(&fake, Sync::Snapshot);
    let signed = pass(&agent_peer);
    assert_eq!(
        enroll(&world, &agent(), &signed).refused().0,
        ErrorCode::InviteUnavailable
    );
    assert_eq!(world.count("activity"), 2);
}
