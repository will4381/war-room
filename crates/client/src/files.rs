//! Workspace files. Nothing here executes a file, follows a link in a task, or
//! picks an output path from data supplied by the sender.

use crate::{Ack, Client, Error, new_id};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};
use war_core::{
    ActivityKind, Attachment, Change, Command, DomainError, ErrorCode, Id, WorkspaceExport,
    is_valid_id, is_valid_op_id, limits,
};
use war_protocol::{
    ClientMessage, Query, QueryResult,
    files::{self, PART_BYTES, Verifier, part_count},
};

/// Kept immutable from file selection through confirmation or retry.
pub struct File {
    metadata: Attachment,
    data: Vec<u8>,
}

impl File {
    pub fn new(name: String, data: Vec<u8>) -> Result<Self, Error> {
        if data.len() > limits::ATTACHMENT_BYTES as usize {
            return Err(
                DomainError::new(ErrorCode::LimitExceeded, "files can be up to 16 MiB").into(),
            );
        }
        let metadata = Attachment {
            name,
            bytes: data.len() as u32,
            sha256: files::hash(&data),
        };
        metadata.validate()?;
        Ok(Self { metadata, data })
    }
    pub fn metadata(&self) -> &Attachment {
        &self.metadata
    }
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn read(path: &Path) -> Result<Self, Error> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| DomainError::invalid("choose a file with a UTF-8 name"))?;
        let read =
            |e: io::Error| DomainError::invalid(format!("cannot read the selected file: {e}"));
        let meta = path.symlink_metadata().map_err(read)?;
        if !meta.is_file() {
            return Err(DomainError::invalid(
                "choose a regular file, not a directory or symbolic link",
            )
            .into());
        }
        // Recheck the open handle. A dropped path can change between the picker
        // and this read, including being replaced by a symlink or a named pipe.
        #[cfg(unix)]
        let file = {
            use rustix::fs::{Mode, OFlags, open};
            fs::File::from(
                open(
                    path,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| read(e.into()))?,
            )
        };
        #[cfg(not(unix))]
        let file = fs::File::open(path).map_err(read)?;
        if !file.metadata().map_err(read)?.is_file() {
            return Err(DomainError::invalid("choose a regular file").into());
        }
        let mut data = Vec::new();
        file.take(u64::from(limits::ATTACHMENT_BYTES) + 1)
            .read_to_end(&mut data)
            .map_err(read)?;
        Self::new(name.to_owned(), data)
    }

    /// Write privately. A full disk or an existing path never leaves a partial file there.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        let write = |e: io::Error| Error::Storage(e.to_string());
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(write)?;
        tmp.write_all(&self.data).map_err(write)?;
        tmp.as_file().sync_all().map_err(write)?;
        tmp.persist_noclobber(path)
            .map_err(|e| match e.error.kind() {
                io::ErrorKind::AlreadyExists => Error::from(DomainError::conflict(
                    "choose a new file name, this one is taken",
                )),
                _ => write(e.error),
            })?;
        Ok(())
    }
}

