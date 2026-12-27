//! What the Worker relies on: only the right key, for the right purpose, at the right time.
#![cfg(not(target_family = "wasm"))]

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use war_core::{
    ActorKind, AuthPurpose, Challenge, Invitation, PublicIdentity, Role, SignedInvitation, limits,
};
use war_identity::{IdentityError as E, *};

const NOW: i64 = 1_800_000_000_000;
const HOST: &str = "war.example.com";

fn challenge(session: &str, workspace: &str) -> Challenge {
    new_challenge(session.into(), workspace.into(), &[7; 32], NOW)
}

/// Flips one bit of a base64url value, keeping it well-formed.
fn flip(text: &str) -> String {
    let mut bytes = B64.decode(text).unwrap();
    bytes[5] ^= 1;
    B64.encode(bytes)
}

#[test]
fn proof_is_bound_to_everything_in_the_challenge() {
    let me = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let other = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let issued = challenge("s1", "w1");
    let purpose = AuthPurpose::Authenticate;
    let proof = me.prove(&issued, "w1", purpose, HOST).unwrap();
    let last_moment = issued.expires_at - 1;
    assert_eq!(
        verify_proof(&proof, &issued, purpose, last_moment, HOST),
        Ok(())
    );

    // Expiry
    let late = verify_proof(&proof, &issued, purpose, issued.expires_at, HOST);
    assert_eq!(late, Err(E::ChallengeExpired));

    // Another session, workspace, nonce, deadline or purpose
    let mut nonce = issued.clone();
    nonce.nonce = flip(&nonce.nonce);
    let mut deadline = issued.clone();
    deadline.expires_at += 1;
    for wrong in [
        challenge("s2", "w1"),
        challenge("s1", "w2"),
        nonce,
        deadline,
    ] {
        assert_eq!(
            verify_proof(&proof, &wrong, purpose, NOW, HOST),
            Err(E::BadSignature)
        );
    }
    for wrong in [AuthPurpose::JoinWorkspace, AuthPurpose::CreateWorkspace] {
        assert_eq!(
            verify_proof(&proof, &issued, wrong, NOW, HOST),
            Err(E::BadSignature)
        );
    }

    // Forgeries: someone else's name on my signature, a changed signature, malformed signatures
    let mut forged = proof.clone();
    forged.identity = other.public().clone();
    assert_eq!(
        verify_proof(&forged, &issued, purpose, NOW, HOST),
        Err(E::BadSignature)
    );
    for signature in [
        flip(&proof.signature),
        String::new(),
        format!("{}=", proof.signature),
        "A".repeat(100_000),
    ] {
        let mut forged = proof.clone();
        forged.signature = signature;
        assert_eq!(
            verify_proof(&forged, &issued, purpose, NOW, HOST),
            Err(E::BadSignature)
        );
    }

    // My key presented under another fingerprint
    let mut forged = proof;
    forged.identity.id = other.public().id.clone();
    assert_eq!(
        verify_proof(&forged, &issued, purpose, NOW, HOST),
        Err(E::FingerprintMismatch)
    );
}

/// A hostile server that relays the real server's challenge gets a proof the real server refuses.
#[test]
fn proof_is_bound_to_the_server_for_every_purpose() {
    let me = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let issued = challenge("s1", "w1");
    let servers = [HOST, "war.example.com:8443", "evil.example", "[::1]:8443"];
    for purpose in [
        AuthPurpose::Authenticate,
        AuthPurpose::CreateWorkspace,
        AuthPurpose::JoinWorkspace,
    ] {
        for dialled in servers {
            let proof = me.prove(&issued, "w1", purpose, dialled).unwrap();
            for server in servers {
                let expected = if server == dialled {
                    Ok(())
                } else {
                    Err(E::BadSignature)
                };
                let result = verify_proof(&proof, &issued, purpose, NOW, server);
                assert_eq!(result, expected, "{purpose:?} {dialled} {server}");
            }
        }
    }
}

