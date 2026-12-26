//! One local process group: a fixed command line, a bounded log, and an end that nothing outlives.

use std::{
    ffi::OsString,
    fs,
    io::{self, Read as _, Write as _},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, time::timeout};
use war_client::runtime::{Access, Adapter, Settings, search_path};

/// Rest of the output is read and dropped, so that a runner never blocks on it.
const LOG_MAX: u64 = 1024 * 1024;
const LOGS_KEPT: usize = 20;
/// The guard gives a group five seconds between TERM and KILL.
const ENDS_WITHIN: Duration = Duration::from_secs(8);

/// Waits for the end of its input. That comes when we drop our side, and also when this whole program dies, however
/// that happened. So a runner cannot go on without the runtime that has to renew its lease.
const GUARD: &str = r#"read -r _
kill -s TERM -- "-$1" 2>/dev/null || exit 0
i=0
while [ "$i" -lt 25 ] && kill -s 0 -- "-$1" 2>/dev/null; do sleep 0.2; i=$((i + 1)); done
kill -s KILL -- "-$1" 2>/dev/null
exit 0"#;

/// Everything comes from the settings on this machine. The request itself is on stdin, so that no other user sees it
/// in the process list.
pub(super) fn command(settings: &Settings, war: &Path) -> Command {
    let mut cmd = Command::new(&settings.executable);
    let model = settings.model.as_ref().map(|m| format!("--model={m}"));
    let access = |read_only: &str, edit: &str| match settings.access {
        Access::Inherit => None,
        Access::ReadOnly => Some(read_only.to_owned()),
        Access::Edit => Some(edit.to_owned()),
    };
    match settings.adapter {
        Adapter::Codex => cmd
            .args(["exec", "--color=never"])
            .args(model)
            .args(access("--sandbox=read-only", "--sandbox=workspace-write"))
            .arg("-"),
        Adapter::Claude => cmd.arg("--print").args(model).args(access(
            "--permission-mode=plan",
            "--permission-mode=acceptEdits",
        )),
        // Without a terminal, Gemini reads the prompt from stdin and exits after the answer.
        Adapter::Gemini => cmd
            .args(model)
            .args(access("--approval-mode=plan", "--approval-mode=auto_edit")),
        Adapter::Custom => &mut cmd,
    };
    scrub(&mut cmd);
    if let Some(model) = &settings.model {
        cmd.env("WAR_MODEL", model);
    }
    let dirs: Vec<&Path> = [war, &settings.executable]
        .iter()
        .filter_map(|p| p.parent())
        .collect();
    if let Ok(path) = std::env::join_paths(search_path(&dirs)) {
        cmd.env("PATH", path);
    }
    cmd.env("WAR_ACCESS", settings.access.as_str())
        .current_dir(&settings.cwd);
    cmd
}

/// Our own variables, such as another profile or a retry ID, must not reach the runner's `war`.
pub(super) fn scrub(cmd: &mut Command) {
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("WAR_") && !keep(&name) {
            cmd.env_remove(name);
        }
    }
}