/// File operations are safe to retry by part, including during a long backup.
async fn part_request<F: Future<Output = Result<QueryResult, Error>>>(
    mut attempt: impl FnMut() -> F,
) -> Result<QueryResult, Error> {
    for delay in [250, 500, 1000, 2000] {
        match attempt().await {
            Err(e)
                if e.code() == Some(ErrorCode::RateLimited)
                    && tokio::runtime::Handle::try_current().is_ok() =>
            {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            result => return result,
        }
    }
    attempt().await
}

impl Client {
    async fn stage(&self, id: &str, index: u32, data: &str) -> Result<(), Error> {
        let result = part_request(|| async {
            let request_id = new_id();
            self.reply(
                request_id.clone(),
                ClientMessage::StageFile {
                    request_id,
                    file_id: id.into(),
                    index,
                    data: data.to_owned(),
                },
            )
            .await
        })
        .await?;
        if !matches!(result, QueryResult::Staged) {
            return Err(Error::Protocol("unexpected answer to file upload".into()));
        }
        Ok(())
    }

    pub async fn attach_with_id(
        &self,
        op_id: &str,
        task_id: &str,
        file: &File,
    ) -> Result<Ack, Error> {
        if !is_valid_op_id(op_id) || !is_valid_id(task_id) {
            return Err(DomainError::invalid("invalid attachment or task ID").into());
        }
        for index in 0..part_count(file.metadata.bytes) {
            let start = index as usize * PART_BYTES;
            let bytes = &file.data[start..file.data.len().min(start + PART_BYTES)];
            self.stage(op_id, index, &files::encode(bytes)).await?;
        }
        let ack = self
            .command_with_id(
                op_id,
                Command::AttachFile {
                    task_id: task_id.to_owned(),
                    attachment: file.metadata.clone(),
                },
            )
            .await?;
        let activity = &ack.event.activity;
        if activity.kind != ActivityKind::CommentAdded
            || activity.task_id.as_deref() != Some(task_id)
            || activity.subject_id != op_id
            || (ack.duplicate && self.part(op_id, 0).await?.0 != file.metadata)
        {
            return Err(
                DomainError::conflict("that operation ID belongs to another change").into(),
            );
        }
        Ok(ack)
    }

    async fn part(&self, id: &str, index: u32) -> Result<(Attachment, String), Error> {
        if !is_valid_id(id) {
            return Err(DomainError::invalid("invalid file ID").into());
        }
        match part_request(|| {
            self.query(Query::FilePart {
                file_id: id.into(),
                index,
            })
        })
        .await?
        {
            QueryResult::FilePart { attachment, data } => Ok((attachment, data)),
            _ => Err(Error::Protocol("unexpected answer to file download".into())),
        }
    }

    pub async fn file(&self, id: &str) -> Result<File, Error> {
        let (metadata, first) = self.part(id, 0).await?;
        let mut verifier = Verifier::new(&metadata)?;
        let mut data = Vec::with_capacity(metadata.bytes as usize);
        data.extend(verifier.push(0, &first)?);
        for index in 1..part_count(metadata.bytes) {
            let (file, chunk) = self.part(id, index).await?;
            if metadata != file {
                return Err(changed());
            }
            data.extend(verifier.push(index, &chunk)?);
        }
        verifier.finish()?;
        Ok(File { metadata, data })
    }

    pub(crate) async fn export_files(&self, export: &mut WorkspaceExport) -> Result<(), Error> {
        // Committed attachments are immutable, so live edits after the last export
        // page cannot make a file inconsistent with this backup's sequence.
        for (id, metadata) in attached(&export.changes) {
            let mut verifier = Verifier::new(metadata)?;
            let mut parts = Vec::new();
            for index in 0..part_count(metadata.bytes) {
                let (file, data) = self.part(id, index).await?;
                if file != *metadata {
                    return Err(changed());
                }
                verifier.push(index, &data)?;
                parts.push(data);
            }
            verifier.finish()?;
            export.format = WorkspaceExport::FILES_FORMAT;
            export.files.insert(id.to_owned(), parts);
        }
        Ok(())
    }
}

fn changed() -> Error {
    Error::Protocol("attachment changed during download".into())
}

fn attached(changes: &[Change]) -> impl Iterator<Item = (&str, &Attachment)> {
    changes.iter().filter_map(|change| match change {
        Change::Comment(c) => Some((c.id.as_str(), c.attachment.as_ref()?)),
        _ => None,
    })
}

/// Validate all the bytes before creating a new workspace. Stage each file
/// immediately before its metadata is committed, and reuse operation IDs on retries.
pub struct Restore {
    commands: Vec<Command>,
    files: BTreeMap<Id, Vec<String>>,
}

impl Restore {
    pub fn prepare(mut export: WorkspaceExport) -> Result<Self, Error> {
        if !matches!(
            export.format,
            WorkspaceExport::FORMAT | WorkspaceExport::FILES_FORMAT
        ) {
            return Err(DomainError::new(
                ErrorCode::UnsupportedVersion,
                "unsupported workspace export",
            )
            .into());
        }
        if (export.format == WorkspaceExport::FORMAT) != export.files.is_empty() {
            return Err(DomainError::invalid("file data and export format disagree").into());
        }
        // Check the whole graph before creating a workspace. The Worker repeats
        // these checks for untrusted imports at the transaction boundary.
        let mut board = war_core::strategy::Board::default();
        for change in &export.changes {
            match change {
                Change::Strategy(record) => {
                    board.put(war_core::strategy::restored((**record).clone())?)
                }
                Change::Intel(record) => {
                    war_core::intel::restored((**record).clone())?;
                }
                _ => {}
            }
        }
        war_core::strategy::validate_restored(&board)?;
        let mut files = BTreeMap::new();
        let mut total = 0u64;
        for (id, metadata) in attached(&export.changes) {
            let parts = export
                .files
                .remove(id)
                .ok_or_else(|| DomainError::invalid("an attachment is missing from the export"))?;
            let mut verifier = Verifier::new(metadata)?;
            for (index, data) in parts.iter().enumerate() {
                verifier.push(index as u32, data)?;
            }
            verifier.finish()?;
            files.insert(id.to_owned(), parts);
            total += u64::from(metadata.bytes);
            if !is_valid_id(id)
                || files.len() > limits::WORKSPACE_FILES
                || total > u64::from(limits::WORKSPACE_FILE_BYTES)
            {
                return Err(
                    DomainError::invalid("invalid attachment ID or too many attachments").into(),
                );
            }
        }
        if !export.files.is_empty() {
            return Err(DomainError::invalid("export contains unreferenced file data").into());
        }
        // The remaining records use the original restore wire format.
        export.format = WorkspaceExport::FORMAT;
        Ok(Self {
            commands: war_protocol::restore_commands(export)?,
            files,
        })
    }

    pub async fn apply(mut self, client: &Client, base: &str) -> Result<usize, Error> {
        let count = self.commands.len();
        for (n, command) in self.commands.into_iter().enumerate() {
            if let Command::Restore { changes, .. } = &command {
                for (id, _) in attached(changes) {
                    let parts = self
                        .files
                        .remove(id)
                        .ok_or_else(|| DomainError::invalid("missing file"))?;
                    for (i, data) in parts.into_iter().enumerate() {
                        client.stage(id, i as u32, &data).await?;
                    }
                }
            }
            client
                .command_with_id(format!("{base}-{n}"), command)
                .await?;
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use war_core::{Actor, ActorKind, Comment};

    #[test]
    fn local_files_are_regular_and_never_clobbered() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("A proposal — 02.md");
        fs::write(&source, b"Revision\x00\xff").unwrap();
        let file = File::read(&source).unwrap();
        assert_eq!(file.metadata.name, "A proposal — 02.md");
        let target = dir.path().join("our-copy");
        file.save(&target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), file.data());
        fs::write(&target, b"keep").unwrap();
        assert_eq!(
            file.save(&target).unwrap_err().code(),
            Some(ErrorCode::Conflict)
        );
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(File::read(dir.path()).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o077,
                0
            );
            let link = dir.path().join("file-link");
            symlink(&source, &link).unwrap();
            assert!(File::read(&link).is_err());
            assert!(file.save(&link).is_err());
        }
        for name in [
            "",
            ".",
            "..",
            "/etc/passwd",
            "..\\private",
            "a:b",
            "tab\t.txt",
            "x\u{202e}gnp",
            "a\nb",
            " a",
            "b ",
        ] {
            assert!(File::new(name.into(), vec![]).is_err(), "{name:?}");
        }
    }

    fn backup(data: &[u8]) -> WorkspaceExport {
        let file = File::new("some.txt".into(), data.to_vec()).unwrap();
        let comment = Comment {
            id: "proof".into(),
            task_id: "task".into(),
            body: "Attached some.txt".into(),
            author: Actor {
                member_id: "member".into(),
                identity_id: "key".into(),
                kind: ActorKind::Human,
            },
            attachment: Some(file.metadata.clone()),
            created_at: 1,
        };
        WorkspaceExport {
            format: WorkspaceExport::FILES_FORMAT,
            exported_at: 1,
            seq: 1,
            changes: vec![Change::Comment(comment)],
            bodies: vec![],
            activity: vec![],
            files: [("proof".to_owned(), vec![files::encode(data)])].into(),
        }
    }

    #[test]
    fn backup_integrity_is_checked_before_restore() {
        for data in [b"".as_slice(), b"123"] {
            let export = backup(data);
            let restore = Restore::prepare(export.clone()).unwrap();
            assert_eq!(restore.commands.len(), 2);
            let mut missing = export.clone();
            missing.files.clear();
            missing.format = WorkspaceExport::FORMAT;
            assert!(Restore::prepare(missing).is_err());
            let mut extra = export.clone();
            extra.files.insert("unknown".into(), vec!["".into()]);
            assert!(Restore::prepare(extra).is_err());
            let mut corrupt = export;
            corrupt.files.get_mut("proof").unwrap()[0] = files::encode(b"456");
            assert!(Restore::prepare(corrupt).is_err());
        }
    }
}