#[test]
fn malformed_authorities_are_refused_by_both_sides() {
    let me = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let issued = challenge("s1", "w1");
    let purpose = AuthPurpose::Authenticate;
    let proof = me.prove(&issued, "w1", purpose, HOST).unwrap();
    let long = "a".repeat(limits::ENDPOINT_MAX + 1);
    for bad in [
        "",
        "wss://war.example.com",
        "war.example.com/",
        "me@war.example.com",
        "War.example.com",
        " war.example.com",
        "war.example.com\n",
        "wár.example.com",
        &long,
    ] {
        let signed = me.prove(&issued, "w1", purpose, bad);
        assert_eq!(signed, Err(E::MalformedAuthority), "{bad:?}");
        let verified = verify_proof(&proof, &issued, purpose, NOW, bad);
        assert_eq!(verified, Err(E::MalformedAuthority), "{bad:?}");
    }
}

#[test]
fn client_refuses_to_sign_an_unexpected_challenge() {
    let me = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let prove = |challenge: &Challenge| me.prove(challenge, "w1", AuthPurpose::Authenticate, HOST);

    assert_eq!(prove(&challenge("s1", "w2")), Err(E::WrongWorkspace));
    assert_eq!(
        prove(&challenge("bad session", "w1")),
        Err(E::MalformedChallenge)
    );
    for nonce in [B64.encode([0; 31]), "!".repeat(43), "A".repeat(10_000)] {
        let mut weak = challenge("s1", "w1");
        weak.nonce = nonce;
        assert_eq!(prove(&weak), Err(E::MalformedChallenge));
    }
}

#[test]
fn unsound_public_keys_are_refused() {
    let with_key = |bytes: [u8; 32]| {
        let code = format!("warid1.ed25519.{}", B64.encode(bytes));
        decode_identity(&code)
    };
    let mut identity_point = [0; 32];
    identity_point[0] = 1;
    // y = p + 1 is a second encoding of the identity point.
    let mut non_canonical = [0xff; 32];
    non_canonical[0] = 0xee;
    non_canonical[31] = 0x7f;
    for bytes in [[0; 32], identity_point, non_canonical] {
        assert_eq!(with_key(bytes), Err(E::InvalidKey));
    }
}

#[test]
fn identity_codes_round_trip_and_reject_damage() {
    let me = PrivateIdentity::ephemeral(ActorKind::Agent).unwrap();
    let code = encode_identity(me.public());
    assert_eq!(
        decode_identity(&format!(" {code}\n")).as_ref(),
        Ok(me.public())
    );
    assert_eq!(me.public().id.len(), 43);

    let key = &me.public().public_key;
    for bad in [
        "",
        "warid1.",
        "warid1.ed25519.",
        &code[..code.len() - 1],
        &format!("{code}A"),
        &format!("warid2.ed25519.{key}"),
    ] {
        assert_eq!(decode_identity(bad), Err(E::MalformedIdentity), "{bad}");
    }
    let future = format!("warid1.ml-dsa-65.{key}");
    assert_eq!(decode_identity(&future), Err(E::UnsupportedAlgorithm));

    let mut lying = me.public().clone();
    lying.id = flip(&lying.id);
    assert_eq!(check_identity(&lying), Err(E::FingerprintMismatch));
}

/// Pins the exact bytes, so that a change to the shared contract cannot go unnoticed.
#[test]
fn fingerprint_matches_a_fixed_vector() {
    // Public key of RFC 8032, section 7.1, test 1.
    let identity =
        decode_identity("warid1.ed25519.11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo").unwrap();
    assert_eq!(identity.id, include_str!("fingerprint.txt").trim());
}

fn invitation(inviter: &PublicIdentity, recipient: &PublicIdentity) -> Invitation {
    Invitation {
        id: "0123456789abcdef".into(),
        workspace_id: "w1".into(),
        workspace_name: "Große \"Pläne\"".into(),
        endpoint: "https://war.example.com".into(),
        inviter: inviter.clone(),
        recipient_id: recipient.id.clone(),
        role: Role::Member,
        issued_at: NOW,
        expires_at: NOW + 3_600_000,
        link_from: None,
    }
}

