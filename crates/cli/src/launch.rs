//! `war` without a command: start the desktop app that was installed with this binary.

use crate::output::{Code, Error, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BINARY: &str = "war-desktop";
const BUNDLE: &str = "War Room.app";

pub fn desktop() -> Result<PathBuf> {
    let missing = |why: &str| {
        Error::new(
            Code::NotFound,
            format!("{why}. Every command works without it; see `war --help`"),
        )
    };
    // Symlinks are resolved: `war` is usually a link into the bundle or a versioned directory.
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| Error::new(Code::Internal, format!("cannot locate this program: {e}")))?;
    let app =
        find(&exe).ok_or_else(|| missing("the desktop app is not installed next to `war`"))?;
    let has_display = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if cfg!(target_os = "linux") && !has_display("DISPLAY") && !has_display("WAYLAND_DISPLAY") {
        return Err(missing("there is no display here"));
    }
    let failed =
        |e: &dyn std::fmt::Display| missing(&format!("cannot open {}: {e}", app.display()));
    if app.extension().is_some_and(|e| e == "app") {
        // `open` reports a missing window server, for example over SSH.
        let out = Command::new("/usr/bin/open")
            .arg(&app)
            .output()
            .map_err(|e| failed(&e))?;
        if !out.status.success() {
            return Err(failed(
                &String::from_utf8_lossy(&out.stderr)
                    .trim()
                    .trim_end_matches('.'),
            ));
        }
    } else {
        let mut command = Command::new(&app);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Its own process group, so that Ctrl-C in this terminal does not close the app.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command.spawn().map_err(|e| failed(&e))?;
    }
    Ok(app)
}

fn find(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let bundle = |p: &Path| p.extension().is_some_and(|e| e == "app") && p.is_dir();
    if cfg!(target_os = "macos") {
        // Inside the bundle first: starting its binary directly would lose the app's icon and identity.
        if let Some(app) = exe.ancestors().find(|p| bundle(p)) {
            return Some(app.to_owned());
        }
        let app = dir.join(BUNDLE);
        if bundle(&app) {
            return Some(app);
        }
    }
    let sibling = dir.join(BINARY);
    if sibling.is_file() {
        return Some(sibling);
    }
    let installed = Path::new("/Applications").join(BUNDLE);
    (cfg!(target_os = "macos") && bundle(&installed)).then_some(installed)
}
