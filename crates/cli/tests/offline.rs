//! The built binary without a server. Nothing here reaches a command that opens the OS keychain.

use serde_json::Value;
use std::process::{Command, Output};

fn war(args: &[&str]) -> Output {
    let dir = std::env::temp_dir().join(format!("war-cli-offline-{}", std::process::id()));
    Command::new(env!("CARGO_BIN_EXE_war"))
        .env_clear()
        .env("HOME", &dir)
        .env("WAR_CONFIG_DIR", &dir)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn failures_are_one_json_document_on_stderr_with_a_stable_exit_code() {
    for (args, exit, code) in [
        (&["--json", "frobnicate"][..], 2, "usage"),
        (&["task", "--json"], 2, "usage"),
        (&["--json", "--op-id", "short", "status"], 2, "usage"),
        (
            &["--json", "--endpoint", "http://war.example", "doctor"],
            2,
            "usage",
        ),
        (
            &["--json", "submit", "1", "--file", "/does/not/exist"],
            2,
            "usage",
        ),
        (&["--json", "comment", "1", "-"], 2, "usage"),
        (&["--json", "status"], 8, "not_configured"),
        (&["watch"], 8, "not_configured"),
        (&["--json", "update", "--online"], 8, "not_configured"),
        // Bare `war` launches the installed app even with an empty HOME on macOS.
        (
            &["--json", "workspace", "select", "missing"],
            3,
            "not_found",
        ),
        #[cfg(target_os = "linux")]
        (&["--json"], 3, "not_found"),
    ] {
        let out = war(args);
        assert_eq!(out.status.code(), Some(exit), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?}: {out:?}");
        let document: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(document["ok"], false);
        assert_eq!(document["error"]["code"], code, "{args:?}");
        assert_eq!(document["error"]["exit_code"], exit);
    }
}

/// A setup that cannot connect can still be updated from a file.
#[test]
fn a_local_update_needs_no_configuration() {
    let out = Command::new(env!("CARGO_BIN_EXE_war"))
        .env_clear()
        .env("WAR_CONFIG_DIR", "/does/not/exist")
        .env("WAR_UPDATE_BUNDLE", env!("CARGO_MANIFEST_DIR"))
        .args(["--json", "update", "--check"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let document: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(document["data"]["current"], env!("CARGO_PKG_VERSION"));
    assert_eq!(document["data"]["latest"], Value::Null);
    assert_eq!(document["data"]["update_available"], false);
}

#[test]
fn help_and_version_succeed_on_stdout() {
    let version = war(&["--version"]);
    assert!(version.status.success());
    assert_eq!(
        version.stdout,
        format!("war {}\n", env!("CARGO_PKG_VERSION")).as_bytes()
    );
    assert!(war(&["review", "submit", "--help"]).status.success());
}

#[cfg(not(feature = "insecure-loopback"))]
#[test]
fn a_normal_build_refuses_plaintext_even_on_loopback() {
    let out = war(&["--endpoint", "ws://127.0.0.1:9", "doctor"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

#[test]
fn the_cli_has_no_graphical_dependency() {
    // Check the build on this host. `--target all` also fetches crates for
    // unrelated platforms, which are absent on a fresh offline Linux build.
    let out = Command::new(env!("CARGO"))
        .args([
            "tree",
            "--frozen",
            "-p",
            "war-cli",
            "-e",
            "normal,build",
            "--prefix",
            "none",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let tree = String::from_utf8(out.stdout).unwrap();
    for banned in [
        "gpui",
        "war-ui",
        "war-motion",
        "war-desktop",
        "metal ",
        "wayland",
        "x11",
        "winit",
    ] {
        assert!(
            !tree.lines().any(|l| l.starts_with(banned)),
            "{banned} is in the CLI:\n{tree}"
        );
    }
}
