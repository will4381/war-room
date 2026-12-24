//! Password-encrypted recovery codes.
//!
//! `warrecovery1.` + base64url(salt 16 ‖ nonce 24 ‖ ciphertext 33 ‖ tag 16)
//!
//! The prefix fixes the algorithms and every cost parameter: Argon2id (64 MiB, 3 passes, 4 lanes; the
//! second recommended option of RFC 9106) and XChaCha20-Poly1305. Nothing about the work to be done is
//! read from the input, so a hostile code cannot raise or lower it. The prefix, salt and nonce are
//! authenticated along with the key.

use argon2::{Algorithm, Argon2, Block, Params, Version};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use zeroize::Zeroizing;

use crate::key::{KEY_RECORD_LEN, PrivateIdentity};

const PREFIX: &str = "warrecovery1.";
const SALT: usize = 16;
const NONCE: usize = 24;
const TAG: usize = 16;
const SEALED: usize = SALT + NONCE + KEY_RECORD_LEN + TAG;
const CODE_LEN: usize = PREFIX.len() + (SEALED * 4).div_ceil(3);

const MEMORY_KIB: u32 = 64 * 1024;
const PASSES: u32 = 3;
const LANES: u32 = 4;

/// Shortest password accepted for a new recovery code, in characters.
pub const MIN_PASSWORD_CHARS: usize = 12;
const MAX_PASSWORD_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RecoveryError {
    #[error("the recovery password must have at least {MIN_PASSWORD_CHARS} characters")]
    PasswordTooShort,
    #[error("the recovery password is too long")]
    PasswordTooLong,
    #[error("this is not a War Room recovery code")]
    Malformed,
    /// Authenticated encryption cannot tell these two apart.
    #[error("wrong password, or the recovery code is damaged")]
    WrongPasswordOrDamaged,
    #[error("not enough memory to derive the recovery key")]
    OutOfMemory,
    #[error("the operating system's random number generator failed")]
    Random,
}

pub(crate) fn seal(identity: &PrivateIdentity, password: &str) -> Result<String, RecoveryError> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(RecoveryError::PasswordTooShort);
    }
    let mut header = [0u8; SALT + NONCE];
    getrandom::fill(&mut header).map_err(|_| RecoveryError::Random)?;
    let ciphertext = cipher(password, &header)?
        .encrypt(
            &nonce(&header),
            Payload {
                msg: identity.to_record().as_slice(),
                aad: &associated_data(&header),
            },
        )
        .expect("a 33-byte message is within the AEAD limit");

    let mut code = String::with_capacity(CODE_LEN);
    code.push_str(PREFIX);
    URL_SAFE_NO_PAD.encode_string([&header[..], &ciphertext].concat(), &mut code);
    Ok(code)
}

pub(crate) fn open(code: &str, password: &str) -> Result<PrivateIdentity, RecoveryError> {
    let code = code.trim_ascii();
    if code.len() != CODE_LEN {
        return Err(RecoveryError::Malformed);
    }
    let sealed = code
        .strip_prefix(PREFIX)
        .and_then(|body| URL_SAFE_NO_PAD.decode(body).ok())
        .ok_or(RecoveryError::Malformed)?;
    let (header, ciphertext) = sealed
        .split_first_chunk::<{ SALT + NONCE }>()
        .ok_or(RecoveryError::Malformed)?;
    let record = Zeroizing::new(
        cipher(password, header)?
            .decrypt(
                &nonce(header),
                Payload {
                    msg: ciphertext,
                    aad: &associated_data(header),
                },
            )
            .map_err(|_| RecoveryError::WrongPasswordOrDamaged)?,
    );
    PrivateIdentity::from_record(&record).ok_or(RecoveryError::Malformed)
}

fn nonce(header: &[u8; SALT + NONCE]) -> XNonce {
    let nonce: [u8; NONCE] = header[SALT..]
        .try_into()
        .expect("the header has a fixed size");
    nonce.into()
}

fn associated_data(header: &[u8]) -> Vec<u8> {
    [PREFIX.as_bytes(), header].concat()
}

fn cipher(password: &str, header: &[u8; SALT + NONCE]) -> Result<XChaCha20Poly1305, RecoveryError> {
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(RecoveryError::PasswordTooLong);
    }
    let params = Params::new(MEMORY_KIB, PASSES, LANES, Some(32)).expect("constant parameters");
    // Supplied by us because argon2 does not wipe the working memory it allocates itself.
    let mut memory = Vec::new();
    memory
        .try_reserve_exact(params.block_count())
        .map_err(|_| RecoveryError::OutOfMemory)?;
    memory.resize(params.block_count(), Block::default());
    let mut memory = Zeroizing::new(memory);
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into_with_memory(
            password.as_bytes(),
            &header[..SALT],
            key.as_mut_slice(),
            memory.as_mut_slice(),
        )
        .expect("lengths are fixed or checked above");
    Ok(XChaCha20Poly1305::new_from_slice(key.as_slice()).expect("the key has 32 bytes"))
}
