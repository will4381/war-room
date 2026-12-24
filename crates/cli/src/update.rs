//! `war update`: installs a signed release bundle. See `docs/distribution.md`.
//!
//! The bundle is already on this machine, or `--online` fetches it over the verified workspace connection. Trust
//! comes from the signature alone, so it does not matter how the bundle got here.
//!
//! Order: copy the bundle to a private directory, verify the signature of that copy, and only then read it.
//! Every check finishes before the installed copy is touched, and the replacement is one atomic rename.

use crate::output::{Code, Error};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;
use std::{env, process};
use war_client::Client;
use war_client::release::{self, parse_version as parse, target};

type Result<T> = std::result::Result<T, String>;

/// The pinned release keys, in OpenSSH `allowed_signers` format. Only comments means: refuse every bundle.
const SIGNERS: &str = include_str!("../../../packaging/allowed_signers");
const PRINCIPAL: &str = "release";
const NAMESPACE: &str = "war-room-release";
const EXTENSION: &str = ".warroom";
const MAX_BUNDLE: u64 = 1 << 30;
const MAX_SIGNATURE: u64 = 1 << 16;

#[cfg(target_os = "macos")]
const APP: &str = "War Room.app";
#[cfg(target_os = "macos")]
const CONTENTS: &[&str] = &["release.json", APP];
#[cfg(target_os = "macos")]
const WAR: &str = "War Room.app/Contents/MacOS/war";

#[cfg(not(target_os = "macos"))]
const CONTENTS: &[&str] = &["release.json", "war", "skills"];
#[cfg(not(target_os = "macos"))]
const WAR: &str = "war";
#[cfg(not(target_os = "macos"))]
const SKILL: &str = "skills/war-room/SKILL.md";

/// Looks at `WAR_UPDATE_BUNDLE` (a bundle or a directory of bundles), else in `~/Downloads`.
/// With `check`, verifies the newest bundle and changes nothing.
pub fn run(check: bool) -> Result<Value> {
    let source = match env::var_os("WAR_UPDATE_BUNDLE").filter(|v| !v.is_empty()) {
        Some(path) => path.into(),
        None => env::home_dir()
            .ok_or("no home directory; set WAR_UPDATE_BUNDLE")?
            .join("Downloads"),
    };
    Updater::installed()?.run(&source, check)
}

/// The same with the release that the workspace server has. The server is not trusted: it delivers a candidate that
/// passes every check of a local bundle, or nothing changes.
pub async fn online(client: &Client, check: bool) -> crate::output::Result<Value> {
    let internal = |e| Error::new(Code::Internal, e);
    let updater = Updater::installed().map_err(internal)?;
    let current = updater.current;
    let Some(latest) = release::latest(client).await? else {
        let message = format!("The server has no release for {}.", target());
        return Ok(report(current, None, false, message));
    };
    let version = &latest.version;
    if parse(version) <= parse(current) {
        let message = format!("War Room {current} is up to date. The server has {version}.");
        return Ok(report(current, Some(version), false, message));
    }
    // Ctrl-C has to return from here, because only that deletes the partial download.
    let download = tokio::select! {
        download = release::fetch(client, &latest) => download?,
        _ = tokio::signal::ctrl_c() => {
            return Err(Error::new(Code::Unavailable, "interrupted; nothing was changed"));
        }
    };
    client.close().await;
    let mut data = updater.run(download.path(), check).map_err(internal)?;
    if check {
        let version = download.version();
        data["message"] = json!(format!(
            "War Room {version} is available and its signature is valid. Install it with `war update --online`."
        ));
    }
    Ok(data)
}

fn report(current: &str, latest: Option<&str>, updated: bool, message: String) -> Value {
    json!({
        "current": if updated { latest } else { Some(current) },
        "latest": latest,
        "update_available": !updated && latest.and_then(parse) > parse(current),
        "updated": updated,
        "message": message,
    })
}

struct Updater<'a> {
    /// The running program, with symlinks resolved.
    exe: PathBuf,
    current: &'a str,
    signers: &'a str,
}

