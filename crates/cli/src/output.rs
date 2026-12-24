//! Everything that reaches the terminal goes through this file.
//!
//! Workspace content is written by other people and their agents. It must not be able to move the cursor, hide
//! text, set the clipboard or forge output, so the human and the JSON paths both neutralize control characters.

use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::{self, Write as _};
use war_core::{DomainError, ErrorCode};
use war_identity::{IdentityError, StoreError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    Internal,
    Usage,
    NotFound,
    Denied,
    Conflict,
    Unavailable,
    Insecure,
    NotConfigured,
    UnknownOutcome,
}

impl Code {
    /// Stable: documented in `docs/cli.md`.
    pub fn exit(self) -> u8 {
        match self {
            Code::Internal => 1,
            Code::Usage => 2,
            Code::NotFound => 3,
            Code::Denied => 4,
            Code::Conflict => 5,
            Code::Unavailable => 6,
            Code::Insecure => 7,
            Code::NotConfigured => 8,
            Code::UnknownOutcome => 9,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Code::Internal => "internal",
            Code::Usage => "usage",
            Code::NotFound => "not_found",
            Code::Denied => "denied",
            Code::Conflict => "conflict",
            Code::Unavailable => "unavailable",
            Code::Insecure => "insecure",
            Code::NotConfigured => "not_configured",
            Code::UnknownOutcome => "unknown_outcome",
        }
    }
}

#[derive(Debug)]
pub struct Error {
    pub code: Code,
    /// The exact server error code, such as `already_claimed`.
    pub reason: Option<ErrorCode>,
    pub message: String,
    /// The same command can succeed later without other changes.
    pub retryable: bool,
    pub op_id: Option<String>,
    // Only doctor attaches a full diagnostic report. Keep ordinary command results small.
    pub details: Option<Box<Value>>,
}

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        let retryable = matches!(code, Code::Unavailable | Code::UnknownOutcome);
        Self {
            code,
            reason: None,
            message: message.into(),
            retryable,
            op_id: None,
            details: None,
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(Code::Usage, message)
    }

    pub fn report(&self, json: bool) {
        let mut stderr = io::stderr().lock();
        // Nothing useful can be done if stderr is closed; the exit code still tells the caller.
        let _ = if json {
            let mut error = json!({
                "code": self.code.name(),
                "message": self.message,
                "exit_code": self.code.exit(),
                "retryable": self.retryable,
            });
            if let Some(reason) = &self.reason {
                error["reason"] = json!(reason);
            }
            if let Some(details) = self.details.as_deref() {
                error["details"] = details.clone();
            }
            if let Some(op_id) = &self.op_id {
                error["op_id"] = json!(op_id);
            }
            writeln!(
                stderr,
                "{}",
                json_line(&json!({ "ok": false, "error": error }))
            )
        } else {
            let hint = match &self.op_id {
                Some(op_id) if self.retryable => {
                    format!("\nRetry safely with --op-id {}", line(op_id))
                }
                _ => String::new(),
            };
            writeln!(stderr, "error: {}{hint}", text(&self.message))
        };
    }
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<DomainError> for Error {
    fn from(e: DomainError) -> Self {
        let code = match e.code {
            ErrorCode::Invalid | ErrorCode::LimitExceeded => Code::Usage,
            ErrorCode::Unauthenticated | ErrorCode::Forbidden | ErrorCode::Revoked => Code::Denied,
            ErrorCode::NotFound => Code::NotFound,
            ErrorCode::Conflict
            | ErrorCode::AlreadyClaimed
            | ErrorCode::ClaimLost
            | ErrorCode::Blocked
            | ErrorCode::ReviewsPending
            | ErrorCode::InviteExpired
            | ErrorCode::InviteUnavailable
            | ErrorCode::AlreadyMember
            | ErrorCode::WorkspaceExists
            | ErrorCode::OpConflict => Code::Conflict,
            ErrorCode::RateLimited => Code::Unavailable,
            ErrorCode::UnsupportedVersion | ErrorCode::Internal | ErrorCode::Unknown => {
                Code::Internal
            }
        };
        let hint = if e.code == ErrorCode::UnsupportedVersion {
            "; run `war update`"
        } else {
            ""
        };
        Self {
            reason: Some(e.code),
            ..Self::new(code, e.message + hint)
        }
    }
}

impl From<war_client::Error> for Error {
    fn from(e: war_client::Error) -> Self {
        use war_client::Error as E;
        let (retryable, message) = (e.is_retryable(), e.to_string());
        let code = match e {
            E::Server(e) => {
                return Self {
                    retryable,
                    ..e.into()
                };
            }
            E::OutcomeUnknown { op_id } => {
                return Self {
                    op_id: Some(op_id),
                    ..Self::new(
                        Code::UnknownOutcome,
                        "the change was sent but not confirmed",
                    )
                };
            }
            E::Endpoint(_) => Code::Usage,
            E::Config(_) => Code::NotConfigured,
            E::Certificate(_) | E::Insecure(_) => Code::Insecure,
            E::Unreachable(_) | E::Upgrade(_) | E::Closed => Code::Unavailable,
            _ => Code::Internal,
        };
        Self {
            retryable,
            ..Self::new(code, message)
        }
    }
}

