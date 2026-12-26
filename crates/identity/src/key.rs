use std::fmt;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signer, SigningKey};
use war_core::{
    ActorKind, AgentPass, AuthProof, AuthPurpose, Challenge, Invitation, PublicIdentity,
    SignedAgentPass, SignedInvitation,
};
use zeroize::Zeroizing;

use crate::{
    IdentityError,
    store::StoreError,
    verify::{
        check_authority, check_challenge, public_identity, verify_agent_pass, verify_invitation,
    },
};

/// kind ‖ Ed25519 seed
pub(crate) const KEY_RECORD_LEN: usize = 33;

/// An Ed25519 private key in memory, normally from [`crate::IdentityStore`].
///
/// It is wiped on drop, `Debug` shows only the fingerprint, and it cannot be cloned or serialized. It
/// signs only challenges and invitations, never bytes chosen by a caller.
pub struct PrivateIdentity {
    kind: ActorKind,
    key: SigningKey,
    public: PublicIdentity,
}

impl fmt::Debug for PrivateIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrivateIdentity")
            .field("kind", &self.kind)
            .field("id", &self.public.id)
            .finish_non_exhaustive()
    }
}

impl PrivateIdentity {
    /// Generates a key that lives only in this value and is lost when it is dropped.
    ///
    /// For acceptance tests that must not touch the OS credential store. A key that somebody relies on
    /// comes from [`crate::IdentityStore::create`], which saves it first.
    pub fn ephemeral(kind: ActorKind) -> Result<Self, StoreError> {
        let mut seed = Zeroizing::new([0u8; 32]);
        getrandom::fill(seed.as_mut_slice()).map_err(|_| StoreError::Random)?;
        Ok(Self::new(kind, &seed))
    }

    fn new(kind: ActorKind, seed: &[u8; 32]) -> Self {
        let key = SigningKey::from_bytes(seed);
        let public = public_identity(&key.verifying_key());
        Self { kind, key, public }
    }

    /// Whether this key was made for a person or an agent. It is a local label: what the key may do is
    /// decided by the server.
    pub fn kind(&self) -> ActorKind {
        self.kind
    }

    pub fn public(&self) -> &PublicIdentity {
        &self.public
    }

    /// Answers the server's challenge. `workspace_id` is the workspace this client meant to reach.
    ///
    /// `authority` is the server this client dialled: `host`, or `host:port` for a non-default port, in
    /// the canonical form of a parsed URL. Take it from the connection's own endpoint, never from
    /// anything the server sent.
    pub fn prove(
        &self,
        challenge: &Challenge,
        workspace_id: &str,
        purpose: AuthPurpose,
        authority: &str,
    ) -> Result<AuthProof, IdentityError> {
        check_challenge(challenge, workspace_id)?;
        check_authority(authority)?;
        Ok(AuthProof {
            extensions: true,
            signature: self.sign(&challenge.signing_bytes(&self.public.id, purpose, authority)),
            identity: self.public.clone(),
        })
    }

    /// Signs an invitation, after checking that it names this key as inviter and would be accepted at
    /// the time it was issued.
    pub fn sign_invitation(
        &self,
        invitation: Invitation,
    ) -> Result<SignedInvitation, IdentityError> {
        if invitation.inviter != self.public {
            return Err(IdentityError::WrongInviter);
        }
        let signed = SignedInvitation {
            signature: self.sign(&invitation.signing_bytes()),
            invitation,
        };
        let invitation = &signed.invitation;
        verify_invitation(
            &signed,
            &invitation.workspace_id,
            &invitation.recipient_id,
            invitation.issued_at,
        )?;
        Ok(signed)
    }

    /// Approve one agent in one workspace. The receiving machine provides its own key.
    pub fn sign_agent_pass(&self, grant: AgentPass) -> Result<SignedAgentPass, IdentityError> {
        if self.kind != ActorKind::Human || grant.owner != self.public {
            return Err(IdentityError::WrongInviter);
        }
        let signed = SignedAgentPass {
            signature: self.sign(&grant.signing_bytes()),
            grant,
        };
        let g = &signed.grant;
        verify_agent_pass(&signed, &g.workspace_id, &g.authority, g.issued_at)?;
        Ok(signed)
    }

    fn sign(&self, message: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(self.key.sign(message).to_bytes())
    }

    pub(crate) fn to_record(&self) -> Zeroizing<[u8; KEY_RECORD_LEN]> {
        let mut record = Zeroizing::new([0u8; KEY_RECORD_LEN]);
        record[0] = match self.kind {
            ActorKind::Human => 1,
            ActorKind::Agent => 2,
        };
        record[1..].copy_from_slice(self.key.as_bytes());
        record
    }

    pub(crate) fn from_record(record: &[u8]) -> Option<Self> {
        let (kind, seed) = record.split_first()?;
        let kind = match kind {
            1 => ActorKind::Human,
            2 => ActorKind::Agent,
            _ => return None,
        };
        Some(Self::new(kind, seed.try_into().ok()?))
    }
}
