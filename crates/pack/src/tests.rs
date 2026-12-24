use super::*;
use std::os::unix::fs::symlink;
use tempfile::tempdir;

fn put(root: &Path, name: &str, contents: &[u8], mode: u32) {
    let file = root.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, contents).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn mounted_app_recreates_the_same_signed_bytes() {
    let scratch = tempdir().unwrap();
    let build = scratch.path().join("build");
    let disk = scratch.path().join("disk");
    let binary = "War Room.app/Contents/MacOS/war";
    let info = "War Room.app/Contents/Info.plist";
    let ticket = "War Room.app/Contents/CodeResources";
    put(&build, binary, b"executable", 0o755);
    put(&build, info, b"manifest", 0o644);
    put(&build, ticket, b"stapled ticket", 0o644);
    put(&disk, ticket, b"stapled ticket", 0o444);
    put(&disk, info, b"manifest", 0o444);
    put(&disk, binary, b"executable", 0o555);
    put(&disk, ".DS_Store", b"finder", 0o444);
    put(&disk, ".release.sig", b"detached signature", 0o444);
    symlink("/Applications", disk.join("Applications")).unwrap();
    let pack = |dir: &Path| {
        let archive = dir.join("update");
        bundle("1.2.3", "macos-aarch64", dir, &archive).unwrap();
        fs::read(archive).unwrap()
    };
    let bytes = pack(&build);
    assert_eq!(bytes, pack(&disk));
    let mut archive = Archive::new(GzDecoder::new(&bytes[..]));
    let expanded = scratch.path().join("unzipped");
    archive.unpack(&expanded).unwrap();
    assert_eq!(fs::read(expanded.join(ticket)).unwrap(), b"stapled ticket");
    assert_eq!(
        fs::read_to_string(expanded.join("release.json")).unwrap(),
        "{\"version\":\"1.2.3\",\"target\":\"macos-aarch64\"}\n"
    );
    assert_ne!(
        expanded
            .join(binary)
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0
    );
    assert!(!expanded.join(".DS_Store").exists());
}

#[test]
fn app_may_not_import_other_files() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(APP)).unwrap();
    symlink("/tmp", root.join(APP).join("extra")).unwrap();
    assert!(bundle("0.1.5", "macos-aarch64", root, &root.join("out")).is_err());
    assert!(bundle("0.1.05", "linux-aarch64", root, &root.join("bad")).is_err());
    assert!(!root.join("bad").exists());
}

#[test]
fn linux_prefix_round_trips_and_trailing_bytes_are_rejected() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    put(root, "war", b"executable", 0o755);
    put(root, GUIDE, b"guide", 0o644);
    put(root, "release.sig", b"signature", 0o644);
    let mut bytes = linux(root, Vec::new()).unwrap();
    let file = root.join("download.tar.gz");
    fs::write(&file, &bytes).unwrap();
    let extracted = root.join("extracted");
    extract_linux(&file, &extracted).unwrap();
    for (_, path, mode) in LINUX {
        let entry = extracted.join(path);
        assert_eq!(
            fs::read(&entry).unwrap(),
            fs::read(root.join(path)).unwrap()
        );
        assert_eq!(entry.metadata().unwrap().permissions().mode() & 0o777, mode);
    }
    let target = "linux-aarch64";
    bundle("1.0.1", target, root, &root.join("before")).unwrap();
    bundle("1.0.1", target, &extracted, &root.join("after")).unwrap();
    assert_eq!(
        fs::read(root.join("before")).unwrap(),
        fs::read(root.join("after")).unwrap()
    );
    bytes.extend_from_slice(b"trailing data");
    fs::write(&file, bytes).unwrap();
    assert!(extract_linux(&file, &root.join("reject")).is_err());
}

#[test]
fn reject_links_and_unknown_entries_in_the_download() {
    let scratch = tempdir().unwrap();
    for (i, path) in ["bin/war", "extra"].into_iter().enumerate() {
        let mut builder = archive(Vec::new());
        let mut header = Header::new_ustar();
        header.set_entry_type(if i == 0 {
            tar::EntryType::Symlink
        } else {
            tar::EntryType::Regular
        });
        header.set_link_name("elsewhere").unwrap();
        header.set_size(0);
        header.set_path(path).unwrap();
        header.set_cksum();
        builder.append(&header, io::empty()).unwrap();
        let file = scratch.path().join("bad.tar.gz");
        fs::write(&file, builder.into_inner().unwrap().finish().unwrap()).unwrap();
        let dest = scratch.path().join(i.to_string());
        assert!(extract_linux(&file, &dest).is_err());
        assert!(dest.join("war").symlink_metadata().is_err());
    }
}
