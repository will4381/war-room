//! TCP, TLS and WebSocket establishment.
//!
//! The order is fixed: certificate verification and the negotiated-parameter check in
//! [`Connector::tls`] both finish before the first HTTP byte is written.

use std::{
    fmt,
    net::SocketAddr,
    str::FromStr,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use rustls::{
    AlertDescription, ClientConfig, HandshakeKind, NamedGroup, ProtocolVersion, RootCertStore,
    SupportedProtocolVersion,
    client::Resumption,
    crypto::{CryptoProvider, aws_lc_rs},
    pki_types::ServerName,
};
use serde::{Deserialize, Serialize, Serializer};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::{timeout, timeout_at},
};
use tokio_rustls::{TlsConnector, client::TlsStream};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{self, protocol::WebSocketConfig},
};
use url::{Host, Url};

use crate::Error;

/// Covers DNS, TCP, TLS and the WebSocket upgrade together.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// One unresponsive address must not consume the whole budget.
const ADDRESS_TIMEOUT: Duration = Duration::from_secs(3);
const ALPN: &[u8] = b"http/1.1";

/// A validated War Room server origin, such as `wss://war.example.com`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Endpoint(Url);

impl Endpoint {
    /// Accepts `wss://host[:port]`, or the same origin written as `https://`. Rejects every other
    /// scheme, and any path, credential, query or fragment.
    /// Errors never repeat the input, because a mistyped URL can contain a secret.
    pub fn parse(input: &str) -> Result<Self, Error> {
        let bad = |why: &str| Error::Endpoint(why.to_owned());
        let mut url = Url::parse(input.trim()).map_err(|e| bad(&e.to_string()))?;
        if let "https" | "http" = url.scheme() {
            let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
            url.set_scheme(scheme)
                .map_err(|()| bad("must start with wss://"))?;
        }
        match url.scheme() {
            "wss" => {}
            "ws" if cfg!(feature = "insecure-loopback") && is_loopback_host(&url) => {}
            "ws" => return Err(bad("plaintext endpoints are not allowed; use wss://")),
            _ => return Err(bad("must start with wss://")),
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(bad("must not contain credentials"));
        }
        if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return Err(bad(
                "must be an origin only, without a path, query or fragment",
            ));
        }
        Ok(Self(url))
    }

    /// The canonical origin, without a trailing slash.
    pub fn as_str(&self) -> &str {
        self.0.as_str().trim_end_matches('/')
    }

    /// Host name as written in the URL. IPv6 literals keep their brackets.
    pub fn host(&self) -> &str {
        self.0.host_str().unwrap_or_default()
    }

    /// `host` or `host:port` when the port is not the scheme default. Equals the HTTP `Host` header.
    pub fn authority(&self) -> &str {
        self.0.authority()
    }

    fn is_plaintext(&self) -> bool {
        self.0.scheme() == "ws"
    }

    async fn resolve(&self) -> Result<Vec<SocketAddr>, Error> {
        let port = self.0.port_or_known_default().unwrap_or(443);
        let addrs: Vec<_> = match self.0.host() {
            Some(Host::Ipv4(ip)) => vec![(ip, port).into()],
            Some(Host::Ipv6(ip)) => vec![(ip, port).into()],
            Some(Host::Domain(name)) => tokio::net::lookup_host((name, port))
                .await
                .map_err(|e| Error::Unreachable(format!("cannot resolve {name}: {e}")))?
                .collect(),
            None => vec![],
        };
        // The host check in `parse` trusts a name; this one checks where it really points.
        if self.is_plaintext() && !addrs.iter().all(|a| a.ip().is_loopback()) {
            return Err(Error::Endpoint("the plaintext host is not loopback".into()));
        }
        Ok(addrs)
    }
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Endpoint({})", self.as_str())
    }
}

impl FromStr for Endpoint {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Self::parse(s)
    }
}

impl TryFrom<String> for Endpoint {
    type Error = Error;
    fn try_from(s: String) -> Result<Self, Error> {
        Self::parse(&s)
    }
}

impl From<Endpoint> for String {
    fn from(e: Endpoint) -> Self {
        e.as_str().to_owned()
    }
}

/// Parameters read back from a finished handshake. Only exists if the policy check passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TlsReport {
    pub protocol: String,
    pub key_exchange: String,
    pub cipher_suite: String,
    /// Chain and host name were verified against the Mozilla root set.
    pub certificate_verified: bool,
    pub resumed: bool,
    pub early_data: bool,
    pub alpn: Option<String>,
}