#[test]
fn invitation_is_bound_to_inviter_workspace_recipient_and_time() {
    let admin = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let guest = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let thief = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let guest_id = &guest.public().id;
    let draft = invitation(admin.public(), guest.public());
    let signed = admin.sign_invitation(draft.clone()).unwrap();

    let received = decode_invitation(&encode_invitation(&signed)).unwrap();
    assert_eq!(received, signed);
    let last_moment = draft.expires_at - 1;
    assert_eq!(
        verify_invitation(&received, "w1", guest_id, last_moment),
        Ok(())
    );

    let check = |signed: &SignedInvitation, workspace: &str, recipient: &str, now| {
        verify_invitation(signed, workspace, recipient, now).unwrap_err()
    };
    assert_eq!(check(&signed, "w2", guest_id, NOW), E::WrongWorkspace);
    assert_eq!(
        check(&signed, "w1", &thief.public().id, NOW),
        E::WrongRecipient
    );
    assert_eq!(
        check(&signed, "w1", guest_id, draft.expires_at),
        E::InvitationExpired
    );
    // Issued well in the future
    assert_eq!(
        check(&signed, "w1", guest_id, NOW - 3_600_000),
        E::MalformedInvitation
    );

    // Every field is covered by the signature.
    type Edit = fn(&mut Invitation);
    let edits: [Edit; 7] = [
        |i| i.id.replace_range(..1, "f"),
        |i| i.workspace_id = "w2".into(),
        |i| i.workspace_name = "Other".into(),
        |i| i.endpoint = "https://evil.example".into(),
        |i| i.role = Role::Admin,
        |i| i.issued_at -= 1,
        |i| i.expires_at += 1,
    ];
    for (index, edit) in edits.iter().enumerate() {
        let mut forged = signed.clone();
        edit(&mut forged.invitation);
        let workspace = forged.invitation.workspace_id.clone();
        assert_eq!(
            check(&forged, &workspace, guest_id, NOW),
            E::BadSignature,
            "edit {index}"
        );
    }
    let mut forged = signed.clone();
    forged.invitation.recipient_id = thief.public().id.clone();
    assert_eq!(
        check(&forged, "w1", &thief.public().id, NOW),
        E::BadSignature
    );
    let mut forged = signed;
    forged.invitation.inviter = thief.public().clone();
    assert_eq!(check(&forged, "w1", guest_id, NOW), E::BadSignature);

    // Nobody can issue in another key's name.
    assert_eq!(thief.sign_invitation(draft), Err(E::WrongInviter));
}

#[test]
fn out_of_bounds_invitations_are_never_signed() {
    let admin = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    type Edit = fn(&mut Invitation);
    let edits: [Edit; 7] = [
        |i| i.expires_at = i.issued_at,
        |i| i.expires_at = i.issued_at + limits::INVITE_TTL_MAX_MS + 1,
        |i| (i.issued_at, i.expires_at) = (i64::MIN, i64::MAX),
        |i| i.workspace_name = "x".repeat(limits::NAME_MAX + 1),
        |i| i.workspace_name = "two\nlines".into(),
        |i| i.endpoint = String::new(),
        |i| i.id = "short".into(),
    ];
    for (index, edit) in edits.iter().enumerate() {
        let mut draft = invitation(admin.public(), admin.public());
        edit(&mut draft);
        let refused = admin.sign_invitation(draft);
        assert_eq!(refused, Err(E::MalformedInvitation), "edit {index}");
    }
}

#[test]
fn invitation_codes_have_one_spelling() {
    let me = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let signed = me
        .sign_invitation(invitation(me.public(), me.public()))
        .unwrap();
    let code = encode_invitation(&signed);
    assert!(decode_invitation(&format!("\n{code} ")).is_ok());

    let json = String::from_utf8(B64.decode(&code["warinvite1.".len()..]).unwrap()).unwrap();
    let with_json = |json: &str| format!("warinvite1.{}", B64.encode(json));
    assert!(decode_invitation(&with_json(&json)).is_ok());
    for bad in [
        String::new(),
        "warinvite1.".into(),
        code[..code.len() - 2].into(),
        code.replace("warinvite1", "warinvite2"),
        format!("{code}="),
        with_json(&json.replacen('{', "{ ", 1)),
        with_json(&json.replacen('{', r#"{"unsigned":1,"#, 1)),
        format!("warinvite1.{}", "A".repeat(1_000_000)),
    ] {
        assert_eq!(decode_invitation(&bad), Err(E::MalformedInvitation));
    }
}
