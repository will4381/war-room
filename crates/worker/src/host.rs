//! What the runtime provides. `runtime` implements it for Cloudflare, and `tests` with `rusqlite` and
//! sockets that record what they are sent.

use war_core::{DomainError, Millis, Result};

/// There are no booleans or fractions on purpose: the runtime stores them as text and `REAL`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Integer(i64),
    Text(String),
}

impl Value {
    pub fn text(self) -> Result<String> {
        match self {
            Self::Text(text) => Ok(text),
            _ => Err(DomainError::internal("expected text in the database")),
        }
    }
    pub fn integer(self) -> Result<i64> {
        match self {
            Self::Integer(number) => Ok(number),
            _ => Err(DomainError::internal("expected a number in the database")),
        }
    }
    pub fn optional_text(self) -> Result<Option<String>> {
        match self {
            Self::Null => Ok(None),
            other => other.text().map(Some),
        }
    }
}

impl From<i64> for Value {
    fn from(number: i64) -> Self {
        Self::Integer(number)
    }
}
impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}
impl From<String> for Value {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}
impl From<&String> for Value {
    fn from(text: &String) -> Self {
        Self::Text(text.clone())
    }
}

pub type Row = Vec<Value>;

pub trait Sql {
    type Rows: Iterator<Item = Result<Row>>;

    /// Runs one statement with `?1`, `?2`… bound to `params`. Every parameter must be used.
    fn query(&self, sql: &str, params: Vec<Value>) -> Result<Self::Rows>;

    /// Runs a migration: several statements without parameters.
    fn script(&self, sql: &str) -> Result<()>;

    /// Runs `work` in one transaction, which commits only if it returns `Ok`.
    fn transaction<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T>;
}

/// One WebSocket. Its attachment outlives the memory of the object, and is all that is kept about it.
pub trait Socket {
    fn attachment(&self) -> Option<String>;
    fn attach(&self, text: &str) -> Result<()>;
    fn send(&self, text: &str) -> Result<()>;
    /// `reason` is at most 123 bytes.
    fn close(&self, code: u16, reason: &str);
}

pub trait Host {
    type Socket: Socket;

    /// All sockets of this object, possibly including some that are closing.
    fn sockets(&self) -> Vec<Self::Socket>;
    fn now(&self) -> Millis;
    /// Fresh bytes from a cryptographically secure generator.
    fn random(&self) -> Result<[u8; 32]>;
    /// For operators. Must never contain names, texts or keys.
    fn log(&self, message: &str);
}