impl From<StoreError> for Error {
    fn from(e: StoreError) -> Self {
        let code = match e {
            StoreError::InvalidProfileName | StoreError::Recovery(_) => Code::Usage,
            StoreError::ProfileNotFound(_) | StoreError::Unavailable(_) => Code::NotConfigured,
            StoreError::ProfileExists(_)
            | StoreError::RotationPending(_)
            | StoreError::NoRotation(_)
            | StoreError::KeyMismatch(_) => Code::Conflict,
            _ => Code::Internal,
        };
        Self::new(code, e.to_string())
    }
}

impl From<IdentityError> for Error {
    fn from(e: IdentityError) -> Self {
        DomainError::from(e).into()
    }
}

/// What a command produced: `data` for `--json`, `human` otherwise. `human` must already be safe to print.
pub struct Out {
    pub data: Value,
    pub human: String,
    pub op_id: Option<String>,
}

impl Out {
    pub fn new(data: Value, human: impl Into<String>) -> Self {
        Self {
            data,
            human: human.into(),
            op_id: None,
        }
    }

    pub fn print(self, json: bool) -> Result<()> {
        if !json {
            return print(&self.human);
        }
        let mut document = json!({ "ok": true, "data": self.data });
        if let Some(op_id) = self.op_id {
            document["op_id"] = json!(op_id);
        }
        print(&(json_line(&document) + "\n"))
    }
}

/// Characters that a terminal acts on, or that make text read differently from its bytes.
fn hostile(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// Multi-line untrusted text. Newlines and tabs survive; every other hostile character becomes visible.
pub fn text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.replace("\r\n", "\n").chars() {
        match c {
            '\n' | '\t' => out.push(c),
            c if hostile(c) => out.extend(c.escape_unicode()),
            c => out.push(c),
        }
    }
    out
}

/// Untrusted text that must stay on one line, so that it cannot forge another row or field.
pub fn line(value: &str) -> String {
    text(value).replace(['\n', '\t'], " ")
}

/// Untrusted multi-line text as a quoted block, so that it cannot be mistaken for the CLI's own output.
pub fn quote(value: &str) -> String {
    text(value).lines().fold(String::new(), |mut out, l| {
        let _ = writeln!(out, "  │ {l}");
        out
    })
}

/// One line of JSON. serde_json leaves DEL, C1 and bidi controls raw; `\u` escapes keep the value identical.
pub fn json_line(value: &Value) -> String {
    let raw = value.to_string();
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if hostile(c) {
            for unit in c.encode_utf16(&mut [0; 2]) {
                let _ = write!(out, "\\u{unit:04x}");
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Writes to stdout. A closed pipe (`war watch | head -1`) is a normal end, not a crash.
pub fn print(value: &str) -> Result<()> {
    let mut stdout = io::stdout().lock();
    match stdout
        .write_all(value.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => std::process::exit(0),
        Err(e) => Err(Error::new(
            Code::Internal,
            format!("cannot write to stdout: {e}"),
        )),
    }
}

/// Left-aligned columns. Cells are untrusted.
pub fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| r.iter().map(|c| line(c)).collect())
        .collect();
    let width = |i: usize| {
        rows.iter()
            .map(|r| r[i].chars().count())
            .chain([header[i].len()])
            .max()
            .unwrap_or(0)
    };
    let widths: Vec<usize> = (0..header.len()).map(width).collect();
    let mut out = String::new();
    let head = header.iter().map(|h| h.to_string()).collect();
    for row in std::iter::once(&head).chain(&rows) {
        let cells: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect();
        let _ = writeln!(out, "{}", cells.join("  ").trim_end());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_text_cannot_control_the_terminal() {
        let evil = "a\x1b]52;c;AAAA\x07b\u{9b}2Jc\r\nd\re\u{202e}f\x7f";
        for out in [text(evil), line(evil), quote(evil)] {
            assert!(!out.chars().any(|c| hostile(c) && c != '\n'), "{out:?}");
        }
        assert!(!line("one\nerror: forged").contains('\n'));
        assert_eq!(text("héllo 👩‍💻\n\tok"), "héllo 👩‍💻\n\tok");
    }

    #[test]
    fn json_is_inert_and_lossless() {
        let value = json!({ "t": "\x1b[2J\u{9b}\u{202e}\u{e0041}\x7f é\n" });
        let out = json_line(&value);
        assert!(!out.chars().any(hostile), "{out:?}");
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), value);
    }

    #[test]
    fn table_rows_cannot_be_forged() {
        let out = table(&["ID", "TITLE"], &[vec!["1".into(), "x\n2  fake".into()]]);
        assert_eq!(out.lines().count(), 2);
    }
}