impl Updater<'_> {
    fn installed() -> Result<Self> {
        let exe = env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|e| format!("cannot locate this program: {e}"))?;
        Ok(Self {
            exe,
            current: env!("CARGO_PKG_VERSION"),
            signers: SIGNERS,
        })
    }

    fn run(&self, source: &Path, check: bool) -> Result<Value> {
        if self
            .signers
            .lines()
            .all(|l| l.trim().is_empty() || l.starts_with('#'))
        {
            return Err("this build has no release key, so it cannot verify an update".into());
        }
        let current = parse(self.current).ok_or("this build has no X.Y.Z version")?;
        let Some((bundle, version)) = newest(source)?.filter(|(_, v)| parse(v) > Some(current))
        else {
            let place = source.display();
            let message = format!(
                "No release newer than {} for {} in {place}. No server was asked.",
                self.current,
                target()
            );
            return Ok(report(self.current, None, false, message));
        };
        if check {
            self.unpack(&bundle, &version, &Stage::new(&env::temp_dir())?)?;
            return Ok(report(
                self.current,
                Some(&version),
                false,
                format!(
                    "War Room {version} is ready to install from {}.",
                    bundle.display()
                ),
            ));
        }

        let parent = install_dir(&self.exe)?;
        let lock = File::open(parent).map_err(|e| failed("open", parent, e))?;
        lock.try_lock()
            .map_err(|e| format!("another update is running in {}: {e}", parent.display()))?;
        // Another update may have finished between the start of this process and the lock.
        if version_of(&self.exe)? != self.current {
            return Err("War Room was changed by another process; run the command again".into());
        }
        // Next to the installed copy, because a rename is atomic only within one file system.
        let stage = Stage::new(parent)?;
        let files = self.unpack(&bundle, &version, &stage)?;
        // Proves that the new program starts here (architecture, system libraries) before it replaces a working one.
        let reported = version_of(&files.join(WAR))?;
        if reported != version {
            return Err(format!(
                "the bundle for {version} contains version {reported}; nothing was changed"
            ));
        }
        replace(&self.exe, &files)?;
        Ok(report(
            self.current,
            Some(&version),
            true,
            format!(
                "War Room {version} is installed. Quit and reopen the desktop app if it is open."
            ),
        ))
    }

    /// Returns the directory with the verified contents of `bundle`, inside `stage`.
    fn unpack(&self, bundle: &Path, version: &str, stage: &Stage) -> Result<PathBuf> {
        let [archive, signature, signers, files] =
            ["bundle", "bundle.sig", "signers", "files"].map(|n| stage.0.join(n));
        copy(bundle, &archive, MAX_BUNDLE)?;
        copy(&suffixed(bundle, ".sig"), &signature, MAX_SIGNATURE)?;
        fs::write(&signers, self.signers).map_err(|e| failed("write", &signers, e))?;
        let message = File::open(&archive).map_err(|e| failed("read", &archive, e))?;
        let mut verify = tool("ssh-keygen")?;
        verify
            .args(["-Y", "verify", "-I", PRINCIPAL, "-n", NAMESPACE, "-f"])
            .arg(&signers)
            .arg("-s")
            .arg(&signature);
        output(verify.stdin(message)).map_err(|e| {
            format!(
                "{} is not signed by a War Room release key; nothing was changed ({e})",
                bundle.display()
            )
        })?;

        // From here on the contents are ours. These checks catch a packaging mistake or a replayed older release.
        let bad = |what: &str| format!("{}: {what}; nothing was changed", bundle.display());
        for name in output(tool("tar")?.arg("-tzf").arg(&archive))?.lines() {
            let mut parts = Path::new(name).components();
            let root = parts.next().and_then(|c| c.as_os_str().to_str());
            if !root.is_some_and(|r| CONTENTS.contains(&r))
                || !parts.all(|c| matches!(c, Component::Normal(_)))
            {
                return Err(bad(&format!("unexpected path {name:?}")));
            }
        }
        DirBuilder::new()
            .mode(0o700)
            .create(&files)
            .map_err(|e| failed("create", &files, e))?;
        output(
            tool("tar")?
                .arg("-xzpf")
                .arg(&archive)
                .arg("--no-same-owner")
                .arg("-C")
                .arg(&files),
        )?;
        inspect(&files).map_err(|e| bad(&e))?;
        let release = fs::read(files.join("release.json")).map_err(|_| bad("no release.json"))?;
        let release: Value =
            serde_json::from_slice(&release).map_err(|_| bad("damaged release.json"))?;
        if release != json!({ "version": version, "target": target() }) {
            return Err(bad(&format!(
                "the signed release is {release}, which does not match the file name"
            )));
        }
        if !files.join(WAR).is_file() {
            return Err(bad("no war program"));
        }
        // Verify the bundle before even executing `war --version`. A dry run
        // must reject the same signing-identity mistakes as an installation.
        #[cfg(target_os = "macos")]
        verify_application(&self.exe, &files)?;
        Ok(files)
    }
}

