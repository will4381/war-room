//! Uses the real tools with throwaway keys and programs in a temporary directory. Nothing is installed.

use super::*;
use std::os::unix::fs::{PermissionsExt as _, symlink};

fn sh(program: &str, args: &[&dyn AsRef<std::ffi::OsStr>]) {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).env("COPYFILE_DISABLE", "1");
    for arg in args {
        command.arg(arg);
    }
    output(&mut command).unwrap();
}

struct Fixture {
    stage: Stage,
    signers: String,
    exe: PathBuf,
}

impl Fixture {
    /// An installed copy of 0.1.0, a trusted key and an unknown key.
    fn new() -> Self {
        let stage = Stage::new(&env::temp_dir().canonicalize().unwrap()).unwrap();
        let dir = &stage.0;
        for name in ["key", "other"] {
            sh(
                "ssh-keygen",
                &[
                    &"-q",
                    &"-t",
                    &"ed25519",
                    &"-N",
                    &"",
                    &"-C",
                    &"test",
                    &"-f",
                    &dir.join(name),
                ],
            );
        }
        let key = fs::read_to_string(dir.join("key.pub")).unwrap();
        let signers = format!("# test\n{PRINCIPAL} namespaces=\"{NAMESPACE}\" {key}");
        fs::create_dir(dir.join("downloads")).unwrap();
        let payload = dir.join("installed");
        payload_of(&payload, "0.1.0", ID);
        let exe = if cfg!(target_os = "macos") {
            payload.join(WAR)
        } else {
            let prefix = dir.join("prefix");
            fs::create_dir_all(prefix.join("bin")).unwrap();
            fs::create_dir_all(prefix.join("share/war-room")).unwrap();
            fs::rename(payload.join("skills"), prefix.join("share/war-room/skills")).unwrap();
            fs::rename(payload.join(WAR), prefix.join("bin/war")).unwrap();
            prefix.join("bin/war")
        };
        Self {
            stage,
            signers,
            exe,
        }
    }

    fn downloads(&self) -> PathBuf {
        self.stage.0.join("downloads")
    }

    fn run(&self, check: bool) -> Result<Value> {
        self.run_from(&self.downloads(), check)
    }

    fn run_from(&self, source: &Path, check: bool) -> Result<Value> {
        let current = version_of(&self.exe).unwrap();
        Updater {
            exe: self.exe.clone(),
            current: &current,
            signers: &self.signers,
        }
        .run(source, check)
    }

    /// Replaces all downloads with one bundle named `version`, signed by the trusted key.
    fn bundle(&self, version: &str, edit: impl FnOnce(&Path)) -> PathBuf {
        let (payload, downloads) = (self.stage.0.join("payload"), self.downloads());
        for dir in [&payload, &downloads] {
            let _ = fs::remove_dir_all(dir);
        }
        fs::create_dir(&downloads).unwrap();
        payload_of(&payload, version, ID);
        edit(&payload);
        // As in scripts/package.sh: the modes must not depend on the umask.
        sh("chmod", &[&"-R", &"go-w", &payload]);
        let bundle = downloads.join(format!("war-room-{version}-{}{EXTENSION}", target()));
        let mut names: Vec<_> = fs::read_dir(&payload)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        let mut args: Vec<&dyn AsRef<std::ffi::OsStr>> = vec![&"-czf", &bundle, &"-C", &payload];
        args.extend(names.iter().map(|n| n as &dyn AsRef<std::ffi::OsStr>));
        sh("tar", &args);
        self.sign(&bundle, "key", NAMESPACE);
        bundle
    }

    fn sign(&self, bundle: &Path, key: &str, namespace: &str) {
        let _ = fs::remove_file(suffixed(bundle, ".sig"));
        sh(
            "ssh-keygen",
            &[
                &"-q",
                &"-Y",
                &"sign",
                &"-f",
                &self.stage.0.join(key),
                &"-n",
                &namespace,
                &bundle,
            ],
        );
    }

    /// The update fails with `reason`, the old version still works and no temporary file is left behind.
    #[track_caller]
    fn refuses(&self, reason: &str) {
        let error = self.run(false).unwrap_err();
        assert!(error.contains(reason), "{error}");
        self.is(&version_of(&self.exe).unwrap(), "0.1.0");
    }

    #[track_caller]
    fn is(&self, actual: &str, expected: &str) {
        assert_eq!(actual, expected);
        let parent = install_dir(&self.exe).unwrap();
        let hidden = |e: io::Result<fs::DirEntry>| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".war-room")
        };
        assert!(!fs::read_dir(parent).unwrap().any(hidden));
    }
}

const ID: &str = "test.war-room";

