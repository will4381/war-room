//! Staging never changes workspace history. The command transaction verifies the
//! exact ordered bytes and publishes them together with the attachment comment.

use super::{Db, Sql, Value, columns};
use war_core::{
    Access, Attachment, Capability, DomainError, ErrorCode, Millis, Result, Store, is_valid_id,
    limits,
};
use war_protocol::{QueryResult, files};

const PENDING_MS: Millis = 60 * 60 * 1000;
const MAX_PENDING_PARTS: i64 = 512;
const MAX_PENDING_BYTES: i64 = 64 * 1024 * 1024;

impl<S: Sql> Db<S> {
    pub(crate) fn stage_file(
        &self,
        access: &Access,
        file_id: &str,
        index: u32,
        data: String,
        now: Millis,
    ) -> Result<()> {
        if !access.can(Capability::Discuss) {
            return Err(DomainError::forbidden(
                "discuss access is required to attach a file",
            ));
        }
        if !is_valid_id(file_id) {
            return Err(DomainError::invalid("invalid attachment ID"));
        }
        let bytes = files::decode(index, &data)?.len() as i64;
        let owner = &access.actor.identity_id;
        self.sql.transaction(|| {
            self.run("DELETE FROM file_parts WHERE owner <> '' AND staged_at <= ?1", vec![now.saturating_sub(PENDING_MS).into()])?;
            // A lost confirmation may cause the complete transfer to be sent again,
            // including during a restore. Never replace a byte of a published file.
            let existing = self.texts(
                "SELECT data FROM file_parts WHERE file_id = ?1 AND (owner = '' OR owner = ?2) AND part = ?3 ORDER BY owner LIMIT 1",
                vec![file_id.into(),owner.into(),i64::from(index).into()]
            )?.next().transpose()?;
            if let Some(existing) = existing {
                return if existing == data {
                    Ok(())
                } else {
                    Err(DomainError::conflict("attachment ID already used for different bytes"))
                };
            }
            if self.comment(file_id)?.is_some() {
                return Err(DomainError::conflict("attachment ID already used"));
            }
            let [count,total] = self.row("SELECT count(*), coalesce(sum(bytes),0) FROM file_parts WHERE owner <> ''",vec![])?;
            if count.integer()? >= MAX_PENDING_PARTS || total.integer()? + bytes > MAX_PENDING_BYTES {
                return Err(DomainError::new(ErrorCode::LimitExceeded,"too many unfinished uploads in this workspace"));
            }
            self.run("INSERT INTO file_parts (file_id,owner,part,bytes,staged_at,data) VALUES (?1,?2,?3,?4,?5,?6)",
                vec![file_id.into(),owner.into(),i64::from(index).into(),bytes.into(),now.into(),data.into()])
        })
    }

    pub(super) fn publish_file(
        &self,
        owner: &str,
        id: &str,
        file: &Attachment,
        now: Millis,
    ) -> Result<()> {
        let [count,total] = self.row(
            "SELECT coalesce(sum(part=0),0), coalesce(sum(bytes),0) FROM file_parts WHERE owner = ''",vec![])?;
        if count.integer()? >= limits::WORKSPACE_FILES as i64
            || total.integer()? + i64::from(file.bytes) > i64::from(limits::WORKSPACE_FILE_BYTES)
        {
            return Err(DomainError::new(
                ErrorCode::LimitExceeded,
                "workspace attachment limit reached",
            ));
        }
        let mut verifier = files::Verifier::new(file)?;
        let rows = self.sql.query(
            "SELECT part,data FROM file_parts WHERE file_id = ?1 AND owner = ?2 AND staged_at > ?3 ORDER BY part",
            vec![id.into(),owner.into(),now.saturating_sub(PENDING_MS).into()]
        )?;
        for row in rows {
            let [index, data] = columns(row?)?;
            verifier.push(index.integer()? as u32, &data.text()?)?;
        }
        verifier.finish()?;
        self.run("UPDATE file_parts SET owner = '', staged_at = 0 WHERE file_id = ?1 AND owner = ?2 AND staged_at > ?3", vec![id.into(),owner.into(),now.saturating_sub(PENDING_MS).into()])
    }

    pub(crate) fn file_part(&self, id: &str, index: u32) -> Result<QueryResult> {
        if !is_valid_id(id) || index >= files::MAX_PARTS {
            return Err(DomainError::invalid("invalid file part"));
        }
        let attachment = self
            .comment(id)?
            .and_then(|c| c.attachment)
            .ok_or_else(|| DomainError::not_found("attachment"))?;
        if index >= files::part_count(attachment.bytes) {
            return Err(DomainError::not_found("file part"));
        }
        let data = self
            .texts(
                "SELECT data FROM file_parts WHERE file_id = ?1 AND owner = '' AND part = ?2",
                vec![Value::from(id), i64::from(index).into()],
            )?
            .next()
            .transpose()?
            .ok_or_else(|| DomainError::not_found("file part"))?;
        Ok(QueryResult::FilePart { attachment, data })
    }
}