/// A private directory that is removed on every return path.
struct Stage(PathBuf);

impl Stage {
    fn new(parent: &Path) -> Result<Self> {
        let nanos = SystemTime::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_nanos();
        // The clock can be coarse, and tests do this in parallel.
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".war-room-update-{}-{nanos}-{count}",
            process::id()
        ));
        // Fails if the path exists, so nobody can prepare it in advance.
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| failed("create", &path, e))?;
        Ok(Self(path))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `war-room-0.2.0-macos-aarch64.warroom` → `0.2.0`, for this target only.
fn version_in_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let version = name
        .strip_prefix("war-room-")?
        .strip_suffix(&format!("-{}{EXTENSION}", target()))?;
    parse(version).map(|_| version.to_owned())
}

/// The newest bundle by file name. The name is only a hint: `unpack` compares it with the signed version.
fn newest(source: &Path) -> Result<Option<(PathBuf, String)>> {
    let read = |e| failed("read", source, e);
    if !fs::metadata(source).map_err(read)?.is_dir() {
        let version = version_in_name(source).ok_or_else(|| {
            format!(
                "{} is not named war-room-X.Y.Z-{}{EXTENSION}",
                source.display(),
                target()
            )
        })?;
        return Ok(Some((source.to_owned(), version)));
    }
    let mut found = None;
    for entry in fs::read_dir(source).map_err(read)? {
        let path = entry.map_err(read)?.path();
        if let Some(version) = version_in_name(&path) {
            found = found.max(Some((parse(&version), path, version)));
        }
    }
    Ok(found.map(|(_, path, version)| (path, version)))
}

/// Only plain files and directories that others cannot write. Also flushes them, so that a power loss after the
/// rename cannot leave an empty program.
fn inspect(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|e| failed("read", path, e))?;
    let plain = meta.is_dir() || (meta.is_file() && meta.nlink() == 1);
    if !plain || meta.mode() & 0o7022 != 0 {
        return Err(format!(
            "{} is a link, a special file or has unsafe permissions",
            path.display()
        ));
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(|e| failed("read", path, e))? {
            inspect(&entry.map_err(|e| failed("read", path, e))?.path())?;
        }
    }
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|e| failed("flush", path, e))
}

const NOT_INSTALLED: &str =
    "this `war` was not installed by install.sh, so it cannot replace itself";

/// The bundle that contains `exe`.
#[cfg(target_os = "macos")]
fn app_of(exe: &Path) -> Result<&Path> {
    exe.ancestors()
        .nth(3)
        .filter(|app| {
            app.extension().is_some_and(|e| e == "app") && app.join("Contents/MacOS/war") == exe
        })
        .ok_or_else(|| NOT_INSTALLED.into())
}

/// The directory that holds what will be replaced.
#[cfg(target_os = "macos")]
fn install_dir(exe: &Path) -> Result<&Path> {
    app_of(exe)?.parent().ok_or_else(|| NOT_INSTALLED.into())
}

/// macOS ties Keychain access and privacy permissions to the code signing identity, so a mismatch would lock people out
/// of their own keys. `war` has its own signature inside the app, and the seal of the app does not say whose it is.
#[cfg(target_os = "macos")]
fn verify_application(exe: &Path, files: &Path) -> Result<()> {
    verify_identity(app_of(exe)?, &files.join(APP))?;
    verify_identity(exe, &files.join(WAR))
}