/// The unpacked contents of a release: real programs, and a real ad hoc signature on macOS.
fn payload_of(dir: &Path, version: &str, id: &str) {
    let war = dir.join(WAR);
    fs::create_dir_all(war.parent().unwrap()).unwrap();
    program(&war, version);
    let release = json!({ "version": version, "target": target() });
    fs::write(dir.join("release.json"), release.to_string()).unwrap();
    #[cfg(target_os = "macos")]
    {
        let contents = dir.join(APP).join("Contents");
        fs::copy(&war, contents.join("MacOS/war-desktop")).unwrap();
        fs::write(
            contents.join("Info.plist"),
            include_str!("../../../../packaging/Info.plist"),
        )
        .unwrap();
        codesign(dir, id);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = id;
        fs::create_dir_all(dir.join("skills/war-room")).unwrap();
        fs::write(dir.join(SKILL), version).unwrap();
    }
}

fn program(path: &Path, version: &str) {
    let source = path.with_extension("rs");
    fs::write(
        &source,
        format!("fn main() {{ println!(\"war {version}\") }}"),
    )
    .unwrap();
    sh("rustc", &[&"-o", &path, &source]);
    fs::remove_file(source).unwrap();
}

/// `scripts/package-app.sh` with `-`: only a hash, no identity.
#[cfg(target_os = "macos")]
fn codesign_locally(dir: &Path) {
    for path in [dir.join(WAR), dir.join(APP)] {
        sh(
            "codesign",
            &[
                &"--force",
                &"--sign",
                &"-",
                &"--identifier",
                &"test.local",
                &path,
            ],
        );
    }
}

#[cfg(target_os = "macos")]
fn codesign(dir: &Path, id: &str) {
    codesign_each(dir, id, id);
}

#[cfg(target_os = "macos")]
fn codesign_each(dir: &Path, war: &str, app: &str) {
    for (path, id) in [(dir.join(WAR), war), (dir.join(APP), app)] {
        let requirement = format!("=designated => identifier \"{id}\"");
        sh(
            "codesign",
            &[
                &"--force",
                &"--sign",
                &"-",
                &"--identifier",
                &id,
                &"--requirements",
                &requirement,
                &path,
            ],
        );
    }
}

#[test]
fn installs_a_signed_update_once() {
    let f = Fixture::new();
    assert_eq!(f.run(true).unwrap()["update_available"], false);
    f.bundle("0.2.0", |_| ());

    let check = f.run(true).unwrap();
    assert_eq!(
        (&check["update_available"], &check["latest"]),
        (&json!(true), &json!("0.2.0"))
    );
    f.is(&version_of(&f.exe).unwrap(), "0.1.0");

    let lock = File::open(install_dir(&f.exe).unwrap()).unwrap();
    lock.lock().unwrap();
    f.refuses("another update is running");
    drop(lock);

    let done = f.run(false).unwrap();
    assert_eq!(
        (&done["updated"], &done["current"]),
        (&json!(true), &json!("0.2.0"))
    );
    f.is(&version_of(&f.exe).unwrap(), "0.2.0");
    #[cfg(target_os = "macos")]
    sh(
        "codesign",
        &[
            &"--verify",
            &"--deep",
            &"--strict",
            &app_of(&f.exe).unwrap(),
        ],
    );
    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        fs::read_to_string(skill_of(&f.exe).unwrap()).unwrap(),
        "0.2.0"
    );

    // The same or an older release is not an update.
    assert_eq!(f.run(false).unwrap()["updated"], false);
    f.bundle("0.1.9", |_| ());
    assert_eq!(f.run(false).unwrap()["updated"], false);
}

/// What `--online` and the desktop app do with a download.
#[test]
fn takes_one_exact_bundle_and_never_a_neighbor_or_an_older_one() {
    let f = Fixture::new();
    let old = f.bundle("0.0.9", |_| ());
    let report = f.run_from(&old, false).unwrap();
    assert_eq!((&report["latest"], &report["updated"]), {
        (&Value::Null, &json!(false))
    });

    let bundle = f.bundle("0.2.0", |_| ());
    // Newer and unsigned: choosing it would fail.
    fs::write(
        bundle.with_file_name(format!("war-room-0.3.0-{}{EXTENSION}", target())),
        "",
    )
    .unwrap();
    assert_eq!(f.run_from(&bundle, true).unwrap()["latest"], "0.2.0");
    assert_eq!(f.run_from(&bundle, false).unwrap()["updated"], true);
    f.is(&version_of(&f.exe).unwrap(), "0.2.0");
}

#[test]
fn refuses_anything_that_the_release_key_did_not_sign() {
    let mut f = Fixture::new();
    let bundle = f.bundle("0.2.0", |_| ());
    f.sign(&bundle, "other", NAMESPACE);
    f.refuses("not signed");
    f.sign(&bundle, "key", "file");
    f.refuses("not signed");
    fs::remove_file(suffixed(&bundle, ".sig")).unwrap();
    f.refuses("cannot read");

    let bundle = f.bundle("0.2.0", |_| ());
    let mut bytes = fs::read(&bundle).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&bundle, bytes).unwrap();
    f.refuses("not signed");

    f.bundle("0.2.0", |_| ());
    f.signers = "# no key yet\n\n".into();
    f.refuses("no release key");
}

