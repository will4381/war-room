//! The JavaScript edge: the Worker, its Durable Object, and the bindings that they need.
//!
//! No handler panics on purpose or returns an error. After a panic the SDK starts over with fresh
//! memory, but whoever waited for an answer waits for ever.

use std::cell::Cell;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;

use js_sys::{JsString, Promise, Reflect, Uint8Array};
use war_core::{DomainError, ErrorCode, Millis, Result};
use war_protocol::{PING, PONG};
use wasm_bindgen::prelude::*;
use worker::wasm_bindgen_futures::{JsFuture, future_to_promise, spawn_local};
use worker::worker_sys::{WebSocketRequestResponsePair, web_sys};
use worker::{
    AbortController, Context, Date, Delay, DurableObject, Env, Fetch, Headers, Method, Request,
    RequestInit, RequestRedirect, Response, ResponseBody, SqlCursorRawIterator, SqlStorage,
    SqlStorageValue, State, WebSocket, WebSocketPair, console_error, console_log, console_warn,
    durable_object, event,
};

use crate::host::{Host, Row, Socket, Sql, Value};
use crate::release::Asset;
use crate::server::{CLOSE_INTERNAL, FIRST_MESSAGE_MAX, LOCAL_DEVELOPMENT, Server};
use crate::webhook::{Bindings, Delivery, PAUSE_MS, TIMEOUT_MS};
use crate::{Route, route};

const NAMESPACE: &str = "WORKSPACES";
const CREATORS: &str = "WAR_WORKSPACE_CREATORS";
/// Destinations for waking hosted agents, with their credentials. See [`Bindings`].
const WEBHOOKS: &str = "WAR_WEBHOOKS";
/// The static files of this Worker. No route serves them.
const ASSETS: &str = "ASSETS";
/// For reading one of them.
const ASSET_TIMEOUT: Duration = Duration::from_secs(10);

#[wasm_bindgen]
extern "C" {
    /// `ctx.storage`, for a method that the SDK does not have, and one that the SDK only calls once awaited.
    #[wasm_bindgen(extends = js_sys::Object)]
    type SyncStorage;
    #[wasm_bindgen(method, structural, catch, js_name = transactionSync)]
    fn transaction_sync(
        this: &SyncStorage,
        callback: &mut dyn FnMut() -> Result<JsValue, JsValue>,
    ) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(method, structural, catch, js_name = setAlarm)]
    fn set_alarm(this: &SyncStorage, at: f64) -> Result<Promise, JsValue>;

    #[wasm_bindgen(js_namespace = crypto, js_name = getRandomValues, catch)]
    fn get_random_values(bytes: &Uint8Array) -> Result<JsValue, JsValue>;
}

// ---------------------------------------------------------------- Worker

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> worker::Result<Response> {
    let path = req.path();
    match classify(&req, &path) {
        Route::Health => Response::ok("ok"),
        Route::Refuse(status, why) => refuse(status, why),
        Route::Workspace(id) => {
            let object = env
                .durable_object(NAMESPACE)
                .and_then(|all| all.get_by_name(id));
            let answer = match object {
                Ok(object) => object.fetch_with_request(req).await,
                Err(error) => Err(error),
            };
            // Such as an overloaded object, or one that is moving. Clients try again.
            answer.or_else(|error| {
                console_error!("no answer from the object: {error}");
                refuse(503, "try again")
            })
        }
    }
}

fn classify<'a>(req: &Request, path: &'a str) -> Route<'a> {
    let header = |name: &str| req.headers().get(name).ok().flatten();
    route(req.method().as_ref(), path, header)
}

fn refuse(status: u16, why: &str) -> worker::Result<Response> {
    let mut response = Response::error(why, status)?;
    match status {
        405 => response.headers_mut().set("allow", "GET")?,
        426 => response.headers_mut().set("upgrade", "websocket")?,
        _ => {}
    }
    Ok(response)
}

// ---------------------------------------------------------------- Durable Object

