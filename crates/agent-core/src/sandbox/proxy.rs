//! The HTTP proxy a sandboxed command reaches the network through, one per command.
//!
//! It listens on `127.0.0.1` on a port of its own; the sandbox lets the command connect to
//! that port and nothing else, and the command's environment points `HTTP_PROXY` /
//! `HTTPS_PROXY` at it. Other programs can find the port too, so a connection is dropped
//! before anything is read from it unless it comes from the command (`peer`). It takes one
//! request per connection:
//! - `CONNECT host:port` (HTTPS and any other TLS): checked, connected, then the bytes are
//!   relayed both ways untouched;
//! - an absolute-form request (`GET http://host/path HTTP/1.1`): checked, connected, sent on
//!   in origin form with the hop-by-hop headers dropped, `Host` set to the target and
//!   `Connection: close`, then relayed. The server's answer is passed on whole even when it
//!   stops taking the request early.
//!
//! Every target is decided by the [`Gate`] before anything is resolved, since a DNS lookup
//! of a name can itself carry data out. The answer is kept for the rest of the command, and
//! requests for a target being decided wait for that one answer (and the command's timeout
//! stands still meanwhile: the gate may be asking the user). An allowed name is then
//! resolved and only the addresses the gate lets through ([`Gate::address`]: public ones,
//! private ones its rules name, never reserved ones) are tried; the connection goes to the
//! address that was checked, so a name that resolves differently a
//! moment later can't redirect it. Refusals are answered with `403` (`502` when the target
//! can't be reached) and a plain-text reason, and recorded in a [`Report`] for the
//! command's result. Stopping the proxy closes every connection it holds.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OnceCell, Semaphore};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::exec::Pause;
use super::network::{
    address_kind, canonical_ip, is_local_host, AddressKind, DomainRule, Host, Target,
};
use super::peer::{self, Caller, CommandId};
use super::Network;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Longest request head (request line and headers) accepted.
const MAX_HEAD: usize = 16 * 1024;
const MAX_HEADERS: usize = 100;
/// How long a client has to send its request head.
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for one address.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for all of a target's addresses together.
const CONNECT_DEADLINE: Duration = Duration::from_secs(20);
/// Kept back from [`CONNECT_DEADLINE`] for each address still to be tried, so unresponsive
/// ones before it can't use up its turn. Enough for a lost first packet to be sent again.
const CONNECT_RESERVE: Duration = Duration::from_secs(2);
/// Addresses tried for one name.
const MAX_ADDRESSES: usize = 4;
/// Connections one proxy holds at once; more are closed straight away.
const MAX_CONNECTIONS: usize = 128;
/// Targets one proxy keeps a decision for; past this, new targets are refused.
const MAX_TARGETS: usize = 256;
/// Entries kept in each list of a [`Report`].
const MAX_REPORTED: usize = 50;

/// Why a request wasn't let through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// On the blocked domains in Settings.
    Blocked,
    /// Not on the allowed domains, and nobody was asked.
    NotAllowed,
    /// The user was asked and said no.
    UserDenied,
    /// The user was asked and didn't answer before the command or reply ended or the
    /// question timed out.
    NoAnswer,
    /// The command asked for more domains than one command may ask about.
    TooMany,
    /// A private network address no allowed entry names on that port (or a name resolving
    /// only to such).
    PrivateAddress,
    /// This computer, link-local or cloud metadata, or another reserved address (or a name
    /// resolving only to such): never reachable.
    ReservedAddress,
    /// A port on this computer no `localhost` entry lists.
    LocalPort,
    /// Allowed, but it doesn't resolve or no address took the connection.
    Unreachable,
}

impl Refusal {
    /// Why, as the end of a sentence ("… was blocked: <reason>").
    pub fn reason(self) -> &'static str {
        match self {
            Self::Blocked => "it is on the blocked domains in Settings",
            Self::NotAllowed => "it isn't on the allowed domains",
            Self::UserDenied => "the user denied it",
            Self::NoAnswer => "the user didn't answer when asked to allow it",
            Self::TooMany => "the command asked for too many domains",
            Self::PrivateAddress => {
                "it is on a private network: the allowed domains must also list its address \
                 or range (like 192.168.1.0/24), either without ports or with this one"
            }
            Self::LocalPort => {
                "it is a service on this computer, and only ports the user lists \
                 (localhost:<port>, under Advanced) can be reached"
            }
            Self::ReservedAddress => {
                "it is this computer, a link-local or cloud metadata address, or another \
                 reserved address, which commands can never reach"
            }
            Self::Unreachable => "it couldn't be resolved or connected to",
        }
    }

    /// The `X-Proxy-Error` value.
    fn code(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::NotAllowed => "not-allowed",
            Self::UserDenied => "denied",
            Self::NoAnswer => "no-answer",
            Self::TooMany => "too-many",
            Self::PrivateAddress => "private-address",
            Self::ReservedAddress => "reserved-address",
            Self::LocalPort => "local-port",
            Self::Unreachable => "unreachable",
        }
    }
}

/// Decides whether a command may reach a target. Asked once per target per proxy, before
/// any DNS lookup; it may take its time (ask the user).
pub trait Gate: Send + Sync {
    fn check<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<(), Refusal>>;

    /// Whether the proxy may connect to `address` (an allowed target's, resolved or
    /// literal). By default only public addresses.
    fn address(&self, address: SocketAddr) -> Result<(), Refusal> {
        address_rules(address, &[], &[])
    }
}

/// Whether a command may connect to `address` under these blocked and allowed entries:
/// never to a reserved address or a blocked one; to a public one; to a private one only
/// when an allowed entry is that address or a range holding it, and lists the port or no
/// ports; to this computer only on a port a `localhost` entry lists. An IPv4-mapped IPv6
/// address (as a resolver may answer) is judged as its IPv4 address, so an entry naming that
/// address applies to it.
pub fn address_rules(
    address: SocketAddr,
    blocked: &[DomainRule],
    allowed: &[DomainRule],
) -> Result<(), Refusal> {
    let ip = canonical_ip(address.ip());
    let address = SocketAddr::new(ip, address.port());
    let target = Target {
        host: Host::Ip(ip),
        port: address.port(),
    };
    match address_kind(ip) {
        AddressKind::Reserved => Err(Refusal::ReservedAddress),
        _ if blocked.iter().any(|r| r.blocks(&target)) => Err(Refusal::Blocked),
        AddressKind::Public => Ok(()),
        _ if allowed.iter().any(|r| r.grants_address(address)) => Ok(()),
        AddressKind::Private => Err(Refusal::PrivateAddress),
        AddressKind::Loopback => Err(Refusal::LocalPort),
    }
}

