//! Fetches the newest release bundle from the workspace server, over the connection that is already verified.
//!
//! The result is untrusted. Never unpack or run it: hand [`Download::path`] to `war update` in `WAR_UPDATE_BUNDLE`,
//! which verifies the release signature first.

use std::{
    env::consts::{ARCH, OS},
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use tempfile::TempDir;
use war_core::ErrorCode;
use war_protocol::{MAX_RELEASE_BYTES, Query, QueryResult, RELEASE_PART_BYTES, Release};

use crate::{Client, Error};

/// The same limit as in `war update`.
const MAX_SIGNATURE: usize = 1 << 16;

/// An unverified bundle with its `.sig` next to it, in a private directory. Dropping this deletes both.
#[derive(Debug)]
pub struct Download {
    path: PathBuf,
    version: String,
    _dir: TempDir,
}

impl Download {
    /// `…/war-room-X.Y.Z-OS-ARCH.warroom`
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn version(&self) -> &str {
        &self.version
    }
}

/// This platform, with the same names as in `scripts/package.sh`.
pub fn target() -> String {
    format!("{OS}-{ARCH}")
}

/// Strict `X.Y.Z`. Anything else, such as a pre-release, is never offered as an update.
pub fn parse_version(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.').map(|p| p.parse::<u64>().ok());
    let [a, b, c] = [parts.next()??, parts.next()??, parts.next()??];
    // Also rejects a fourth part, leading zeros and `+1`.
    (format!("{a}.{b}.{c}") == version).then_some([a, b, c])
}

/// Downloads the server's release if it is newer than `current`. `None`: there is nothing newer.
///
/// File writes are short but blocking, so run this on the Tokio runtime and not on a UI thread. Dropping the
/// future deletes what it has written.
pub async fn download(client: &Client, current: &str) -> Result<Option<Download>, String> {
    let current = parse_version(current).ok_or("this build has no X.Y.Z version")?;
    match latest(client).await.map_err(|e| e.to_string())? {
        Some(release) if parse_version(&release.version) > Some(current) => {
            let download = fetch(client, &release).await;
            download.map(Some).map_err(|e| e.to_string())
        }
        _ => Ok(None),
    }
}

/// The server's release for this platform, whether it is newer or not. Only a claim until its signature is verified.
pub async fn latest(client: &Client) -> Result<Option<Release>, Error> {
    let query = Query::Release { target: target() };
    let QueryResult::Release(release) = read(client, query).await? else {
        return Err(Error::Protocol(
            "unexpected answer to a release query".into(),
        ));
    };
    if let Some(release) = &release {
        validate(release)?;
    }
    Ok(release)
}

/// Several people may reconnect after a deploy. Give the other reads a chance
/// to finish, but never retry a refused identity or malformed response.
async fn read(client: &Client, query: Query) -> Result<QueryResult, Error> {
    for delay in [250, 500, 1_000] {
        match client.query(query.clone()).await {
            Err(e) if e.code() == Some(ErrorCode::RateLimited) => {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            result => return result,
        }
    }
    client.query(query).await
}

/// Downloads a release from [`latest`]. If a deployment removed its parts, start
/// over once with a strictly newer manifest. Never mix bytes from two builds.
pub async fn fetch(client: &Client, release: &Release) -> Result<Download, Error> {
    validate(release)?;
    match fetch_parts(client, release).await {
        Err(e) if e.code() == Some(ErrorCode::NotFound) => {
            let Some(next) = latest(client).await? else {
                return Err(e);
            };
            if parse_version(&next.version) <= parse_version(&release.version) {
                return Err(e);
            }
            fetch_parts(client, &next).await
        }
        result => result,
    }
}

async fn fetch_parts(client: &Client, release: &Release) -> Result<Download, Error> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("war-room-update-");
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let dir = builder.tempdir().map_err(storage)?;
    let name = format!("war-room-{}-{}.warroom", release.version, release.target);
    let signature = dir.path().join(format!("{name}.sig"));
    fs::write(signature, &release.signature).map_err(storage)?;
    let path = dir.path().join(name);
    let mut bundle = File::create_new(&path).map_err(storage)?;

    // ponytail: one part at a time, so a download costs one round trip per 768 KiB and never crowds out other
    // messages on this connection. Request two parts ahead if that becomes noticeable.
    let mut left = release.bytes as usize;
    for index in 0.. {
        if left == 0 {
            break;
        }
        let query = Query::ReleasePart {
            target: release.target.clone(),
            version: release.version.clone(),
            index,
        };
        let part = match read(client, query).await? {
            QueryResult::ReleasePart(part) => STANDARD.decode(part).ok(),
            _ => None,
        };
        let part = part
            .filter(|p| p.len() == left.min(RELEASE_PART_BYTES))
            .ok_or_else(|| Error::Protocol(format!("part {index} of the release is damaged")))?;
        bundle.write_all(&part).map_err(storage)?;
        left -= part.len();
    }
    Ok(Download {
        path,
        version: release.version.clone(),
        _dir: dir,
    })
}

/// The version and target become part of a file name, so this comes before any use of them.
fn validate(release: &Release) -> Result<(), Error> {
    let signature = &release.signature;
    let what = if release.target != target() {
        "is for another platform"
    } else if parse_version(&release.version).is_none() {
        "has no X.Y.Z version"
    } else if !(1..=MAX_RELEASE_BYTES as u64).contains(&release.bytes) {
        "is empty or too large"
    } else if signature.is_empty() || signature.len() > MAX_SIGNATURE || !signature.is_ascii() {
        "has no valid signature"
    } else {
        return Ok(());
    };
    Err(Error::Protocol(format!("the server's release {what}")))
}

fn storage(e: io::Error) -> Error {
    Error::Storage(e.to_string())
}