/// One workspace. `fetch` only: the SDK would copy every frame into memory before asking whether it is
/// allowed to be that long, so the WebSocket handlers are below.
#[durable_object(fetch)]
pub struct Workspace {
    /// Shared with the downloads that are still being read.
    server: Rc<Server<Object, Storage>>,
    alarm: Rc<Alarm>,
    env: Env,
}

impl DurableObject for Workspace {
    /// Runs again whenever the object comes back from hibernation.
    fn new(state: State, env: Env) -> Self {
        let raw = state.as_raw();
        let answered = WebSocketRequestResponsePair::new(PING, PONG)
            .and_then(|pair| raw.set_websocket_auto_response(&pair));
        if answered.is_err() {
            console_error!("pings will not be answered");
        }
        let founders = variable(&env, CREATORS);
        let local = founders == LOCAL_DEVELOPMENT;
        // Shows in local runs that sockets outlive the memory of the object.
        if local {
            let resumed = raw.get_websockets().map_or(0, |sockets| sockets.len());
            if resumed > 0 {
                console_log!("War Room resumed {resumed} hibernated sockets");
            }
        }
        let storage = state.storage();
        let alarm = Alarm {
            storage: state.storage(),
            local,
            set: Cell::default(),
            seq: Cell::default(),
        };
        let sql = storage.sql();
        let server = Server::new(Object(state), Storage { storage, sql }, founders);
        Self {
            server: Rc::new(server),
            alarm: Rc::new(alarm),
            env,
        }
    }

    async fn fetch(&self, req: Request) -> worker::Result<Response> {
        self.connect(&req).or_else(|error| {
            console_error!("could not connect: {error}");
            refuse(503, "try again")
        })
    }
}

impl Workspace {
    fn connect(&self, req: &Request) -> worker::Result<Response> {
        let path = req.path();
        let Route::Workspace(id) = classify(req, &path) else {
            return refuse(404, "not found");
        };
        // The URL is what the client dialled. Headers such as `X-Forwarded-Host` are only its claim.
        let url = req.url()?;
        let pair = WebSocketPair::new()?;
        self.server
            .host()
            .0
            .as_raw()
            .accept_websocket(pair.server.as_ref())?;
        let socket = Connection(pair.server);
        if let Err(error) = self.server.opened(&socket, id, url.authority()) {
            socket.close(CLOSE_INTERNAL, "the server failed");
            return Err(error.message.into());
        }
        Response::from_websocket(pair.client)
    }
}

/// Called by the runtime. Not async, so that every message is done before the next one. Only a query for a
/// release file returns a promise, and holds nothing of a workspace while it waits.
#[wasm_bindgen]
impl Workspace {
    #[wasm_bindgen(js_name = webSocketMessage)]
    pub fn web_socket_message(
        &self,
        socket: web_sys::WebSocket,
        message: JsValue,
    ) -> Option<Promise> {
        let socket = Connection(socket.into());
        // The length is in UTF-16 units, which is never more than the bytes in UTF-8.
        let limit = self.server.frame_limit(&socket);
        let text = message
            .dyn_ref::<JsString>()
            .filter(|text| text.length() as usize <= limit);
        let download = self.server.received(&socket, text.map(String::from));
        // A stranger's message must not make the object look into its storage.
        if limit.max(self.server.frame_limit(&socket)) > FIRST_MESSAGE_MAX {
            // Still in the turn that committed the message, so both become durable together.
            self.alarm.arm(&self.server);
        }
        let download = download?;
        let (server, env) = (self.server.clone(), self.env.clone());
        Some(future_to_promise(async move {
            let text = read(&env, &download.asset).await;
            let text = text.map_err(|error| failed("release", error));
            server.downloaded(&socket, download, text);
            Ok(JsValue::UNDEFINED)
        }))
    }

    /// Never rejects, because the runtime would then run it again on a schedule of its own.
    #[wasm_bindgen(js_name = alarm)]
    pub fn ring(&self) -> Promise {
        let (server, alarm, env) = (self.server.clone(), self.alarm.clone(), self.env.clone());
        future_to_promise(async move {
            alarm.ring(&server, &env).await;
            Ok(JsValue::UNDEFINED)
        })
    }