/// `new` is intact and has the code signing identity of the `installed` code.
#[cfg(target_os = "macos")]
fn verify_identity(installed: &Path, new: &Path) -> Result<()> {
    let signature = output(tool("codesign")?.args(["-d", "-r-"]).arg(installed))?;
    let mut verify = tool("codesign")?;
    verify.args(["--verify", "--deep", "--strict"]);
    if let Some(requirement) = signature
        .lines()
        .find_map(|l| l.strip_prefix("designated => "))
    {
        verify.arg("-R").arg(format!("={requirement}"));
    } else if !signature
        .lines()
        .any(|l| l.starts_with("# designated => cdhash "))
    {
        // A local signature matches only its own build, so there is no identity to keep. Anything else is a surprise.
        return Err(
            "cannot read the code signature of the installed app; nothing was changed".into(),
        );
    }
    output(verify.arg(new)).map_err(|e| {
        format!("the new app has a different or damaged code signature; nothing was changed ({e})")
    })?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn replace(exe: &Path, files: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let (app, new) = (app_of(exe)?, files.join(APP));
    // Afterwards the old app is in `files`, and is removed with it.
    renameat_with(CWD, &new, CWD, app, RenameFlags::EXCHANGE).map_err(|e| {
        let hint = "if macOS blocked this, allow your terminal in System Settings > Privacy & Security > App Management";
        format!("{}; nothing was changed; {hint}", failed("replace", app, e.into()))
    })
}

#[cfg(not(target_os = "macos"))]
fn install_dir(exe: &Path) -> Result<&Path> {
    skill_of(exe)?;
    exe.parent().ok_or_else(|| NOT_INSTALLED.into())
}

/// `PREFIX/bin/war` → `PREFIX/share/war-room/skills/war-room/SKILL.md`. It exists only if install.sh put it there.
#[cfg(not(target_os = "macos"))]
fn skill_of(exe: &Path) -> Result<PathBuf> {
    let prefix = exe.ancestors().nth(2).filter(|p| p.join("bin/war") == exe);
    prefix
        .map(|p| p.join("share/war-room").join(SKILL))
        .filter(|s| s.is_file())
        .ok_or_else(|| NOT_INSTALLED.into())
}

#[cfg(not(target_os = "macos"))]
fn replace(exe: &Path, files: &Path) -> Result<()> {
    // The program goes last. If anything stops this in between, the old program still offers the update.
    let skill = skill_of(exe)?;
    fs::rename(files.join(SKILL), &skill).map_err(|e| failed("replace", &skill, e))?;
    fs::rename(files.join(WAR), exe).map_err(|e| failed("replace", exe, e))
}

fn version_of(war: &Path) -> Result<String> {
    let out = output(Command::new(war).arg("--version").stdin(Stdio::null()))?;
    out.trim_end()
        .strip_prefix("war ")
        .map(str::to_owned)
        .ok_or_else(|| format!("{} printed no version", war.display()))
}

/// A system program from a fixed directory, with an empty environment: neither PATH nor a variable can change it.
fn tool(name: &str) -> Result<Command> {
    let path = ["/usr/bin", "/bin"]
        .map(|d| Path::new(d).join(name))
        .into_iter()
        .find(|p| p.is_file());
    let path =
        path.ok_or_else(|| format!("`{name}` is needed to verify updates and is not installed"))?;
    let mut command = Command::new(path);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    Ok(command)
}

/// Standard output of a program that succeeded.
fn output(command: &mut Command) -> Result<String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let out = command
        .output()
        .map_err(|e| format!("cannot run {name}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{name}: {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|_| format!("{name} printed invalid text"))
}

fn copy(from: &Path, to: &Path, max: u64) -> Result<()> {
    let read = |e: io::Error| failed("read", from, e);
    let meta = fs::metadata(from).map_err(read)?;
    if !meta.is_file() || meta.len() > max {
        return Err(format!("{} is not a file or is too large", from.display()));
    }
    let mut source = File::open(from).map_err(read)?.take(max);
    let mut copy = File::create(to).map_err(|e| failed("write", to, e))?;
    io::copy(&mut source, &mut copy).map(drop).map_err(read)
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

fn failed(what: &str, path: &Path, e: io::Error) -> String {
    format!("cannot {what} {}: {e}", path.display())
}

#[cfg(test)]
mod tests;