/// A development build reads its test keys from a file.
fn keep(name: &OsString) -> bool {
    cfg!(feature = "insecure-loopback") && name == "WAR_DEV_KEYSTORE"
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ending<T> {
    /// The process started, but the group was not observed to exit.
    Unconfirmed,
    /// `None` if a signal ended it.
    Exited(Option<i32>),
    TimedOut,
    Stopped(T),
}

/// Errors mean the command did not launch. Once spawned, distinguish a confirmed
/// stop from losing supervision. Without a log, output goes to our own stderr.
pub(super) async fn supervise<T>(
    mut command: Command,
    prompt: &str,
    log: Option<fs::File>,
    limit: Duration,
    stop: impl Future<Output = T>,
    started: impl FnOnce(u32),
) -> io::Result<Ending<T>> {
    let (input, mut request) = io::pipe()?;
    // Far below the size of any pipe buffer, so this does not wait for a reader.
    if prompt.len() > 4096 {
        return Err(io::Error::other("the prompt is too long"));
    }
    request.write_all(prompt.as_bytes())?;
    drop(request);
    command.stdin(input).process_group(0).kill_on_drop(true);
    let record_to = match log {
        Some(log) => {
            let (output, both) = io::pipe()?;
            command.stdout(both.try_clone()?).stderr(both);
            Some((output, log))
        }
        None => {
            command.stdout(io::stderr()).stderr(io::stderr());
            None
        }
    };
    let mut child = command.spawn()?;
    // It holds our copies of the pipe. With them the log would never end.
    drop(command);
    let Some(group) = child.id() else {
        return Ok(Ending::Unconfirmed);
    };
    let guard = Command::new("/bin/sh")
        .args(["-c", GUARD, "sh", &group.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir("/")
        // A service manager and Ctrl-C signal our group. The guard has to outlive that.
        .process_group(0)
        .spawn();
    let mut guard = match guard {
        Ok(guard) => guard,
        Err(_) => {
            started(group);
            child.kill().await.ok();
            return Ok(Ending::Unconfirmed);
        }
    };
    let line = guard.stdin.take();
    started(group);
    // A thread of its own: a process that left the group may hold the pipe open, and nothing waits for that.
    if let Some((output, log)) = record_to {
        std::thread::spawn(move || record(output, log));
    }

    let ending = tokio::select! {
        biased;
        status = child.wait() => match status {
            Ok(status) => Ending::Exited(status.code()),
            Err(_) => Ending::Unconfirmed,
        },
        why = stop => Ending::Stopped(why),
        () = tokio::time::sleep(limit) => Ending::TimedOut,
    };
    drop(line);
    let gone = async {
        child.wait().await?;
        guard.wait().await
    };
    if !matches!(timeout(ENDS_WITHIN, gone).await, Ok(Ok(status)) if status.success()) {
        return Ok(Ending::Unconfirmed);
    }
    Ok(ending)
}

fn record(mut output: io::PipeReader, mut log: fs::File) {
    let kept = io::copy(&mut (&mut output).take(LOG_MAX), &mut log);
    if kept.is_ok_and(|n| n == LOG_MAX) {
        log.write_all(b"\n[the rest is not recorded]\n").ok();
    }
    io::copy(&mut output, &mut io::sink()).ok();
}

/// Names are time-ordered IDs, so the oldest logs sort first.
pub(super) fn open_log(dir: &Path, name: &str) -> io::Result<fs::File> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let mut private = fs::DirBuilder::new();
    private.recursive(true).mode(0o700).create(dir)?;
    let mut old: Vec<_> = fs::read_dir(dir)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "log"))
        .collect();
    old.sort();
    let excess = (old.len() + 1).saturating_sub(LOGS_KEPT);
    for path in &old[..excess] {
        fs::remove_file(path).ok();
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.open(dir.join(format!("{name}.log")))
}

/// Whether anything of a group from before a crash is left.
pub(super) async fn is_alive(group: u32) -> bool {
    let status = Command::new("/bin/sh")
        .args(["-c", r#"kill -s 0 -- "-$1" 2>/dev/null"#, "sh"])
        .arg(group.to_string())
        .stdin(Stdio::null())
        .status()
        .await;
    // A failed check cannot certify that the group has disappeared.
    !matches!(status, Ok(s) if s.code() == Some(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::pending, time::Instant};
    use war_client::Endpoint;

    fn settings(adapter: Adapter) -> Settings {
        Settings::new(
            "0199f0c0-0000-7000-8000-000000000001",
            Endpoint::parse("wss://war.example").unwrap(),
            "scout",
            &"a".repeat(43),
            adapter,
            "/opt/agents/bin/agent".into(),
            "/tmp".into(),
        )
    }

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }

    fn log(dir: &Path) -> Option<fs::File> {
        Some(fs::File::create(dir.join("log")).unwrap())
    }

    async fn dead(group: u32) {
        for _ in 0..50 {
            if !is_alive(group).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("group {group} is still alive");
    }

    #[test]
    fn no_adapter_turns_its_sandbox_or_approvals_off() {
        let args = |adapter, access| {
            let mut s = settings(adapter);
            (s.model, s.access) = (Some("m-1".into()), access);
            let cmd = command(&s, Path::new("/apps/war"));
            let std = cmd.as_std();
            assert_eq!(std.get_program(), "/opt/agents/bin/agent");
            assert_eq!(std.get_current_dir(), Some(Path::new("/tmp")));
            let path = std.get_envs().find(|(k, _)| *k == "PATH").unwrap().1;
            let path = path.unwrap().to_str().unwrap();
            assert!(path.starts_with("/apps:/opt/agents/bin:"), "{path}");
            let args = std.get_args().map(|a| a.to_str().unwrap().to_owned());
            args.collect::<Vec<_>>().join(" ")
        };
        for (adapter, inherit, read_only, edit) in [
            (
                Adapter::Codex,
                "exec --color=never --model=m-1 -",
                "exec --color=never --model=m-1 --sandbox=read-only -",
                "exec --color=never --model=m-1 --sandbox=workspace-write -",
            ),
            (
                Adapter::Claude,
                "--print --model=m-1",
                "--print --model=m-1 --permission-mode=plan",
                "--print --model=m-1 --permission-mode=acceptEdits",
            ),
            (
                Adapter::Gemini,
                "--model=m-1",
                "--model=m-1 --approval-mode=plan",
                "--model=m-1 --approval-mode=auto_edit",
            ),
            (Adapter::Custom, "", "", ""),
        ] {
            assert_eq!(args(adapter, Access::Inherit), inherit);
            assert_eq!(args(adapter, Access::ReadOnly), read_only);
            assert_eq!(args(adapter, Access::Edit), edit);
        }
    }

    #[tokio::test]
    async fn the_request_is_on_stdin_and_both_outputs_are_in_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = sh("cat; echo problem >&2; exit 3");
        let limit = Duration::from_secs(20);
        let ending = supervise(
            cmd,
            "hello\n",
            log(dir.path()),
            limit,
            pending::<()>(),
            |_| (),
        )
        .await
        .unwrap();
        assert_eq!(ending, Ending::Exited(Some(3)));
        // The log is written by a thread.
        for _ in 0..50 {
            if fs::read(dir.path().join("log")).unwrap() == b"hello\nproblem\n" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the log is incomplete");
    }

    #[tokio::test]
    async fn nothing_in_the_group_outlives_its_run() {
        let dir = tempfile::tempdir().unwrap();
        let long = Duration::from_secs(60);
        // Exits at once, but leaves a process behind.
        let mut group = 0;
        let cmd = sh("sleep 60 & exit 0");
        let ending = supervise(cmd, "", log(dir.path()), long, pending::<()>(), |g| {
            group = g
        });
        assert_eq!(ending.await.unwrap(), Ending::Exited(Some(0)));
        assert!(!is_alive(group).await);

        let cmd = sh("sleep 60 & wait");
        let short = Duration::from_millis(300);
        let ending = supervise(cmd, "", log(dir.path()), short, pending::<()>(), |g| {
            group = g
        });
        assert_eq!(ending.await.unwrap(), Ending::TimedOut);
        assert!(!is_alive(group).await);

        // Ignores a polite request.
        let begun = Instant::now();
        let cmd = sh("trap '' TERM; sleep 60 & while :; do sleep 1; done");
        let stop = tokio::time::sleep(short);
        let ending = supervise(cmd, "", log(dir.path()), long, stop, |g| group = g);
        assert_eq!(ending.await.unwrap(), Ending::Stopped(()));
        assert!(!is_alive(group).await);
        assert!(begun.elapsed() < Duration::from_secs(20));
    }

    #[tokio::test]
    async fn an_abandoned_run_is_ended_too() {
        let dir = tempfile::tempdir().unwrap();
        let mut group = 0;
        let cmd = sh("sleep 60 & wait");
        let long = Duration::from_secs(60);
        let run = supervise(cmd, "", log(dir.path()), long, pending::<()>(), |g| {
            group = g
        });
        timeout(Duration::from_millis(300), run).await.unwrap_err();
        dead(group).await;
    }

    #[test]
    fn logs_are_private_and_limited() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("runs");
        for i in 0..LOGS_KEPT + 5 {
            open_log(&logs, &format!("{i:03}")).unwrap();
        }
        let mut names: Vec<_> = fs::read_dir(&logs)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        names.sort();
        assert_eq!(names.len(), LOGS_KEPT);
        assert!(names[0].ends_with("005.log"));
        let mode = fs::metadata(&names[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let (read, mut write) = io::pipe().unwrap();
        let path = dir.path().join("big");
        let file = fs::File::create(&path).unwrap();
        let writer = std::thread::spawn(move || write.write_all(&vec![b'x'; 3 << 20]).unwrap());
        record(read, file);
        writer.join().unwrap();
        assert!(fs::metadata(path).unwrap().len() < LOG_MAX + 100);
    }
}