#[test]
fn refuses_signed_bundles_with_the_wrong_contents() {
    let f = Fixture::new();
    // An older signed release under a newer name.
    let old = f.bundle("0.2.0", |_| ());
    let new = old.with_file_name(format!("war-room-0.3.0-{}{EXTENSION}", target()));
    fs::rename(suffixed(&old, ".sig"), suffixed(&new, ".sig")).unwrap();
    fs::rename(&old, &new).unwrap();
    f.refuses("does not match the file name");

    f.bundle("0.2.0", |p| {
        fs::write(
            p.join("release.json"),
            r#"{"version":"0.2.0","target":"plan9-mips"}"#,
        )
        .unwrap()
    });
    f.refuses("does not match the file name");
    f.bundle("0.2.0", |p| fs::write(p.join("extra"), "").unwrap());
    f.refuses("unexpected path");
    f.bundle("0.2.0", |p| {
        fs::remove_file(p.join("release.json")).unwrap();
        symlink("/etc/hosts", p.join("release.json")).unwrap();
    });
    f.refuses("is a link");
    f.bundle("0.2.0", |p| {
        fs::set_permissions(p.join(WAR), fs::Permissions::from_mode(0o4755)).unwrap()
    });
    f.refuses("unsafe permissions");
    f.bundle("0.2.0", |p| {
        program(&p.join(WAR), "0.1.5");
        #[cfg(target_os = "macos")]
        codesign(p, ID);
    });
    f.refuses("contains version 0.1.5");
}

#[cfg(target_os = "macos")]
#[test]
fn refuses_an_app_with_another_code_signature() {
    let f = Fixture::new();
    f.bundle("0.2.0", |p| codesign(p, "test.other"));
    assert!(
        f.run(true)
            .unwrap_err()
            .contains("different or damaged code signature")
    );
    f.refuses("different or damaged code signature");
    // The app itself is right, but it holds a `war` that could not read the keys of the installed one.
    f.bundle("0.2.0", |p| codesign_each(p, "test.other", ID));
    assert!(
        f.run(true)
            .unwrap_err()
            .contains("different or damaged code signature")
    );
    f.refuses("different or damaged code signature");
    f.bundle("0.2.0", |p| {
        fs::write(p.join(APP).join("Contents/Info.plist"), "changed").unwrap()
    });
    assert!(
        f.run(true)
            .unwrap_err()
            .contains("different or damaged code signature")
    );
    f.refuses("different or damaged code signature");
}

#[cfg(target_os = "macos")]
#[test]
fn updates_a_locally_signed_app_but_never_drops_an_identity() {
    let f = Fixture::new();
    f.bundle("0.2.0", codesign_locally);
    f.refuses("different or damaged code signature");
    codesign_locally(&f.stage.0.join("installed"));
    assert_eq!(f.run(false).unwrap()["updated"], true);
    f.is(&version_of(&f.exe).unwrap(), "0.2.0");
    // Moving to a signature with an identity is allowed, and then binding.
    f.bundle("0.3.0", |_| ());
    assert_eq!(f.run(false).unwrap()["updated"], true);
    f.bundle("0.4.0", codesign_locally);
    assert!(
        f.run(false)
            .unwrap_err()
            .contains("different or damaged code signature")
    );
    f.is(&version_of(&f.exe).unwrap(), "0.3.0");
}

#[test]
fn refuses_to_replace_a_development_build() {
    let mut f = Fixture::new();
    f.bundle("0.2.0", |_| ());
    let copy = f.stage.0.join("war");
    fs::copy(&f.exe, &copy).unwrap();
    f.exe = copy;
    assert!(
        f.run(false)
            .unwrap_err()
            .contains("outside a War Room installation")
    );
    assert_eq!(version_of(&f.exe).unwrap(), "0.1.0");
}

#[test]
fn versions_are_strict_and_ordered() {
    assert!(parse("0.10.0") > parse("0.9.9"));
    for bad in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "1.2.3-rc1",
        "01.2.3",
        "+1.2.3",
        "1.2.x",
    ] {
        assert_eq!(parse(bad), None, "{bad}");
    }
    let name =
        |v: &str| version_in_name(Path::new(&format!("war-room-{v}-{}{EXTENSION}", target())));
    assert_eq!(name("1.2.3").as_deref(), Some("1.2.3"));
    assert_eq!(name("1.2.3-beta"), None);
    assert_eq!(
        version_in_name(Path::new("war-room-1.2.3-plan9-mips.warroom")),
        None
    );
}
