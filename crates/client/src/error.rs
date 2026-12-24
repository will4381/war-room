use war_core::{DomainError, ErrorCode, Id};

/// Every failure this crate reports. `Clone`, so one failure can reach several waiting callers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid server endpoint: {0}")]
    Endpoint(String),
    #[error("configuration: {0}")]
    Config(String),
    #[error("cannot save the download: {0}")]
    Storage(String),
    /// DNS, TCP, a timeout or a lost connection. The operation did not reach the server.
    #[error("{0}")]
    Unreachable(String),
    #[error("the server certificate is not trusted: {0}")]
    Certificate(String),
    /// The TLS policy was not met. No HTTP or credentials were sent.
    #[error("connection refused by security policy: {0}")]
    Insecure(String),
    /// The server answered the WebSocket upgrade with this HTTP status. Redirects end up here.
    #[error("the server refused the connection (HTTP {0})")]
    Upgrade(u16),
    /// The server or this client broke the protocol. Usually a version mismatch.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The server's own answer to a request or to authentication.
    #[error("{0}")]
    Server(DomainError),
    /// The command was sent but not acknowledged. Repeat it with the same operation ID.
    #[error("operation {op_id} was sent but not confirmed; retry it with the same operation ID")]
    OutcomeUnknown { op_id: Id },
    #[error("the connection is closed")]
    Closed,
}

impl Error {
    /// The server's error code, if the server answered.
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            Self::Server(e) => Some(e.code),
            _ => None,
        }
    }

    /// True if repeating the same call, with the same operation ID, can succeed without other changes.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Unreachable(_) | Self::OutcomeUnknown { .. } => true,
            Self::Upgrade(status) => matches!(status, 408 | 429 | 500..),
            Self::Server(e) => matches!(e.code, ErrorCode::RateLimited | ErrorCode::Internal),
            _ => false,
        }
    }

    /// True if reconnecting is pointless until the user or the configuration changes something.
    /// Certificate and policy failures are not in this group: a captive portal causes them too, and
    /// every new attempt is checked just as strictly.
    pub(crate) fn is_final(&self) -> bool {
        !self.is_retryable()
            && !matches!(
                self,
                Self::Certificate(_) | Self::Insecure(_) | Self::Protocol(_)
            )
            && self.code() != Some(ErrorCode::Unknown)
    }
}

impl From<DomainError> for Error {
    fn from(e: DomainError) -> Self {
        Self::Server(e)
    }
}