    #[wasm_bindgen(js_name = webSocketClose)]
    pub fn web_socket_close(
        &self,
        socket: web_sys::WebSocket,
        code: u16,
        _reason: JsValue,
        _was_clean: bool,
    ) {
        let socket = Connection(socket.into());
        self.server.closed(&socket);
        // Completes the closing handshake. Other codes only describe a connection and cannot be sent.
        let code = if matches!(code, 3000..=4999) {
            code
        } else {
            1000
        };
        socket.close(code, "");
    }

    #[wasm_bindgen(js_name = webSocketError)]
    pub fn web_socket_error(&self, socket: web_sys::WebSocket, _error: JsValue) {
        self.server.closed(&Connection(socket.into()));
    }
}

/// The text of a variable or secret. Empty, which allows nothing, if it is not set or not text.
fn variable(env: &Env, name: &str) -> String {
    let value = Reflect::get(env.as_ref(), &name.into()).ok();
    value
        .and_then(|value| value.as_string())
        .unwrap_or_default()
}

/// The text of a static file, or `None` if there is no such file.
async fn read(env: &Env, asset: &Asset) -> worker::Result<Option<String>> {
    let assets = env.assets(ASSETS)?;
    // The binding ignores the host. Redirects are not followed, so nothing else is ever asked.
    let url = format!("https://assets.local{}", asset.path);
    let mut init = RequestInit::new();
    init.with_redirect(RequestRedirect::Manual);
    let reading = async {
        let response = assets.fetch(url, Some(init)).await?;
        match (response.status_code(), response.body()) {
            (200, ResponseBody::Stream(body)) => text(body, asset.limit).await.map(Some),
            (404, _) => Ok(None),
            (status, _) => Err(format!("unexpected answer {status}").into()),
        }
    };
    // Otherwise a file that never arrives would keep its place among the downloads.
    let read = within(ASSET_TIMEOUT, reading).await;
    read.unwrap_or_else(|| Err("the file took too long".into()))
}

/// `None` if `work` takes longer. It is dropped then.
async fn within<T>(limit: Duration, work: impl Future<Output = T>) -> Option<T> {
    let (mut work, mut late) = (pin!(work), pin!(Delay::from(limit)));
    poll_fn(|cx| match work.as_mut().poll(cx) {
        Poll::Pending => late.as_mut().poll(cx).map(|()| None),
        Poll::Ready(done) => Poll::Ready(Some(done)),
    })
    .await
}

/// Reads no further than `limit`. The SDK would read all of it first.
async fn text(body: &web_sys::ReadableStream, limit: usize) -> worker::Result<String> {
    let reader: web_sys::ReadableStreamDefaultReader = body.get_reader().unchecked_into();
    let mut bytes = Vec::with_capacity(limit);
    loop {
        let next = JsFuture::from(reader.read()).await?;
        if Reflect::get(&next, &"done".into())?.is_truthy() {
            return String::from_utf8(bytes).map_err(|_| "the file is not text".into());
        }
        let chunk: Uint8Array = Reflect::get(&next, &"value".into())?.dyn_into()?;
        if chunk.length() as usize > limit - bytes.len() {
            drop(reader.cancel());
            return Err("the file is too long".into());
        }
        bytes.extend(chunk.to_vec());
    }
}

// ---------------------------------------------------------------- alarm

/// The only alarm of the object: the earliest moment at which time alone changes something, such as the end of
/// a lease, or the next attempt to wake a hosted agent.
struct Alarm {
    storage: worker::Storage,
    /// Runs on somebody's own computer.
    local: bool,
    /// When it rings, as far as this memory knows.
    set: Cell<Option<Millis>>,
    /// The operation after which that was found out. Nothing else can change it.
    seq: Cell<Option<i64>>,
}

