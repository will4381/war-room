use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};
use war_core::{
    Algorithm, AuthProof, AuthPurpose, Challenge, DomainError, ErrorCode, Millis, PublicIdentity,
    Role, SignedAgentPass, SignedInvitation, is_valid_id, is_valid_op_id, limits,
};

const IDENTITY_PREFIX: &str = "warid1.";
const INVITATION_PREFIX: &str = "warinvite1.";
const AGENT_PASS_PREFIX: &str = "waragent1.";
/// Above the largest valid invitation, whose text fields are bounded by `war_core::limits`.
const INVITATION_CODE_MAX: usize = 4096;
/// How far an inviter's clock may run ahead of the verifier's.
const CLOCK_SKEW_MS: Millis = 5 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum IdentityError {
    #[error("this is not a War Room public identity")]
    MalformedIdentity,
    #[error("this key uses an algorithm that this version does not support")]
    UnsupportedAlgorithm,
    #[error("the public key is not a valid Ed25519 key")]
    InvalidKey,
    #[error("the fingerprint does not belong to the public key")]
    FingerprintMismatch,
    #[error("the signature is not valid")]
    BadSignature,
    #[error("the challenge is malformed")]
    MalformedChallenge,
    #[error("the challenge has expired")]
    ChallengeExpired,
    #[error("the server authority is not a canonical host or host:port")]
    MalformedAuthority,
    #[error("this is not a valid War Room invitation")]
    MalformedInvitation,
    #[error("the invitation has expired")]
    InvitationExpired,
    #[error("this is for another workspace")]
    WrongWorkspace,
    #[error("the invitation is for another key")]
    WrongRecipient,
    #[error("the invitation names another inviter")]
    WrongInviter,
    #[error("invalid agent setup code")]
    MalformedAgentPass,
    #[error("this setup code is for another server")]
    WrongAuthority,
    #[error("the agent setup code has expired. Ask for a new one-time prompt")]
    AgentPassExpired,
}

impl From<IdentityError> for DomainError {
    fn from(error: IdentityError) -> Self {
        use IdentityError::*;
        let code = match error {
            BadSignature | ChallengeExpired => ErrorCode::Unauthenticated,
            InvitationExpired | AgentPassExpired => ErrorCode::InviteExpired,
            WrongWorkspace | WrongRecipient | WrongInviter | WrongAuthority => ErrorCode::Forbidden,
            MalformedIdentity | UnsupportedAlgorithm | InvalidKey | FingerprintMismatch
            | MalformedChallenge | MalformedAuthority | MalformedInvitation
            | MalformedAgentPass => ErrorCode::Invalid,
        };
        Self::new(code, error.to_string())
    }
}

// ---------------------------------------------------------------- public identities

pub(crate) fn public_identity(key: &VerifyingKey) -> PublicIdentity {
    let mut identity = PublicIdentity {
        id: String::new(),
        algorithm: Algorithm::Ed25519,
        public_key: URL_SAFE_NO_PAD.encode(key.as_bytes()),
    };
    identity.id = fingerprint(&identity);
    identity
}

fn fingerprint(identity: &PublicIdentity) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(identity.fingerprint_bytes()))
}

/// Checks that the key is a sound Ed25519 key and that `id` is its fingerprint.
///
/// Call it on every identity from outside before storing it: `authorize_device`, `authorize_agent` and
/// `replace_key`. [`verify_proof`], [`verify_invitation`] and [`decode_identity`] already include it.
pub fn check_identity(identity: &PublicIdentity) -> Result<(), IdentityError> {
    verifying_key(identity).map(drop)
}

fn verifying_key(identity: &PublicIdentity) -> Result<VerifyingKey, IdentityError> {
    match identity.algorithm {
        Algorithm::Ed25519 => {}
        _ => return Err(IdentityError::UnsupportedAlgorithm),
    }
    let bytes: [u8; 32] = decode_exact(&identity.public_key).ok_or(IdentityError::InvalidKey)?;
    let key = VerifyingKey::from_bytes(&bytes).map_err(|_| IdentityError::InvalidKey)?;
    // A key has one fingerprint, so refuse a second encoding of the same point, and points for which
    // one signature can fit many messages.
    if key.is_weak() || key.to_edwards().compress().to_bytes() != bytes {
        return Err(IdentityError::InvalidKey);
    }
    if identity.id != fingerprint(identity) {
        return Err(IdentityError::FingerprintMismatch);
    }
    Ok(key)
}

pub(crate) fn decode_exact<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != (N * 4).div_ceil(3) {
        return None;
    }
    URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()
}

fn verify(identity: &PublicIdentity, message: &[u8], signature: &str) -> Result<(), IdentityError> {
    let key = verifying_key(identity)?;
    let signature: [u8; 64] = decode_exact(signature).ok_or(IdentityError::BadSignature)?;
    key.verify_strict(message, &Signature::from_bytes(&signature))
        .map_err(|_| IdentityError::BadSignature)
}

