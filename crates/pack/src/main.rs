//! Convert native downloads to the same signed tarball the installed updater already understands.
//! Use only file names, contents and executable bits. DMG ownership, directory order and timestamps
//! change on mount. They must have no effect on the signed bytes.
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use tar::{Archive, Builder, Header};

const APP: &str = "War Room.app";
const GUIDE: &str = "skills/war-room/SKILL.md";
const LINUX: [(&str, &str, u32); 3] = [
    ("bin/war", "war", 0o755),
    ("share/war-room/skills/war-room/SKILL.md", GUIDE, 0o644),
    ("share/war-room/release.sig", "release.sig", 0o644),
];
const MAX: usize = 128 * 1024 * 1024;

fn bad(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn archive<W: Write>(dest: W) -> Builder<GzEncoder<W>> {
    Builder::new(GzEncoder::new(dest, Compression::fast()))
}

fn append<W: Write>(tar: &mut Builder<W>, name: &Path, mode: u32, bytes: &[u8]) -> io::Result<()> {
    let mut header = Header::new_ustar();
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(bytes.len() as u64);
    header.set_mode(mode);
    header.set_path(name)?;
    header.set_cksum();
    tar.append(&header, bytes)
}

fn collect(files: &mut Vec<PathBuf>, dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            collect(files, &entry.path())?;
        } else if entry.file_type()?.is_file() {
            files.push(entry.path());
        } else {
            return Err(bad("unexpected link or special file in the application"));
        }
    }
    Ok(())
}

fn bundle(version: &str, target: &str, src: &Path, dest: &Path) -> io::Result<()> {
    if version.split('.').count() != 3
        || version.split('.').any(|n| {
            n.is_empty()
                || n.len() > 9
                || (n.len() > 1 && n.starts_with('0'))
                || !n.bytes().all(|b| b.is_ascii_digit())
        })
    {
        return Err(bad("expected a stable X.Y.Z version"));
    }
    let mut files = Vec::new();
    match target {
        "macos-aarch64" => {
            let app = src.join(APP);
            if !app.symlink_metadata()?.is_dir() {
                return Err(bad("missing application directory"));
            }
            collect(&mut files, &app)?;
            files.sort();
        }
        "linux-aarch64" | "linux-x86_64" => files.extend([src.join("war"), src.join(GUIDE)]),
        _ => return Err(bad("unsupported release target")),
    }
    let mut builder = archive(fs::File::create_new(dest)?);
    let json = format!("{{\"version\":\"{version}\",\"target\":\"{target}\"}}\n");
    append(
        &mut builder,
        Path::new("release.json"),
        0o644,
        json.as_bytes(),
    )?;
    let mut total = 0;
    for file in files {
        let meta = file.symlink_metadata()?;
        if !meta.is_file() || meta.len() > MAX as u64 - total {
            return Err(bad("expected a regular file within the release size limit"));
        }
        total += meta.len();
        let mode = if meta.permissions().mode() & 0o111 == 0 {
            0o644
        } else {
            0o755
        };
        append(
            &mut builder,
            file.strip_prefix(src).unwrap(),
            mode,
            &fs::read(&file)?,
        )?;
    }
    builder.into_inner()?.finish()?;
    Ok(())
}

fn linux<W: Write>(src: &Path, dest: W) -> io::Result<W> {
    let mut builder = archive(dest);
    for (name, path, mode) in LINUX {
        append(
            &mut builder,
            Path::new(name),
            mode,
            &fs::read(src.join(path))?,
        )?;
    }
    builder.into_inner()?.finish()
}

// Extract only three fixed regular files to a new directory. Never give tar control over paths,
// permissions or links. Check every byte, including the end of the archive, before publication.
fn extract_linux(input: &Path, dest: &Path) -> io::Result<()> {
    if input.metadata()?.len() > MAX as u64 {
        return Err(bad("Linux archive too large"));
    }
    let bytes = fs::read(input)?;
    fs::create_dir(dest)?;
    fs::create_dir_all(dest.join("skills/war-room"))?;
    let mut tar = Archive::new(GzDecoder::new(&bytes[..]).take(MAX as u64));
    let mut entries = tar.entries()?;
    for (name, path, mode) in LINUX {
        let mut entry = entries
            .next()
            .ok_or_else(|| bad("incomplete Linux archive"))??;
        if !entry.header().entry_type().is_file() || entry.path_bytes().as_ref() != name.as_bytes()
        {
            return Err(bad("unexpected Linux archive entry"));
        }
        let mut file = fs::File::create_new(dest.join(path))?;
        io::copy(&mut entry, &mut file)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    if entries.next().is_some() || linux(dest, Vec::new())? != bytes {
        return Err(bad("noncanonical or damaged Linux archive"));
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [op, version, target, src, out] if op == "bundle" => bundle(
            version.to_str().ok_or_else(|| bad("version"))?,
            target.to_str().ok_or_else(|| bad("target"))?,
            Path::new(src),
            Path::new(out),
        ),
        [op, src, out] if op == "linux" => {
            linux(Path::new(src), fs::File::create_new(out)?)?;
            Ok(())
        }
        [op, input, out] if op == "extract-linux" => {
            extract_linux(Path::new(input), Path::new(out))
        }
        _ => Err(bad(
            "usage: war-pack bundle VERSION TARGET SOURCE OUTPUT | linux SOURCE OUTPUT | extract-linux ARCHIVE OUTPUT",
        )),
    }
}

#[cfg(test)]
mod tests;