/// Result of [`doctor`].
#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub endpoint: Endpoint,
    pub remote_address: Option<SocketAddr>,
    /// Resolution plus TCP connection.
    pub connect_ms: Option<u64>,
    pub handshake_ms: Option<u64>,
    /// `None` when the connection failed, or on a plaintext loopback development endpoint.
    pub tls: Option<TlsReport>,
    /// True only when hybrid post-quantum TLS was verified.
    pub secure: bool,
    /// Written as its message.
    #[serde(serialize_with = "as_text")]
    pub error: Option<Error>,
}

/// Opens one connection, checks the TLS policy and closes it. Sends no HTTP and no credentials.
pub async fn doctor(endpoint: &Endpoint) -> DoctorReport {
    Connector::shared().doctor(endpoint).await
}

fn as_text<S: Serializer>(error: &Option<Error>, serializer: S) -> Result<S::Ok, S::Error> {
    error.as_ref().map(Error::to_string).serialize(serializer)
}

pub(crate) trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

pub(crate) type Socket = WebSocketStream<Box<dyn Io>>;

#[derive(Clone)]
pub(crate) struct Connector(TlsConnector);

impl fmt::Debug for Connector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Connector")
    }
}

impl Connector {
    /// The production connector: Mozilla roots, hybrid post-quantum TLS 1.3 only.
    pub(crate) fn shared() -> &'static Self {
        static SHARED: LazyLock<Connector> = LazyLock::new(|| {
            Connector::with_roots(RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            })
        });
        &SHARED
    }

    pub(crate) fn with_roots(roots: RootCertStore) -> Self {
        let provider = CryptoProvider {
            kx_groups: vec![aws_lc_rs::kx_group::X25519MLKEM768],
            ..aws_lc_rs::default_provider()
        };
        Self::with_provider(roots, provider, &[&rustls::version::TLS13])
    }

    /// Separate so that tests can show what happens if the configuration above were wrong.
    pub(crate) fn with_provider(
        roots: RootCertStore,
        provider: CryptoProvider,
        versions: &[&'static SupportedProtocolVersion],
    ) -> Self {
        let mut config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(versions)
            .expect("the AWS-LC provider supports these versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.resumption = Resumption::disabled();
        config.enable_early_data = false;
        config.alpn_protocols = vec![ALPN.to_vec()];
        Self(TlsConnector::from(Arc::new(config)))
    }

    /// Connects, verifies the TLS policy, then upgrades to a WebSocket on `path`.
    pub(crate) async fn websocket(
        &self,
        endpoint: &Endpoint,
        path: &str,
        max_message: usize,
    ) -> Result<(Socket, Option<TlsReport>), Error> {
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        timeout_at(deadline, async {
            let (tcp, _) = tcp(endpoint).await?;
            let (io, tls): (Box<dyn Io>, _) = if endpoint.is_plaintext() {
                (Box::new(tcp), None)
            } else {
                let (stream, report) = self.tls(endpoint, tcp).await?;
                (Box::new(stream), Some(report))
            };
            let config = WebSocketConfig::default()
                .max_message_size(Some(max_message))
                .max_frame_size(Some(max_message));
            // `client_async` never follows redirects: anything except 101 is an error.
            let url = format!("{endpoint}{path}");
            tokio_tungstenite::client_async_with_config(url, io, Some(config))
                .await
                .map(|(socket, _)| (socket, tls))
                .map_err(upgrade_error)
        })
        .await
        .map_err(|_| Error::Unreachable(format!("{endpoint} did not respond in time")))?
    }

    /// Runs the handshake and rejects any result that is not what the policy requires.
    async fn tls(
        &self,
        endpoint: &Endpoint,
        tcp: TcpStream,
    ) -> Result<(TlsStream<TcpStream>, TlsReport), Error> {
        let host = endpoint.host().trim_matches(['[', ']']).to_owned();
        let name = ServerName::try_from(host).map_err(|e| Error::Endpoint(e.to_string()))?;
        let stream = self.0.connect(name, tcp).await.map_err(tls_error)?;
        let report = check_policy(stream.get_ref().1)?;
        Ok((stream, report))
    }

    pub(crate) async fn doctor(&self, endpoint: &Endpoint) -> DoctorReport {
        let mut report = DoctorReport {
            endpoint: endpoint.clone(),
            remote_address: None,
            connect_ms: None,
            handshake_ms: None,
            tls: None,
            secure: false,
            error: None,
        };
        let probe = async {
            let start = Instant::now();
            let (stream, addr) = tcp(endpoint).await?;
            report.remote_address = Some(addr);
            report.connect_ms = Some(start.elapsed().as_millis() as u64);
            if endpoint.is_plaintext() {
                return Ok(());
            }
            let start = Instant::now();
            let (_, tls) = self.tls(endpoint, stream).await?;
            report.handshake_ms = Some(start.elapsed().as_millis() as u64);
            report.secure = true;
            report.tls = Some(tls);
            Ok::<_, Error>(())
        };
        let result = timeout(CONNECT_TIMEOUT, probe).await;
        report.error = match result {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(_) => Some(Error::Unreachable(format!(
                "{endpoint} did not respond in time"
            ))),
        };
        report
    }
}

async fn tcp(endpoint: &Endpoint) -> Result<(TcpStream, SocketAddr), Error> {
    let mut last = format!("{endpoint} has no addresses");
    for addr in endpoint.resolve().await? {
        match timeout(ADDRESS_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                stream.set_nodelay(true).ok();
                return Ok((stream, addr));
            }
            Ok(Err(e)) => last = format!("cannot reach {addr}: {e}"),
            Err(_) => last = format!("cannot reach {addr}: timed out"),
        }
    }
    Err(Error::Unreachable(last))
}