/// Text form for people to exchange: `warid1.ed25519.<public key>`. The fingerprint is not included,
/// because the reader computes it.
pub fn encode_identity(identity: &PublicIdentity) -> String {
    format!(
        "{IDENTITY_PREFIX}{}.{}",
        identity.algorithm.as_str(),
        identity.public_key
    )
}

pub fn decode_identity(code: &str) -> Result<PublicIdentity, IdentityError> {
    let (algorithm, public_key) = code
        .trim_ascii()
        .strip_prefix(IDENTITY_PREFIX)
        .and_then(|rest| rest.split_once('.'))
        .ok_or(IdentityError::MalformedIdentity)?;
    if algorithm != Algorithm::Ed25519.as_str() {
        return Err(IdentityError::UnsupportedAlgorithm);
    }
    let bytes: [u8; 32] = decode_exact(public_key).ok_or(IdentityError::MalformedIdentity)?;
    let key = VerifyingKey::from_bytes(&bytes).map_err(|_| IdentityError::InvalidKey)?;
    let identity = public_identity(&key);
    check_identity(&identity)?;
    Ok(identity)
}

// ---------------------------------------------------------------- challenges

/// Server: a challenge for one connection. `nonce` must be 32 fresh bytes from a secure generator.
pub fn new_challenge(
    session_id: String,
    workspace_id: String,
    nonce: &[u8; 32],
    now: Millis,
) -> Challenge {
    Challenge {
        session_id,
        workspace_id,
        nonce: URL_SAFE_NO_PAD.encode(nonce),
        expires_at: now + limits::CHALLENGE_TTL_MS,
    }
}

/// Server: checks that `proof.identity` signed `challenge` for `purpose`.
///
/// `challenge` must be the one this server issued on this socket, never one the client sent back.
/// Consume it before calling this, so that a failed attempt uses it up as well. Success proves only
/// who is connecting; whether that key is a member is a separate question.
///
/// `authority` is this server's own `host` or `host:port`, from the URL of the request that opened the
/// socket, never from a message. A proof made for another server fails with `BadSignature`.
pub fn verify_proof(
    proof: &AuthProof,
    challenge: &Challenge,
    purpose: AuthPurpose,
    now: Millis,
    authority: &str,
) -> Result<(), IdentityError> {
    check_authority(authority)?;
    if now >= challenge.expires_at {
        return Err(IdentityError::ChallengeExpired);
    }
    verify(
        &proof.identity,
        &challenge.signing_bytes(&proof.identity.id, purpose, authority),
        &proof.signature,
    )
}

/// Catches a caller that passes a whole URL, or text no URL parser produced. It does not normalise:
/// both sides must pass the same spelling.
pub(crate) fn check_authority(authority: &str) -> Result<(), IdentityError> {
    let canonical =
        |b: u8| b.is_ascii_graphic() && !b.is_ascii_uppercase() && !br"/\?#@".contains(&b);
    if (1..=limits::ENDPOINT_MAX).contains(&authority.len()) && authority.bytes().all(canonical) {
        Ok(())
    } else {
        Err(IdentityError::MalformedAuthority)
    }
}

/// Client: refuses to sign anything but a well-formed challenge for the workspace it meant to reach.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) fn check_challenge(
    challenge: &Challenge,
    workspace_id: &str,
) -> Result<(), IdentityError> {
    if challenge.workspace_id != workspace_id {
        return Err(IdentityError::WrongWorkspace);
    }
    let nonce_is_sound = challenge.nonce.len() <= 128
        && URL_SAFE_NO_PAD
            .decode(&challenge.nonce)
            .is_ok_and(|nonce| nonce.len() >= 32);
    if !nonce_is_sound || !is_valid_id(&challenge.session_id) || !is_valid_id(workspace_id) {
        return Err(IdentityError::MalformedChallenge);
    }
    Ok(())
}

// ---------------------------------------------------------------- invitations