/// Where the proxy connects: name resolution. Tests swap it for one that resolves made-up
/// names to local servers.
pub trait Upstream: Send + Sync {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> BoxFuture<'a, io::Result<Vec<SocketAddr>>>;

    /// Addresses connected to whatever the gate says: the tests' local servers. None for
    /// the system.
    fn bypasses_gate(&self, _ip: IpAddr) -> bool {
        false
    }
}

/// The system resolver.
pub struct SystemUpstream;

impl Upstream for SystemUpstream {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> BoxFuture<'a, io::Result<Vec<SocketAddr>>> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
    }
}

/// What a command's requests met, for its result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Targets connected to, each once.
    pub reached: Vec<Target>,
    /// Targets refused, each once with its first refusal.
    pub refused: Vec<(Target, Refusal)>,
    /// Requests that weren't valid proxy requests.
    pub malformed: u32,
}

/// Whose connections a proxy takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Callers {
    /// Its command's only.
    Command,
    /// Anyone's: tests of the protocol, which connect without a sandbox.
    #[cfg(test)]
    Anyone,
}

/// A running proxy. Dropping it stops it too, without waiting.
pub struct Proxy {
    port: u16,
    id: CommandId,
    stop: CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
    shared: Arc<Shared>,
}

/// A target's decision, made once and shared by the requests waiting for it.
type Decision = Arc<OnceCell<Result<(), Refusal>>>;

struct Shared {
    /// The proxy's own port, which it never connects to.
    own_port: u16,
    id: CommandId,
    callers: Callers,
    /// Whether a connection was dropped for its caller (logged once).
    strangers: AtomicBool,
    gate: Arc<dyn Gate>,
    upstream: Arc<dyn Upstream>,
    pause: Arc<Pause>,
    decisions: Mutex<HashMap<Target, Decision>>,
    report: Mutex<Report>,
}

impl Proxy {
    /// Listens on `127.0.0.1` on a free port, for the command started with
    /// [`Self::network`].
    pub async fn start(gate: Arc<dyn Gate>, upstream: Arc<dyn Upstream>) -> io::Result<Self> {
        Self::start_for(Callers::Command, gate, upstream).await
    }

    async fn start_for(
        callers: Callers,
        gate: Arc<dyn Gate>,
        upstream: Arc<dyn Upstream>,
    ) -> io::Result<Self> {
        let id = CommandId::new();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            own_port: port,
            id,
            callers,
            strangers: AtomicBool::new(false),
            gate,
            upstream,
            pause: Arc::new(Pause::default()),
            decisions: Mutex::new(HashMap::new()),
            report: Mutex::new(Report::default()),
        });
        let stop = CancellationToken::new();
        let task = tokio::spawn(serve(listener, shared.clone(), stop.clone()));
        Ok(Self {
            port,
            id,
            stop,
            task: Some(task),
            shared,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The network policy of the command this proxy is for.
    pub fn network(&self) -> Network {
        Network::Proxy {
            port: self.port,
            id: self.id,
        }
    }

    /// The URL commands are given (`HTTP_PROXY` and the like).
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Held while a target is being decided: the command's timeout stands still.
    pub fn pause(&self) -> Arc<Pause> {
        self.shared.pause.clone()
    }

    /// Stops listening, closes every connection, and returns what the requests met.
    pub async fn stop(mut self) -> Report {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        self.shared.report.lock().expect("report lock").clone()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn serve(listener: TcpListener, shared: Arc<Shared>, stop: CancellationToken) {
    let mut connections = JoinSet::new();
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, caller)) => {
                    let Ok(permit) = permits.clone().try_acquire_owned() else {
                        continue;
                    };
                    let shared = shared.clone();
                    connections.spawn(async move {
                        let _permit = permit;
                        if shared.admits(caller).await {
                            handle(stream, &shared).await;
                        }
                    });
                }
                // Out of file descriptors and the like: don't spin.
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            },
        }
    }
    connections.shutdown().await;
}

async fn handle(mut client: TcpStream, shared: &Shared) {
    let _ = client.set_nodelay(true);
    let head = match tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut client)).await {
        Ok(Ok(head)) => head,
        Ok(Err(HeadError::TooLarge)) => {
            shared.malformed();
            return reply(
                &mut client,
                431,
                "Request Header Fields Too Large",
                "bad-request",
                "The request head is too large.",
            )
            .await;
        }
        // Closed, failed or too slow: nothing worth answering.
        _ => return,
    };
    let request = match parse(&head.bytes) {
        Ok(r) => r,
        Err(message) => {
            shared.malformed();
            return reply(&mut client, 400, "Bad Request", "bad-request", &message).await;
        }
    };
    let target = request.target.clone();
    let result = match shared.decide(&target).await {
        Ok(()) => shared.connect(&target).await,
        Err(refusal) => Err(refusal),
    };
    let mut upstream = match result {
        Ok(upstream) => upstream,
        Err(refusal) => {
            shared.refused(&target, refusal);
            let (status, phrase) = if refusal == Refusal::Unreachable {
                (502, "Bad Gateway")
            } else {
                (403, "Forbidden")
            };
            let message = format!(
                "The command sandbox's network rules blocked {target}: {}.",
                refusal.reason()
            );
            return reply(&mut client, status, phrase, refusal.code(), &message).await;
        }
    };
    shared.reached(&target);
    let _ = upstream.set_nodelay(true);
    let head_sent = match &request.forward {
        None => {
            let established = b"HTTP/1.1 200 Connection established\r\n\r\n";
            if client.write_all(established).await.is_err() {
                return;
            }
            true
        }
        Some(head) => upstream.write_all(head).await.is_ok(),
    };
    // Whatever the client sent after its head (a TLS hello, a request body) goes on first.
    let sending = head_sent && upstream.write_all(&head.rest).await.is_ok();
    relay(client.split(), upstream.split(), sending).await;
}

/// How copying one direction ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// The reader's end of file, passed on to the writer.
    Eof,
    ReadFailed,
    WriteFailed,
}