/// The configuration already allows nothing else. This checks what was really negotiated, so a
/// configuration mistake or library regression cannot silently weaken the connection.
fn check_policy(conn: &rustls::ClientConnection) -> Result<TlsReport, Error> {
    let version = conn.protocol_version();
    let group = conn.negotiated_key_exchange_group().map(|g| g.name());
    let resumed = conn.handshake_kind() == Some(HandshakeKind::Resumed);
    let alpn = conn.alpn_protocol();
    let suite = conn.negotiated_cipher_suite();
    if version != Some(ProtocolVersion::TLSv1_3) {
        return Err(Error::Insecure(format!(
            "negotiated {version:?}, not TLS 1.3"
        )));
    }
    if group != Some(NamedGroup::X25519MLKEM768) {
        return Err(Error::Insecure(format!(
            "negotiated {group:?}, not X25519MLKEM768"
        )));
    }
    if resumed || conn.is_early_data_accepted() {
        return Err(Error::Insecure(
            "the session was resumed or used early data".into(),
        ));
    }
    if conn.peer_certificates().is_none_or(|c| c.is_empty()) {
        return Err(Error::Insecure("the server sent no certificate".into()));
    }
    if alpn.is_some_and(|p| p != ALPN) {
        return Err(Error::Insecure("unexpected application protocol".into()));
    }
    Ok(TlsReport {
        protocol: "TLS 1.3".into(),
        key_exchange: "X25519MLKEM768".into(),
        cipher_suite: suite
            .map(|s| format!("{:?}", s.suite()))
            .unwrap_or_default(),
        certificate_verified: true,
        resumed,
        early_data: false,
        alpn: alpn.map(|p| String::from_utf8_lossy(p).into_owned()),
    })
}

fn tls_error(e: std::io::Error) -> Error {
    let Some(tls) = e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) else {
        return Error::Unreachable(format!("connection lost during the TLS handshake: {e}"));
    };
    match tls {
        rustls::Error::InvalidCertificate(why) => Error::Certificate(format!("{why:?}")),
        rustls::Error::PeerIncompatible(_)
        | rustls::Error::PeerMisbehaved(_)
        | rustls::Error::AlertReceived(
            AlertDescription::HandshakeFailure | AlertDescription::ProtocolVersion,
        ) => Error::Insecure(format!(
            "the server cannot negotiate TLS 1.3 with X25519MLKEM768 ({tls})"
        )),
        _ => Error::Unreachable(format!("TLS handshake failed: {tls}")),
    }
}

fn upgrade_error(e: tungstenite::Error) -> Error {
    match e {
        tungstenite::Error::Http(response) => Error::Upgrade(response.status().as_u16()),
        e => Error::Unreachable(format!("WebSocket upgrade failed: {e}")),
    }
}