/// Checks an invitation's bounds, dates, inviter key and signature, and that it is for this workspace
/// and recipient.
///
/// | Caller | `workspace_id` | `recipient_id` |
/// | --- | --- | --- |
/// | Worker, `join_workspace` | the object's workspace | the **proven** `proof.identity.id` |
/// | Worker, `create_invite` | the object's workspace | `invitation.recipient_id` |
/// | Recipient's client | `invitation.workspace_id` | the local key's ID |
///
/// For a link, `recipient_id` is instead the ID of the link's own key, which `join_workspace` proves as well.
///
/// Success proves that `invitation.inviter` signed it. The Worker must also check that the inviter may
/// invite, and that the invitation is registered and unused.
pub fn verify_invitation(
    signed: &SignedInvitation,
    workspace_id: &str,
    recipient_id: &str,
    now: Millis,
) -> Result<(), IdentityError> {
    let invitation = &signed.invitation;
    let lifetime = invitation.expires_at.checked_sub(invitation.issued_at);
    let one_line = |text: &str, max: usize| {
        !text.trim().is_empty() && text.len() <= max && !text.contains(char::is_control)
    };
    let well_formed = is_valid_op_id(&invitation.id)
        && is_valid_id(&invitation.workspace_id)
        && is_valid_id(&invitation.recipient_id)
        && one_line(&invitation.workspace_name, limits::NAME_MAX)
        && one_line(&invitation.endpoint, limits::ENDPOINT_MAX)
        && lifetime.is_some_and(|ms| (1..=limits::INVITE_TTL_MAX_MS).contains(&ms))
        && invitation.link_from.as_ref().is_none_or(|name| {
            one_line(name, limits::NAME_MAX)
                && invitation.role == Role::Member
                && lifetime.is_some_and(|ms| ms <= limits::INVITE_LINK_TTL_MAX_MS)
        })
        && invitation.issued_at <= now.saturating_add(CLOCK_SKEW_MS);
    if !well_formed {
        return Err(IdentityError::MalformedInvitation);
    }
    verify(
        &invitation.inviter,
        &invitation.signing_bytes(),
        &signed.signature,
    )?;
    if invitation.workspace_id != workspace_id {
        return Err(IdentityError::WrongWorkspace);
    }
    if invitation.recipient_id != recipient_id {
        return Err(IdentityError::WrongRecipient);
    }
    if now >= invitation.expires_at {
        return Err(IdentityError::InvitationExpired);
    }
    Ok(())
}

/// Text form for people to send: `warinvite1.<base64url JSON>`. It is not secret, because only the
/// recipient's key can use it.
pub fn encode_invitation(signed: &SignedInvitation) -> String {
    let json = serde_json::to_vec(signed).expect("an invitation is strings and integers");
    format!("{INVITATION_PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
}

/// Parses an invitation code. It does **not** verify it: call [`verify_invitation`] next.
pub fn decode_invitation(code: &str) -> Result<SignedInvitation, IdentityError> {
    let code = code.trim_ascii();
    if code.len() > INVITATION_CODE_MAX {
        return Err(IdentityError::MalformedInvitation);
    }
    code.strip_prefix(INVITATION_PREFIX)
        .and_then(|body| URL_SAFE_NO_PAD.decode(body).ok())
        .and_then(|json| serde_json::from_slice(&json).ok())
        // Only the exact text that `encode_invitation` writes: no unknown, repeated or reordered
        // fields, which the signature would not cover.
        .filter(|signed| encode_invitation(signed) == code)
        .ok_or(IdentityError::MalformedInvitation)
}

/// A setup code is a secret until redeemed. Keep it off command lines, logs and activity.
pub fn encode_agent_pass(signed: &SignedAgentPass) -> String {
    let json = serde_json::to_vec(signed).expect("an agent pass contains only scalar fields");
    format!("{AGENT_PASS_PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
}

/// Parse the exact canonical encoding. Verify against the *intended* server and workspace next.
pub fn decode_agent_pass(code: &str) -> Result<SignedAgentPass, IdentityError> {
    let code = code.trim_ascii();
    if code.len() > INVITATION_CODE_MAX {
        return Err(IdentityError::MalformedAgentPass);
    }
    code.strip_prefix(AGENT_PASS_PREFIX)
        .and_then(|body| URL_SAFE_NO_PAD.decode(body).ok())
        .and_then(|json| serde_json::from_slice(&json).ok())
        .filter(|pass| encode_agent_pass(pass) == code)
        .ok_or(IdentityError::MalformedAgentPass)
}

/// Authorizes only the enrollment operation. The Worker also checks the signing
/// member's current authority and consumes the operation ID in the grant transaction.
pub fn verify_agent_pass(
    signed: &SignedAgentPass,
    workspace: &str,
    authority: &str,
    now: Millis,
) -> Result<(), IdentityError> {
    let g = &signed.grant;
    check_authority(authority)?;
    if g.workspace_id != workspace {
        return Err(IdentityError::WrongWorkspace);
    }
    if g.authority != authority {
        return Err(IdentityError::WrongAuthority);
    }
    if !is_valid_op_id(&g.id)
        || !is_valid_id(&g.member_id)
        || !is_valid_id(workspace)
        || g.authority.len() > limits::ENDPOINT_MAX
        || g.capabilities.is_empty()
        || g.issued_at < 0
        || g.issued_at > now.saturating_add(30_000)
    {
        return Err(IdentityError::MalformedAgentPass);
    }
    if now >= g.valid_until() || g.agent_expires_at.is_some_and(|expiry| expiry <= now) {
        return Err(IdentityError::AgentPassExpired);
    }
    verify(&g.owner, &g.signing_bytes(), &signed.signature)
}