impl Alarm {
    /// The alarm outlives this memory. After a hibernation the first message of a member sets it again, so
    /// even one that was lost comes back.
    fn arm(self: &Rc<Self>, server: &Server<Object, Storage>) {
        let next = server.seq().and_then(|seq| {
            if self.seq.get() == Some(seq) {
                return Ok(None);
            }
            let next = server.next_alarm()?;
            self.seq.set(Some(seq));
            Ok(next)
        });
        match next {
            Ok(Some(at)) => self.set(at),
            // One that is still set finds nothing to do.
            Ok(None) => {}
            Err(error) => console_error!("alarm: {}", error.message),
        }
    }

    fn set(self: &Rc<Self>, at: Millis) {
        if self.set.replace(Some(at)) == Some(at) {
            return;
        }
        let storage = self.storage.as_raw().unchecked_ref::<SyncStorage>();
        let set = storage.set_alarm(at as f64);
        let alarm = self.clone();
        spawn_local(async move {
            let done = match set {
                Ok(set) => JsFuture::from(set).await.map(drop),
                Err(error) => Err(error),
            };
            if done.is_err() {
                console_error!("alarm: could not be set");
                alarm.set.set(None);
                alarm.seq.set(None);
            }
        });
    }

    async fn ring(self: &Rc<Self>, server: &Server<Object, Storage>, env: &Env) {
        self.set.set(None);
        self.seq.set(None);
        let bindings = Bindings::parse(&variable(env, WEBHOOKS), self.local);
        let bindings = bindings.unwrap_or_else(|problem| {
            console_error!("{problem}");
            Bindings::default()
        });
        let rung = server.ring(&bindings);
        // Before anything is awaited, in case the object stops while it waits for the answers.
        if rung.pause {
            self.set(server.host().now() + PAUSE_MS);
        } else {
            self.arm(server);
        }
        // Each of these starts its request when it is first polled, so nothing runs since it was claimed.
        let mut sending: Vec<_> = rung
            .deliveries
            .iter()
            .map(|delivery| {
                Some(Box::pin(async move {
                    server.answered(delivery, send(delivery).await);
                }))
            })
            .collect();
        poll_fn(|cx| {
            for slot in &mut sending {
                if let Some(work) = slot
                    && work.as_mut().poll(cx).is_ready()
                {
                    *slot = None;
                }
            }
            if sending.iter().all(Option::is_none) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        if !rung.pause {
            self.arm(server);
        }
    }
}

/// Makes one attempt and returns the status. The texts of errors are dropped, because they can quote the URL.
async fn send(delivery: &Delivery) -> Option<u16> {
    let abort = AbortController::default();
    let signal = abort.signal();
    let answer = within(Duration::from_millis(TIMEOUT_MS as u64), async {
        let headers = Headers::new();
        headers.set("authorization", &delivery.destination.authorization)?;
        headers.set("content-type", "application/json")?;
        let mut init = RequestInit::new();
        init.with_method(Method::Post)
            .with_headers(headers)
            // The credential goes to the URL in the secret and nowhere else.
            .with_redirect(RequestRedirect::Manual)
            .with_body(Some(delivery.body.as_str().into()));
        let request = Request::new_with_init(&delivery.destination.url, &init)?;
        Fetch::Request(request).send_with_signal(&signal).await
    })
    .await;
    let status = answer.and_then(|answer: worker::Result<Response>| answer.ok());
    let status = status.map(|response| response.status_code());
    // Ends a request that is late, and spares reading the body of an answer.
    abort.abort();
    status
}

struct Object(State);

impl Host for Object {
    type Socket = Connection;

    fn sockets(&self) -> Vec<Connection> {
        let sockets = self.0.as_raw().get_websockets().unwrap_or_else(|error| {
            console_error!("no list of sockets: {}", worker::Error::from(error));
            vec![]
        });
        sockets
            .into_iter()
            .map(|socket| Connection(socket.into()))
            .collect()
    }
    fn now(&self) -> Millis {
        Date::now().as_millis() as Millis
    }
    fn random(&self) -> Result<[u8; 32]> {
        let bytes = Uint8Array::new_with_length(32);
        get_random_values(&bytes).map_err(|error| failed("random", error.into()))?;
        let mut random = [0; 32];
        bytes.copy_to(&mut random);
        Ok(random)
    }
    fn log(&self, message: &str) {
        console_warn!("{message}");
    }
}

// ---------------------------------------------------------------- sockets

struct Connection(WebSocket);

impl Socket for Connection {
    fn attachment(&self) -> Option<String> {
        self.0.deserialize_attachment().ok().flatten()
    }
    fn attach(&self, text: &str) -> Result<()> {
        self.0
            .serialize_attachment(text)
            .map_err(|error| failed("attach", error))
    }
    fn send(&self, text: &str) -> Result<()> {
        self.0
            .send_with_str(text)
            .map_err(|error| failed("send", error))
    }
    fn close(&self, code: u16, reason: &str) {
        if let Err(error) = self.0.close(Some(code), Some(reason)) {
            console_warn!("close: {error}");
        }
    }
}

// ---------------------------------------------------------------- storage

struct Storage {
    storage: worker::Storage,
    sql: SqlStorage,
}

impl Sql for Storage {
    type Rows = Rows;

    fn query(&self, sql: &str, params: Vec<Value>) -> Result<Rows> {
        let params: Vec<SqlStorageValue> = params.into_iter().map(Into::into).collect();
        let cursor = self.sql.exec(sql, params).map_err(refused)?;
        Ok(Rows(cursor.raw()))
    }

    fn script(&self, sql: &str) -> Result<()> {
        self.sql.exec(sql, None).map(drop).map_err(refused)
    }

    fn transaction<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let storage = self.storage.as_raw().unchecked_ref::<SyncStorage>();
        let (mut work, mut outcome) = (Some(work), None);
        // Throwing is what rolls back.
        let ended = storage.transaction_sync(&mut || {
            let result = work.take().map(|work| work());
            let done = matches!(result, Some(Ok(_)));
            outcome = result;
            if done {
                Ok(JsValue::UNDEFINED)
            } else {
                Err(JsValue::from_str("rolled back"))
            }
        });
        match (outcome, ended) {
            (Some(Err(error)), _) => Err(error),
            (Some(Ok(value)), Ok(_)) => Ok(value),
            // It did not commit.
            (_, Err(error)) => Err(refused(error.into())),
            (None, Ok(_)) => Err(DomainError::internal("the transaction did not run")),
        }
    }
}

struct Rows(SqlCursorRawIterator);

impl Iterator for Rows {
    type Item = Result<Row>;

