//! Desktop releases. They are static assets of the Worker, which only people in a workspace can read. The
//! runtime reads the files; which ones, and what they may contain, is decided here.
//!
//! Clients trust a release because of its signature. The checks here only keep broken files from them.

use war_core::{DomainError, Result};
use war_protocol::{MAX_RELEASE_BYTES, Query, QueryResult, RELEASE_PART_BYTES, Release};

const TARGETS: [&str; 4] = [
    "macos-aarch64",
    "macos-x86_64",
    "linux-aarch64",
    "linux-x86_64",
];
/// Longest manifest. Nearly all of one is its signature.
const MANIFEST_MAX: usize = 16 * 1024;
/// Longest part, in Base64.
const PART_MAX: usize = RELEASE_PART_BYTES.div_ceil(3) * 4;
const PARTS_MAX: usize = MAX_RELEASE_BYTES.div_ceil(RELEASE_PART_BYTES);

/// The file that answers a query.
#[derive(Debug)]
pub struct Asset {
    /// Built only from checked pieces, so it cannot leave `/releases/`.
    pub path: String,
    /// Longest text that the file may have.
    pub limit: usize,
    /// The target, if this is a manifest and not a part.
    manifest: Option<String>,
}

impl Asset {
    pub fn of(query: &Query) -> Result<Self> {
        let known = |target: &str| match TARGETS.contains(&target) {
            true => Ok(()),
            false => Err(DomainError::invalid("unknown release target")),
        };
        match query {
            Query::Release { target } => {
                known(target)?;
                Ok(Self {
                    path: format!("/releases/{target}/latest.json"),
                    limit: MANIFEST_MAX,
                    manifest: Some(target.clone()),
                })
            }
            Query::ReleasePart {
                target,
                version,
                index,
            } => {
                known(target)?;
                if !is_version(version) {
                    return Err(DomainError::invalid("malformed release version"));
                }
                if *index as usize >= PARTS_MAX {
                    return Err(DomainError::invalid("no release has that many parts"));
                }
                Ok(Self {
                    path: format!("/releases/{target}/{version}/{index}.b64"),
                    limit: PART_MAX,
                    manifest: None,
                })
            }
            _ => Err(DomainError::internal("this query is not about releases")),
        }
    }

    /// `text`: what the file contains, or `None` if there is no such file.
    pub fn answer(self, text: Option<String>) -> Result<QueryResult> {
        match (self.manifest, text) {
            (Some(_), None) => Ok(QueryResult::Release(None)),
            (Some(target), Some(text)) => {
                let release: Option<Release> = serde_json::from_str(&text).ok();
                let release = release.filter(|release| {
                    text.len() <= self.limit
                        && release.target == target
                        && is_version(&release.version)
                        && (1..=MAX_RELEASE_BYTES as u64).contains(&release.bytes)
                        && is_signature(&release.signature)
                });
                let broken = || DomainError::internal("the manifest of a release is broken");
                Ok(QueryResult::Release(Some(release.ok_or_else(broken)?)))
            }
            (None, None) => Err(DomainError::not_found("this part of the release")),
            (None, Some(text)) if text.len() <= self.limit && is_base64(&text) => {
                Ok(QueryResult::ReleasePart(text))
            }
            (None, Some(_)) => Err(DomainError::internal("a part of a release is broken")),
        }
    }
}

/// Strict `X.Y.Z`, as in the updater of `war-cli`.
fn is_version(version: &str) -> bool {
    let numbers: Option<Vec<u64>> = version.split('.').map(|n| n.parse().ok()).collect();
    // Comparing also rejects leading zeros and `+1`.
    matches!(numbers.as_deref(), Some([a, b, c]) if format!("{a}.{b}.{c}") == version)
}

fn is_signature(text: &str) -> bool {
    text.starts_with("-----BEGIN SSH SIGNATURE-----\n")
        && text.trim_end().ends_with("\n-----END SSH SIGNATURE-----")
        && text.bytes().all(|b| matches!(b, b'\n' | b' '..=b'~'))
}

/// Standard alphabet, padded, on one line.
fn is_base64(text: &str) -> bool {
    let digits = text.trim_end_matches('=');
    !digits.is_empty()
        && text.len().is_multiple_of(4)
        && text.len() - digits.len() <= 2
        && digits
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
}