/// Relays both ways until both have ended. A server may answer and close without taking the
/// whole request (a `413` to an upload), so when sending to `upstream` fails (or has already:
/// `sending` is false) its answer is still passed on to the end. That is what
/// `tokio::io::copy_bidirectional` doesn't do: it drops both directions on the first error.
async fn relay<CR, CW, UR, UW>(
    (mut from_client, mut to_client): (CR, CW),
    (mut from_upstream, mut to_upstream): (UR, UW),
    sending: bool,
) where
    CR: AsyncRead + Unpin,
    CW: AsyncWrite + Unpin,
    UR: AsyncRead + Unpin,
    UW: AsyncWrite + Unpin,
{
    {
        let answered = CancellationToken::new();
        let request = async {
            if sending {
                let ended = copy(&mut from_client, &mut to_upstream).await;
                if ended != Ended::WriteFailed {
                    return ended;
                }
            }
            // A client still sending may not read the answer until it is done: take the rest.
            answered
                .run_until_cancelled(discard(&mut from_client, usize::MAX))
                .await;
            Ended::WriteFailed
        };
        let answer = async {
            let ended = copy(&mut from_upstream, &mut to_client).await;
            answered.cancel();
            ended
        };
        tokio::pin!(request, answer);
        let client_gone = tokio::select! {
            ended = &mut request => {
                ended == Ended::ReadFailed || answer.await == Ended::WriteFailed
            }
            ended = &mut answer => match ended {
                // Only this direction is over: a tunnel's client may go on sending.
                Ended::Eof => request.await == Ended::ReadFailed,
                Ended::ReadFailed => false,
                Ended::WriteFailed => true,
            },
        };
        if client_gone {
            return;
        }
    }
    finish(&mut from_client, &mut to_client).await;
}

async fn copy(from: &mut (impl AsyncRead + Unpin), to: &mut (impl AsyncWrite + Unpin)) -> Ended {
    let mut buf = vec![0u8; 8 * 1024];
    loop {
        match from.read(&mut buf).await {
            Ok(0) if to.shutdown().await.is_ok() => return Ended::Eof,
            Ok(0) => return Ended::WriteFailed,
            Ok(n) if to.write_all(&buf[..n]).await.is_err() => return Ended::WriteFailed,
            Ok(_) => {}
            Err(_) => return Ended::ReadFailed,
        }
    }
}

/// Reads and drops up to about `left` bytes, to the end of `from` at most.
async fn discard(from: &mut (impl AsyncRead + Unpin), mut left: usize) {
    let mut sink = vec![0u8; 4096];
    while left > 0 {
        match from.read(&mut sink).await {
            Ok(0) | Err(_) => break,
            Ok(n) => left = left.saturating_sub(n),
        }
    }
}

/// Ends an answered connection. Closing with unread input resets it, which can discard the
/// answer before the client reads it: take what's left (a body, an oversized head) first.
async fn finish(from: &mut (impl AsyncRead + Unpin), to: &mut (impl AsyncWrite + Unpin)) {
    let _ = to.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(1), discard(from, 256 * 1024)).await;
}

impl Shared {
    /// Whether a connection from `caller` is the command's own. Anything that can't be found
    /// out is a no.
    async fn admits(&self, caller: SocketAddr) -> bool {
        match self.callers {
            Callers::Command => {}
            #[cfg(test)]
            Callers::Anyone => return true,
        }
        let SocketAddr::V4(caller) = caller else {
            return false;
        };
        let id = self.id;
        let proxy = SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.own_port);
        // Asks the system about its processes or connections: up to some milliseconds.
        let found = tokio::task::spawn_blocking(move || peer::classify(id, caller, proxy))
            .await
            .unwrap_or(Caller::Unknown);
        if found == Caller::Command {
            return true;
        }
        if !self.strangers.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                caller = ?found,
                "a connection to a command's network proxy didn't come from the command: refused"
            );
        }
        false
    }

    /// The gate's answer for `target`, asked once; requests for a target being decided wait
    /// for the same answer, with the command's clock paused.
    async fn decide(&self, target: &Target) -> Result<(), Refusal> {
        let cell = {
            let mut decisions = self.decisions.lock().expect("decisions lock");
            if !decisions.contains_key(target) && decisions.len() >= MAX_TARGETS {
                return Err(Refusal::TooMany);
            }
            decisions.entry(target.clone()).or_default().clone()
        };
        if let Some(decided) = cell.get() {
            return *decided;
        }
        let _paused = self.pause.hold();
        *cell.get_or_init(|| self.gate.check(target)).await
    }

    /// A connection to one of `target`'s permitted addresses.
    async fn connect(&self, target: &Target) -> Result<TcpStream, Refusal> {
        let addresses = match &target.host {
            Host::Ip(ip) => vec![SocketAddr::new(*ip, target.port)],
            // This computer is never looked up: a resolver could answer anything.
            host if is_local_host(host) => vec![
                SocketAddr::new(Ipv4Addr::LOCALHOST.into(), target.port),
                SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), target.port),
            ],
            Host::Name(name) => {
                match tokio::time::timeout(
                    RESOLVE_TIMEOUT,
                    self.upstream.resolve(name, target.port),
                )
                .await
                {
                    Ok(Ok(addresses)) => addresses,
                    _ => return Err(Refusal::Unreachable),
                }
            }
        };
        if addresses.is_empty() {
            return Err(Refusal::Unreachable);
        }
        let mut refusal = None;
        let permitted: Vec<SocketAddr> = addresses
            .into_iter()
            .filter(|a| {
                if canonical_ip(a.ip()).is_loopback() && a.port() == self.own_port {
                    refusal.get_or_insert(Refusal::LocalPort);
                    return false;
                }
                if self.upstream.bypasses_gate(a.ip()) {
                    return true;
                }
                let verdict = self.gate.address(*a);
                if let Err(r) = verdict {
                    refusal.get_or_insert(r);
                }
                verdict.is_ok()
            })
            .collect();
        if permitted.is_empty() {
            return Err(refusal.unwrap_or(Refusal::Unreachable));
        }
        connect_first(&permitted, TcpStream::connect)
            .await
            .ok_or(Refusal::Unreachable)
    }

    fn refused(&self, target: &Target, refusal: Refusal) {
        let mut report = self.report.lock().expect("report lock");
        if report.refused.len() < MAX_REPORTED && !report.refused.iter().any(|(t, _)| t == target) {
            report.refused.push((target.clone(), refusal));
        }
    }

    fn reached(&self, target: &Target) {
        let mut report = self.report.lock().expect("report lock");
        if report.reached.len() < MAX_REPORTED && !report.reached.contains(target) {
            report.reached.push(target.clone());
        }
    }

    fn malformed(&self) {
        let mut report = self.report.lock().expect("report lock");
        report.malformed = report.malformed.saturating_add(1);
    }
}

