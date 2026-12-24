//! Text, files and passphrases from the caller.

use crate::output::{Code, Error, Result};
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use zeroize::Zeroizing;

/// `-` is stdin. Longer input is an error, never a silent cut.
pub fn read(path: &Path, max: usize) -> Result<Zeroizing<String>> {
    let name = if path == Path::new("-") {
        "stdin".into()
    } else {
        path.display().to_string()
    };
    let fail = |e: io::Error| Error::usage(format!("cannot read {name}: {e}"));
    let source: Box<dyn Read> = if path == Path::new("-") {
        Box::new(io::stdin().lock())
    } else {
        Box::new(fs::File::open(path).map_err(fail)?)
    };
    let mut bytes = Zeroizing::new(Vec::new());
    source
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(fail)?;
    if bytes.len() > max {
        return Err(Error::usage(format!(
            "{name} is larger than the limit of {max} bytes"
        )));
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => Ok(Zeroizing::new(text.to_owned())),
        Err(_) => Err(Error::usage(format!("{name} is not UTF-8 text"))),
    }
}

/// A passphrase never comes from an argument or the environment, because other processes can read both.
/// `/dev/fd/N` works as a path, so an inherited descriptor needs no option of its own.
pub fn passphrase(file: Option<&Path>, json: bool, confirm: bool) -> Result<Zeroizing<String>> {
    let clean = |s: &str| Zeroizing::new(s.trim_end_matches(['\r', '\n']).to_owned());
    if let Some(path) = file {
        return Ok(clean(&read(path, 4096)?));
    }
    if json || !io::stdin().is_terminal() {
        return Err(Error::usage(
            "a passphrase is needed; use --passphrase-file PATH (- for stdin)",
        ));
    }
    let ask = |prompt: &str| {
        rpassword::prompt_password(prompt)
            .map(Zeroizing::new)
            .map_err(|e| Error::usage(format!("cannot read the passphrase: {e}")))
    };
    let first = ask("Passphrase: ")?;
    if confirm && *ask("Repeat passphrase: ")? != *first {
        return Err(Error::usage("the passphrases do not match"));
    }
    Ok(first)
}

/// Writes a file that only this user can read. An existing file is an error.
pub fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(path).and_then(|mut f| {
        f.write_all(contents)?;
        f.sync_all()
    });
    written.map_err(|e| {
        let code = if e.kind() == io::ErrorKind::AlreadyExists {
            Code::Conflict
        } else {
            Code::Usage
        };
        Error::new(code, format!("cannot write {}: {e}", path.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_bounded_private_and_never_overwritten() {
        let path = std::env::temp_dir().join(format!("war-cli-{}", std::process::id()));
        write_private(&path, b"correct horse battery\r\n").unwrap();
        assert_eq!(write_private(&path, b"x").unwrap_err().code, Code::Conflict);
        assert_eq!(
            *passphrase(Some(&path), true, true).unwrap(),
            "correct horse battery"
        );
        assert_eq!(read(&path, 5).unwrap_err().code, Code::Usage);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(read(&path, 5).unwrap_err().code, Code::Usage);
        fs::remove_file(&path).unwrap();
    }
}