    fn next(&mut self) -> Option<Result<Row>> {
        let row = self.0.next()?.map_err(refused);
        Some(row.and_then(|row| row.into_iter().map(TryInto::try_into).collect()))
    }
}

impl From<Value> for SqlStorageValue {
    fn from(value: Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Integer(number) => Self::Integer(number),
            Value::Text(text) => Self::String(text),
        }
    }
}

impl TryFrom<SqlStorageValue> for Value {
    type Error = DomainError;

    fn try_from(value: SqlStorageValue) -> Result<Self> {
        match value {
            SqlStorageValue::Null => Ok(Self::Null),
            SqlStorageValue::Integer(number) => Ok(Self::Integer(number)),
            SqlStorageValue::String(text) => Ok(Self::Text(text)),
            _ => Err(DomainError::internal(
                "unexpected kind of value in the database",
            )),
        }
    }
}

/// What SQLite did not accept. Only two causes mean anything to a client, and the text stays here.
fn refused(error: worker::Error) -> DomainError {
    let text = error.to_string();
    if text.contains("SQLITE_FULL") {
        console_error!("storage: {text}");
        DomainError::new(ErrorCode::LimitExceeded, "the workspace is full")
    } else if text.contains("SQLITE_CONSTRAINT") {
        console_error!("storage: {text}");
        DomainError::conflict("this contradicts a record that is already stored")
    } else {
        failed("storage", error)
    }
}

/// Internal errors are logged where they are answered.
fn failed(what: &str, error: worker::Error) -> DomainError {
    DomainError::internal(format!("{what}: {error}"))
}