/// The first connection one of `addresses` takes, tried in order: at most [`MAX_ADDRESSES`]
/// of them, for [`CONNECT_TIMEOUT`] each and [`CONNECT_DEADLINE`] in all.
async fn connect_first<S, F>(
    addresses: &[SocketAddr],
    connect: impl Fn(SocketAddr) -> F,
) -> Option<S>
where
    F: Future<Output = io::Result<S>>,
{
    let deadline = Instant::now() + CONNECT_DEADLINE;
    let mut reserved = CONNECT_RESERVE * addresses.len().min(MAX_ADDRESSES) as u32;
    for address in addresses.iter().take(MAX_ADDRESSES) {
        reserved -= CONNECT_RESERVE;
        let now = Instant::now();
        let until = (now + CONNECT_TIMEOUT).min(deadline - reserved);
        // Its turn is over already (the app got no time to run): `timeout_at` would still
        // start the attempt.
        if until <= now {
            continue;
        }
        if let Ok(Ok(stream)) = tokio::time::timeout_at(until, connect(*address)).await {
            return Some(stream);
        }
    }
    None
}

/// A plain-text answer, then the connection is closed.
async fn reply(client: &mut TcpStream, status: u16, phrase: &str, code: &str, message: &str) {
    let body = format!("{message}\n");
    let response = format!(
        "HTTP/1.1 {status} {phrase}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\nX-Proxy-Error: {code}\r\n\r\n{body}",
        body.len()
    );
    if client.write_all(response.as_bytes()).await.is_err() {
        return;
    }
    let (mut from_client, mut to_client) = client.split();
    finish(&mut from_client, &mut to_client).await;
}

/// A request head and whatever arrived after it.
struct Head {
    bytes: Vec<u8>,
    rest: Vec<u8>,
}

enum HeadError {
    TooLarge,
    Closed,
}

impl From<io::Error> for HeadError {
    fn from(_: io::Error) -> Self {
        Self::Closed
    }
}

async fn read_head(stream: &mut TcpStream) -> Result<Head, HeadError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(HeadError::Closed);
        }
        let from = buf.len().saturating_sub(3);
        buf.extend_from_slice(&chunk[..n]);
        if let Some(at) = find(&buf[from..], b"\r\n\r\n") {
            let end = from + at + 4;
            if end > MAX_HEAD {
                return Err(HeadError::TooLarge);
            }
            let rest = buf.split_off(end);
            return Ok(Head { bytes: buf, rest });
        }
        if buf.len() > MAX_HEAD {
            return Err(HeadError::TooLarge);
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// A parsed proxy request.
#[derive(Debug)]
struct Request {
    target: Target,
    /// The head to send on (absolute-form requests); `None` for `CONNECT`.
    forward: Option<Vec<u8>>,
}

/// Headers that belong to one connection, not the request (plus `Host`, which is set from
/// the target). `Transfer-Encoding` stays: the body is relayed as it is.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "proxy-connection",
    "keep-alive",
    "proxy-authorization",
    "proxy-authenticate",
    "te",
    "trailer",
    "upgrade",
    "host",
];

/// Parses a request head (ending in an empty line). Strict: lines end in CRLF, no line
/// folding, no control characters, token header names, HTTP/1.0 or 1.1 only.
fn parse(head: &[u8]) -> Result<Request, String> {
    // Without the empty line's CRLF and the last line's LF: every line then ends in CR.
    let head = head
        .strip_suffix(b"\n\r\n")
        .ok_or("the request head doesn't end with an empty line")?;
    let mut lines = head.split(|&b| b == b'\n').map(|l| {
        l.strip_suffix(b"\r")
            .filter(|l| !l.contains(&b'\r'))
            .ok_or_else(|| "lines must end with CRLF".to_owned())
    });
    let request_line = lines.next().ok_or("the request is empty")??;
    let request_line =
        std::str::from_utf8(request_line).map_err(|_| "the request line isn't text")?;
    let parts: Vec<&str> = request_line.split(' ').collect();
    let &[method, uri, version] = parts.as_slice() else {
        return Err("the request line must be `METHOD target HTTP/1.1`".into());
    };
    if method.is_empty() || !method.bytes().all(is_token) {
        return Err("the method isn't valid".into());
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err("only HTTP/1.0 and HTTP/1.1 are supported".into());
    }
    let mut headers: Vec<(&str, &[u8])> = Vec::new();
    for line in lines {
        let line = line?;
        if headers.len() >= MAX_HEADERS {
            return Err("too many headers".into());
        }
        let colon = line
            .iter()
            .position(|&b| b == b':')
            .ok_or("a header line has no `:`")?;
        let name = std::str::from_utf8(&line[..colon]).map_err(|_| "a header name isn't text")?;
        if name.is_empty() || !name.bytes().all(is_token) {
            return Err("a header name isn't valid (folded lines aren't accepted)".into());
        }
        let value = trim_ows(&line[colon + 1..]);
        if value.iter().any(|&b| (b < 0x20 && b != b'\t') || b == 0x7f) {
            return Err(format!("the `{name}` header has control characters"));
        }
        headers.push((name, value));
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        let target = Target::parse_authority(uri, None)?;
        return Ok(Request {
            target,
            forward: None,
        });
    }
    let lower = uri.get(..8).unwrap_or(uri).to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Err("send https:// requests through CONNECT".into());
    }
    let Some(rest) = uri.get(7..).filter(|_| lower.starts_with("http://")) else {
        return Err(
            "this is a proxy: send absolute http:// URLs, or CONNECT for anything else".into(),
        );
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    if authority.contains('@') {
        return Err("URLs with a user name aren't accepted".into());
    }
    let target = Target::parse_authority(authority, Some(80))?;
    let path = path.split('#').next().unwrap_or_default();
    let path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    if path.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err("the URL has spaces or control characters".into());
    }

    // Names listed in `Connection` are hop-by-hop too.
    let mut listed: Vec<String> = Vec::new();
    for (_, value) in headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("connection"))
    {
        for name in String::from_utf8_lossy(value).split(',') {
            listed.push(name.trim().to_ascii_lowercase());
        }
    }
    let mut out = format!("{method} {path} {version}\r\n").into_bytes();
    let host = if target.port == 80 {
        target.host.to_string()
    } else {
        target.to_string()
    };
    out.extend_from_slice(format!("Host: {host}\r\n").as_bytes());
    for (name, value) in &headers {
        let lower = name.to_ascii_lowercase();
        if HOP_BY_HOP.contains(&lower.as_str()) || listed.contains(&lower) {
            continue;
        }
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    Ok(Request {
        target,
        forward: Some(out),
    })
}

fn is_token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

fn trim_ows(mut v: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = v {
        v = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = v {
        v = rest;
    }
    v
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::AsyncBufReadExt;

    /// Decides from a table; anything else is `NotAllowed`. Counts the checks it got.
    pub(crate) struct TableGate {
        pub table: Vec<(&'static str, Result<(), Refusal>)>,
        pub delay: Duration,
        pub checks: AtomicUsize,
    }

    impl TableGate {
        pub(crate) fn new(table: Vec<(&'static str, Result<(), Refusal>)>) -> Self {
            Self {
                table,
                delay: Duration::ZERO,
                checks: AtomicUsize::new(0),
            }
        }
    }

    impl Gate for TableGate {
        fn check<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<(), Refusal>> {
            Box::pin(async move {
                self.checks.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(self.delay).await;
                let host = match &target.host {
                    Host::Name(n) => n.clone(),
                    Host::Ip(ip) => ip.to_string(),
                };
                self.table
                    .iter()
                    .find(|(h, _)| *h == host)
                    .map_or(Err(Refusal::NotAllowed), |(_, r)| *r)
            })
        }
    }

    /// Resolves made-up names; loopback counts as permitted so tests can use local servers.
    pub(crate) struct FakeUpstream(pub HashMap<&'static str, Vec<IpAddr>>);

    impl Upstream for FakeUpstream {
        fn resolve<'a>(
            &'a self,
            host: &'a str,
            port: u16,
        ) -> BoxFuture<'a, io::Result<Vec<SocketAddr>>> {
            Box::pin(async move {
                Ok(self
                    .0
                    .get(host)
                    .map(|ips| ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect())
                    .unwrap_or_default())
            })
        }

        fn bypasses_gate(&self, ip: IpAddr) -> bool {
            ip.is_loopback()
        }
    }

    /// A server on loopback that answers each connection with what it received: a plain
    /// HTTP response whose body is the request head (HTTP mode), or an echo of every byte.
    /// The request's body is read first: closing with it unread resets the connection, and
    /// the system may then drop the end of the answer (#233).
    pub(crate) async fn origin(http: bool) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    if http {
                        let Ok(head) = read_head(&mut s).await else {
                            return;
                        };
                        let body = head.bytes;
                        let length = String::from_utf8_lossy(&body)
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: ")?.parse().ok())
                            .unwrap_or(0usize);
                        let mut unread = vec![0u8; length.saturating_sub(head.rest.len())];
                        if s.read_exact(&mut unread).await.is_err() {
                            return;
                        }
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = s.write_all(resp.as_bytes()).await;
                        let _ = s.write_all(&body).await;
                    } else {
                        let (mut r, mut w) = s.split();
                        let _ = tokio::io::copy(&mut r, &mut w).await;
                    }
                });
            }
        });
        port
    }

    fn loopback() -> IpAddr {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }

    async fn proxy(gate: TableGate) -> (Proxy, Arc<TableGate>) {
        let gate = Arc::new(gate);
        let upstream = FakeUpstream(HashMap::from([
            ("allowed.test", vec![loopback()]),
            ("private.test", vec!["10.0.0.1".parse().unwrap()]),
            ("mixed.test", vec!["10.0.0.1".parse().unwrap(), loopback()]),
            ("nowhere.test", vec![]),
        ]));
        let p = Proxy::start_for(Callers::Anyone, gate.clone(), Arc::new(upstream))
            .await
            .unwrap();
        (p, gate)
    }

    /// Sends `request` to the proxy; the status line, the headers and the rest.
    async fn send(port: u16, request: &[u8]) -> (String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(request).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out)).await;
        let text = String::from_utf8_lossy(&out).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        (head.to_owned(), body.to_owned())
    }

    #[tokio::test]
    async fn connect_tunnels_to_an_allowed_host() {
        let echo = origin(false).await;
        let (p, _) = proxy(TableGate::new(vec![("allowed.test", Ok(()))])).await;
        let mut s = TcpStream::connect(("127.0.0.1", p.port())).await.unwrap();
        // The first bytes of the tunnel arrive with the request, as TLS clients send them.
        s.write_all(
            format!("CONNECT allowed.test:{echo} HTTP/1.1\r\nHost: allowed.test\r\n\r\nping")
                .as_bytes(),
        )
        .await
        .unwrap();
        let Ok(head) = read_head(&mut s).await else {
            panic!("no answer")
        };
        assert_eq!(head.bytes, b"HTTP/1.1 200 Connection established\r\n\r\n");
        let mut got = head.rest;
        while got.len() < 4 {
            let mut more = [0u8; 4];
            let n = s.read(&mut more).await.unwrap();
            assert!(n > 0, "the tunnel closed");
            got.extend_from_slice(&more[..n]);
        }
        assert_eq!(got, b"ping");
        let mut got = [0u8; 4];
        s.write_all(b"pong").await.unwrap();
        s.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"pong");
        // Stopping closes the tunnel.
        let report = p.stop().await;
        let mut rest = Vec::new();
        let n = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut rest))
            .await
            .expect("the tunnel stayed open")
            .unwrap_or(0);
        assert_eq!(n, 0);
        assert_eq!(
            report.reached,
            vec![Target::parse_authority(&format!("allowed.test:{echo}"), None).unwrap()]
        );
        assert!(report.refused.is_empty());
    }

    #[tokio::test]
    async fn plain_http_is_sent_on_in_origin_form() {
        let http = origin(true).await;
        let (p, _) = proxy(TableGate::new(vec![("allowed.test", Ok(()))])).await;
        let (status, body) = send(
            p.port(),
            format!(
                "POST http://Allowed.Test:{http}/a/b?c=1#frag HTTP/1.1\r\nHost: evil.test\r\n\
                 Proxy-Authorization: Basic eDp5\r\nProxy-Connection: keep-alive\r\n\
                 Connection: keep-alive, X-Secret\r\nX-Secret: 1\r\nX-Kept:  v \r\n\
                 Content-Length: 4\r\n\r\nbody"
            )
            .as_bytes(),
        )
        .await;
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let lines: Vec<&str> = body.split("\r\n").collect();
        assert_eq!(lines[0], "POST /a/b?c=1 HTTP/1.1");
        assert_eq!(lines[1], format!("Host: allowed.test:{http}"));
        assert!(lines.contains(&"X-Kept: v"), "{body}");
        assert!(lines.contains(&"Content-Length: 4"), "{body}");
        assert!(lines.contains(&"Connection: close"), "{body}");
        for gone in ["Proxy-", "X-Secret", "keep-alive", "evil"] {
            assert!(!body.contains(gone), "{gone} in {body}");
        }
        drop(p);
    }

    /// Runs [`relay`] between in-memory connections: the client's and the server's ends.
    fn relayed(
        sending: bool,
    ) -> (
        tokio::io::DuplexStream,
        tokio::io::DuplexStream,
        tokio::task::JoinHandle<()>,
    ) {
        // Small, so either side blocks unless the other is read.
        let (client, near_client) = tokio::io::duplex(64);
        let (server, near_server) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(async move {
            let client = tokio::io::split(near_client);
            relay(client, tokio::io::split(near_server), sending).await;
        });
        (client, server, task)
    }

    const LIMIT: Duration = Duration::from_secs(10);

    #[tokio::test]
    async fn an_answer_survives_a_server_that_stops_reading() {
        let answer = [
            b"HTTP/1.1 413 Too Large\r\n\r\n".to_vec(),
            vec![b'a'; 20_000],
        ]
        .concat();
        for sending in [true, false] {
            let (mut client, mut server, task) = relayed(sending);
            // The answer is waiting and every write to the server fails.
            server.write_all(&answer).await.unwrap();
            drop(server);
            // A client that sends its whole body before it reads.
            let got = tokio::time::timeout(LIMIT, async {
                client.write_all(&[b'x'; 50_000]).await.unwrap();
                let mut got = Vec::new();
                client.read_to_end(&mut got).await.unwrap();
                got
            });
            let got = got.await.expect("the relay hung");
            assert!(got == answer, "sending {sending}: {} bytes", got.len());
            drop(client);
            tokio::time::timeout(LIMIT, task).await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn either_side_can_end_first() {
        // The server's end of file doesn't stop the client's bytes, nor the other way round.
        let (mut client, mut server, task) = relayed(true);
        server.write_all(b"bye").await.unwrap();
        server.shutdown().await.unwrap();
        let mut got = Vec::new();
        client.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"bye");
        client.write_all(b"more").await.unwrap();
        client.shutdown().await.unwrap();
        let mut got = Vec::new();
        server.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"more");
        tokio::time::timeout(LIMIT, task).await.unwrap().unwrap();

        let (mut client, mut server, task) = relayed(true);
        client.write_all(b"ask").await.unwrap();
        client.shutdown().await.unwrap();
        let mut got = Vec::new();
        server.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"ask");
        server.write_all(b"answer").await.unwrap();
        drop(server);
        let mut got = Vec::new();
        client.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"answer");
        tokio::time::timeout(LIMIT, task).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_client_that_leaves_ends_the_relay() {
        let (client, mut server, task) = relayed(true);
        drop(client);
        let mut got = Vec::new();
        server.read_to_end(&mut got).await.unwrap();
        let _ = server.write_all(b"anyone?").await;
        tokio::time::timeout(LIMIT, task)
            .await
            .expect("the relay outlived its client")
            .unwrap();
    }

    #[tokio::test]
    async fn refusals_are_403s_with_a_reason_and_reported() {
        let echo = origin(false).await;
        let (p, _) = proxy(TableGate::new(vec![
            ("allowed.test", Ok(())),
            ("private.test", Ok(())),
            ("mixed.test", Ok(())),
            ("nowhere.test", Ok(())),
            ("blocked.test", Err(Refusal::Blocked)),
            ("127.0.0.1", Ok(())),
        ]))
        .await;
        let (status, body) = send(p.port(), b"CONNECT denied.test:443 HTTP/1.1\r\n\r\n").await;
        assert!(status.starts_with("HTTP/1.1 403 Forbidden"), "{status}");
        assert!(status.contains("X-Proxy-Error: not-allowed"), "{status}");
        assert!(
            body.contains("denied.test:443") && body.contains("isn't on the allowed domains"),
            "{body}"
        );

        let (status, _) = send(p.port(), b"GET http://blocked.test/ HTTP/1.1\r\n\r\n").await;
        assert!(status.contains("X-Proxy-Error: blocked"), "{status}");

        // Allowed by name, but every address is private.
        let (status, body) = send(p.port(), b"CONNECT private.test:443 HTTP/1.1\r\n\r\n").await;
        assert!(
            status.contains("403") && status.contains("private-address"),
            "{status}"
        );
        assert!(body.contains("private network"), "{body}");
        // An address literal is checked the same way, whatever the gate says.
        let (status, _) = send(p.port(), b"CONNECT 10.1.2.3:443 HTTP/1.1\r\n\r\n").await;
        assert!(status.contains("not-allowed"), "{status}");
        let proxy_public = Proxy::start_for(
            Callers::Anyone,
            Arc::new(TableGate::new(vec![("127.0.0.1", Ok(()))])),
            Arc::new(SystemUpstream),
        )
        .await
        .unwrap();
        let (status, _) = send(
            proxy_public.port(),
            format!("CONNECT 127.0.0.1:{echo} HTTP/1.1\r\n\r\n").as_bytes(),
        )
        .await;
        assert!(status.contains("local-port"), "{status}");
        let (status, _) = send(
            proxy_public.port(),
            format!("CONNECT [::ffff:127.0.0.1]:{echo} HTTP/1.1\r\n\r\n").as_bytes(),
        )
        .await;
        assert!(
            status.contains("local-port"),
            "IPv4-mapped loopback is loopback: {status}"
        );
        drop(proxy_public);

        // Only the permitted address of a mixed answer is used.
        let (status, _) = send(
            p.port(),
            format!("CONNECT mixed.test:{echo} HTTP/1.1\r\n\r\n").as_bytes(),
        )
        .await;
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        let (status, _) = send(p.port(), b"CONNECT nowhere.test:443 HTTP/1.1\r\n\r\n").await;
        assert!(
            status.starts_with("HTTP/1.1 502") && status.contains("unreachable"),
            "{status}"
        );

        let report = p.stop().await;
        let refused: Vec<String> = report
            .refused
            .iter()
            .map(|(t, r)| format!("{t} {}", r.code()))
            .collect();
        assert_eq!(
            refused,
            [
                "denied.test:443 not-allowed",
                "blocked.test:80 blocked",
                "private.test:443 private-address",
                "10.1.2.3:443 not-allowed",
                "nowhere.test:443 unreachable",
            ]
        );
    }

    /// This process isn't the proxy's command: dropped unread, unanswered and undecided.
    #[tokio::test]
    async fn other_programs_are_refused_before_their_request_is_read() {
        let gate = Arc::new(TableGate::new(vec![("allowed.test", Ok(()))]));
        let p = Proxy::start(gate.clone(), Arc::new(SystemUpstream))
            .await
            .unwrap();
        for request in [
            "CONNECT allowed.test:443 HTTP/1.1\r\n\r\n",
            "nonsense\r\n\r\n",
        ] {
            let mut s = TcpStream::connect(("127.0.0.1", p.port())).await.unwrap();
            // Either may fail: the connection can be reset already.
            let _ = s.write_all(request.as_bytes()).await;
            let mut out = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out))
                .await
                .expect("the connection stays open");
            assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
        }
        assert_eq!(gate.checks.load(Ordering::SeqCst), 0);
        assert_eq!(p.stop().await, Report::default());
    }

    #[tokio::test]
    async fn never_connects_to_itself_whatever_the_spelling() {
        /// Lets everything through, so only the proxy's own guard stands. (Windows sockets
        /// can't reach the mapped form at all; macOS ones can.)
        struct OpenGate;
        impl Gate for OpenGate {
            fn check<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, Result<(), Refusal>> {
                Box::pin(async { Ok(()) })
            }
            fn address(&self, _: SocketAddr) -> Result<(), Refusal> {
                Ok(())
            }
        }
        let echo = origin(false).await;
        let mapped: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
        let upstream = FakeUpstream(HashMap::from([
            ("self.test", vec![loopback()]),
            ("mapped-self.test", vec![mapped]),
        ]));
        let p = Proxy::start_for(Callers::Anyone, Arc::new(OpenGate), Arc::new(upstream))
            .await
            .unwrap();
        let (status, _) = send(
            p.port(),
            format!("CONNECT self.test:{echo} HTTP/1.1\r\n\r\n").as_bytes(),
        )
        .await;
        assert!(status.starts_with("HTTP/1.1 200"), "control: {status}");
        for host in ["self.test", "mapped-self.test"] {
            let (status, _) = send(
                p.port(),
                format!("CONNECT {host}:{} HTTP/1.1\r\n\r\n", p.port()).as_bytes(),
            )
            .await;
            assert!(status.contains("local-port"), "{host}: {status}");
        }
    }

    #[test]
    fn addresses_follow_their_kind_and_the_entries() {
        let rules = |list: &[&str]| -> Vec<DomainRule> {
            list.iter().map(|e| e.parse().unwrap()).collect()
        };
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        let allowed = rules(&["nas.lan.example", "192.168.1.0/24", "10.0.0.5:8080"]);
        let blocked = rules(&["8.8.4.4", "192.168.1.66:22"]);
        let check = |a: &str| address_rules(at(a), &blocked, &allowed);
        assert_eq!(check("8.8.8.8:443"), Ok(()));
        assert_eq!(check("8.8.4.4:8443"), Err(Refusal::Blocked));
        assert_eq!(
            check("192.168.1.7:5000"),
            Ok(()),
            "a range without ports opens every port"
        );
        assert_eq!(check("192.168.1.66:22"), Err(Refusal::Blocked));
        assert_eq!(check("192.168.1.66:443"), Ok(()));
        assert_eq!(check("10.0.0.5:8080"), Ok(()));
        assert_eq!(
            check("10.0.0.5:443"),
            Err(Refusal::PrivateAddress),
            "an entry with ports opens only those"
        );
        assert_eq!(check("10.0.0.6:443"), Err(Refusal::PrivateAddress));
        assert_eq!(check("[fd12::1]:443"), Err(Refusal::PrivateAddress));
        // A resolver may answer in IPv4-mapped form: the same entries apply.
        assert_eq!(check("[::ffff:8.8.4.4]:443"), Err(Refusal::Blocked));
        assert_eq!(check("[::ffff:192.168.1.66]:22"), Err(Refusal::Blocked));
        assert_eq!(check("[::ffff:192.168.1.7]:5000"), Ok(()));
        assert_eq!(check("[::ffff:10.0.0.5]:8080"), Ok(()));
        assert_eq!(check("[::ffff:10.0.0.5]:443"), Err(Refusal::PrivateAddress));
        assert_eq!(check("[::ffff:10.0.0.6]:443"), Err(Refusal::PrivateAddress));
        assert_eq!(
            check("[::ffff:169.254.169.254]:80"),
            Err(Refusal::ReservedAddress)
        );
        for never in ["0.0.0.0:80", "169.254.169.254:80", "100.100.100.200:80"] {
            assert_eq!(check(never), Err(Refusal::ReservedAddress), "{never}");
        }
        assert_eq!(check("127.0.0.1:80"), Err(Refusal::LocalPort));
        let local = rules(&["localhost:5432"]);
        assert_eq!(address_rules(at("127.0.0.1:5432"), &[], &local), Ok(()));
        assert_eq!(address_rules(at("[::1]:5432"), &[], &local), Ok(()));
        assert_eq!(
            address_rules(at("[::ffff:127.0.0.1]:5432"), &[], &local),
            Ok(())
        );
        assert_eq!(
            address_rules(at("[::ffff:127.0.0.1]:5432"), &local, &local),
            Err(Refusal::Blocked)
        );
        assert_eq!(
            address_rules(at("127.0.0.1:5433"), &[], &local),
            Err(Refusal::LocalPort)
        );
        assert_eq!(
            address_rules(at("127.0.0.1:5432"), &local, &local),
            Err(Refusal::Blocked)
        );
        let everything = rules(&[
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "100.64.0.0/10",
            "fc00::/7",
        ]);
        assert_eq!(
            address_rules(at("[fd00:ec2::254]:80"), &[], &everything),
            Err(Refusal::ReservedAddress)
        );
    }

    #[tokio::test]
    async fn malformed_requests_are_400s() {
        let (p, gate) = proxy(TableGate::new(vec![("allowed.test", Ok(()))])).await;
        for bad in [
            &b"GET / HTTP/1.1\r\nHost: allowed.test\r\n\r\n"[..],
            b"GET https://allowed.test/ HTTP/1.1\r\n\r\n",
            b"GET http://user@allowed.test/ HTTP/1.1\r\n\r\n",
            b"GET http://allowed.test/ HTTP/2\r\n\r\n",
            b"GET  http://allowed.test/ HTTP/1.1\r\n\r\n",
            b"GET http://allowed.test/ HTTP/1.1\nX: y\r\n\r\n",
            b"GET http://allowed.test/ HTTP/1.1\r\nX: a\rb\r\n\r\n",
            b"GET http://allowed.test/ HTTP/1.1\r\n folded\r\n\r\n",
            b"GET http://allowed.test/ HTTP/1.1\r\nX y: z\r\n\r\n",
            b"GET http://allowed.test/ HTTP/1.1\r\nX: \x01\r\n\r\n",
            b"CONNECT allowed.test HTTP/1.1\r\n\r\n",
            b"CONNECT allowed.test:443:1 HTTP/1.1\r\n\r\n",
            b"G(T http://allowed.test/ HTTP/1.1\r\n\r\n",
        ] {
            let (status, _) = send(p.port(), bad).await;
            assert!(
                status.starts_with("HTTP/1.1 400"),
                "{}: {status}",
                String::from_utf8_lossy(bad)
            );
        }
        let huge = format!(
            "GET http://allowed.test/ HTTP/1.1\r\nX: {}\r\n\r\n",
            "a".repeat(MAX_HEAD)
        );
        let (status, _) = send(p.port(), huge.as_bytes()).await;
        assert!(status.starts_with("HTTP/1.1 431"), "{status}");
        // Nothing malformed ever reached the gate.
        assert_eq!(gate.checks.load(Ordering::SeqCst), 0);
        assert_eq!(p.stop().await.malformed, 14);
    }

    #[tokio::test]
    async fn a_target_is_decided_once_with_the_clock_paused() {
        let echo = origin(false).await;
        let mut gate = TableGate::new(vec![("allowed.test", Ok(()))]);
        gate.delay = Duration::from_millis(600);
        let (p, gate) = proxy(gate).await;
        let pause = p.pause();
        let port = p.port();
        let request = format!("CONNECT allowed.test:{echo} HTTP/1.1\r\n\r\n");
        let requests: Vec<_> = (0..4)
            .map(|_| {
                let request = request.clone();
                tokio::spawn(async move {
                    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                    s.write_all(request.as_bytes()).await.unwrap();
                    let mut line = String::new();
                    tokio::io::BufReader::new(&mut s)
                        .read_line(&mut line)
                        .await
                        .unwrap();
                    line
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(pause.paused().1, "the clock runs while a target is decided");
        for r in requests {
            assert!(r.await.unwrap().starts_with("HTTP/1.1 200"));
        }
        assert!(!pause.paused().1);
        assert_eq!(gate.checks.load(Ordering::SeqCst), 1);
        drop(p);
    }

    /// What an address does with a connection attempt; times in seconds.
    #[derive(Clone, Copy)]
    enum Answer {
        After(u64),
        Refused,
        Never,
        /// Never, and the app gets no time to run meanwhile, so its timeout fires late.
        Stalled(u64),
    }
    use Answer::{After, Never, Refused, Stalled};

    /// Runs [`connect_first`] on a paused clock: the index of the address connected to, when
    /// each was tried, and how long it took, in seconds.
    async fn connected(answers: &[Answer]) -> (Option<usize>, Vec<u64>, u64) {
        let addresses: Vec<SocketAddr> = (0..answers.len())
            .map(|i| SocketAddr::new(loopback(), i as u16))
            .collect();
        let start = Instant::now();
        // Whole seconds, but for the timers' milliseconds.
        let elapsed = || {
            let elapsed = start.elapsed();
            assert!(elapsed.subsec_millis() < 50, "{elapsed:?}");
            elapsed.as_secs()
        };
        let tried = Mutex::new(Vec::new());
        let won = connect_first(&addresses, |address| {
            tried.lock().unwrap().push(elapsed());
            let index = usize::from(address.port());
            async move {
                match answers[index] {
                    After(secs) => tokio::time::sleep(Duration::from_secs(secs)).await,
                    Refused => return Err(io::ErrorKind::ConnectionRefused.into()),
                    Never => std::future::pending().await,
                    Stalled(secs) => {
                        tokio::time::advance(Duration::from_secs(secs)).await;
                        std::future::pending().await
                    }
                }
                Ok(index)
            }
        })
        .await;
        (won, tried.into_inner().unwrap(), elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn unresponsive_addresses_share_one_deadline() {
        // Every address up to the limit gets a turn, and the turns end by the deadline.
        for (count, tried) in [
            (2, vec![0, 10]),
            (3, vec![0, 10, 18]),
            (4, vec![0, 10, 16, 18]),
            (6, vec![0, 10, 16, 18]),
        ] {
            assert_eq!(connected(&vec![Never; count]).await, (None, tried, 20));
        }
        // One address alone still has only its own timeout.
        assert_eq!(connected(&[Never]).await, (None, vec![0], 10));
        assert_eq!(connected(&[]).await, (None, vec![], 0));
    }

    #[tokio::test(start_paused = true)]
    async fn no_address_is_tried_after_the_deadline() {
        assert_eq!(
            connected(&[Stalled(25), After(0), After(0), After(0)]).await,
            (None, vec![0], 25)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn slow_and_late_addresses_are_still_reached() {
        // A slow first address keeps its whole timeout, however many follow.
        assert_eq!(
            connected(&[After(9), Never, Never, Never]).await,
            (Some(0), vec![0], 9)
        );
        // The last one is reached behind unresponsive ones (IPv6 leading nowhere, say).
        assert_eq!(
            connected(&[Never, Never, Never, After(1)]).await,
            (Some(3), vec![0, 10, 16, 18], 19)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn time_a_refused_address_leaves_goes_to_the_next() {
        // Second of four: 6 seconds if the first had used its time, 10 as it didn't.
        assert_eq!(
            connected(&[Refused, After(9), Never, Never]).await,
            (Some(1), vec![0, 0], 9)
        );
        assert_eq!(connected(&[Refused; 4]).await, (None, vec![0; 4], 0));
    }
}
