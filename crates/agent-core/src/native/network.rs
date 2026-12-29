//! What a run's commands may reach on the network. Each sandboxed command gets its own
//! proxy (`crate::sandbox::proxy`), whose gate is a [`CommandGate`]: Settings' blocked and
//! allowed domains and the chat's or agent's own list, as they were when the command
//! started, plus the user's answers in this run ([`RunNetwork`]). In `Ask` mode a domain no
//! rule covers is put to the user while the command waits (its timeout paused): allowed for
//! the rest of the run, saved to the chat's or agent's list, or denied for the rest of the
//! run. A run nobody watches never asks: it gets only what the rules allow.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

use crate::agent::{Question, RunAsks};
use crate::domain::ApprovalDecision;
use crate::mcp::PermissionScope;
use std::net::Ipv4Addr;

use crate::sandbox::network::{
    is_local_host, normalize_domains, parse_rules, DomainRule, Host, Target, MAX_DOMAINS,
};
use crate::sandbox::proxy::{address_rules, BoxFuture, Gate, Refusal};
use crate::settings::{CommandNetwork, NativeToolsSettings, SettingsStore};
use crate::storage::Db;
use crate::{Error, Result};

use super::host::NetworkBrief;
use super::{load_config, store_config};

/// Questions one command may put to the user; past this, unlisted domains are refused
/// without asking (a command fetching from many hosts would otherwise flood the chat).
pub const MAX_ASKS_PER_COMMAND: usize = 8;

/// A run's network state, shared by all its commands.
pub(crate) struct RunNetwork {
    settings: Arc<SettingsStore>,
    db: Db,
    scope: PermissionScope,
    asks: RunAsks,
    /// The scope's allowed domains when the run started (for the run state; each
    /// command reads the list anew).
    start_domains: Vec<String>,
    /// The user's answers in this run.
    answered: Mutex<Answers>,
}

/// What a question about a rule came to; `None` while it's open.
type Outcome = Option<Result<(), Refusal>>;

#[derive(Default)]
struct Answers {
    allowed: Vec<DomainRule>,
    denied: Vec<DomainRule>,
    /// Questions open now, by the rule an answer would cover ([`DomainRule::exact`]): a
    /// request an open question covers (the same host on the other default port, or from
    /// another command) waits for its answer instead of asking again.
    pending: Vec<(DomainRule, watch::Receiver<Outcome>)>,
}

impl Answers {
    /// `Some` when an answer in this run decides `target`. A denial wins.
    fn decided(&self, target: &Target) -> Option<Result<(), Refusal>> {
        if self.denied.iter().any(|r| r.matches(target)) {
            return Some(Err(Refusal::UserDenied));
        }
        if self.allowed.iter().any(|r| r.matches(target)) {
            return Some(Ok(()));
        }
        None
    }
}

/// An open question this gate asked. Dropped unanswered (the request went away), it closes
/// and whoever waited on it looks again.
struct Asking<'a> {
    answers: &'a Mutex<Answers>,
    tx: watch::Sender<Outcome>,
}

impl Asking<'_> {
    /// Records `answer` (rule, allowed) and closes the question with `outcome`, in one step,
    /// so no request sees neither.
    fn finish(self, answer: Option<(DomainRule, bool)>, outcome: Result<(), Refusal>) {
        {
            let mut answers = self.answers.lock().expect("answers lock");
            match answer {
                Some((rule, true)) => answers.allowed.push(rule),
                Some((rule, false)) => answers.denied.push(rule),
                None => {}
            }
            self.remove(&mut answers);
        }
        self.tx.send_replace(Some(outcome));
    }

    fn remove(&self, answers: &mut Answers) {
        let this = self.tx.subscribe();
        answers.pending.retain(|(_, rx)| !rx.same_channel(&this));
    }
}

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        // Already gone after `finish`; a poisoned lock has no one left to wait.
        if let Ok(mut answers) = self.answers.lock() {
            self.remove(&mut answers);
        }
    }
}

enum Turn<'a> {
    Ask(Asking<'a>),
    Wait(watch::Receiver<Outcome>),
}

impl RunNetwork {
    /// `domains`: the scope's allowed domains as loaded at run start.
    pub fn new(
        settings: Arc<SettingsStore>,
        db: Db,
        scope: PermissionScope,
        asks: RunAsks,
        domains: Vec<String>,
    ) -> Self {
        Self {
            settings,
            db,
            scope,
            asks,
            start_domains: domains,
            answered: Mutex::default(),
        }
    }

    /// What the model is told about the network, from `settings` and the scope's list
    /// at run start; `None` when it's off.
    pub fn brief(&self, settings: &NativeToolsSettings) -> Option<NetworkBrief> {
        if settings.network == CommandNetwork::Off {
            return None;
        }
        // Lists are kept in the order they were added to. Only the first few are shown to the
        // model, and one just allowed should be among them.
        let blocked = parse_rules(&settings.blocked_domains);
        let mut allowed: Vec<String> = Vec::new();
        let own = self.start_domains.iter().rev();
        for d in own.chain(settings.allowed_domains.iter().rev()) {
            // As the gate has it: blocked entries win, and one it can't read opens nothing.
            let opens = d
                .parse::<DomainRule>()
                .is_ok_and(|rule| !blocked.iter().any(|b| rule.is_blocked_by(b)));
            if opens && !allowed.contains(d) {
                allowed.push(d.clone());
            }
        }
        Some(NetworkBrief {
            allowed,
            asks: settings.network == CommandNetwork::Ask && self.asks.can_ask(),
        })
    }

    /// The gate for one command, or `None` when commands get no network (`Off`). Reads
    /// Settings and the scope's list now; call it on a blocking thread.
    pub fn command_gate(self: &Arc<Self>) -> Option<CommandGate> {
        let settings = self.settings.get().native_tools;
        if settings.network == CommandNetwork::Off {
            return None;
        }
        let scope = self.scope;
        let own = self
            .db
            .call_blocking(move |c| Ok(load_config(c, scope)?.domains))
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "a chat's or agent's allowed domains couldn't be read");
                Vec::new()
            });
        let mut allowed = parse_rules(&settings.allowed_domains);
        allowed.extend(parse_rules(&own));
        Some(CommandGate {
            run: self.clone(),
            ask: settings.network == CommandNetwork::Ask && self.asks.can_ask(),
            blocked: parse_rules(&settings.blocked_domains),
            allowed,
            asked: AtomicUsize::new(0),
        })
    }

    /// Saves `rule` to the scope's list. A full list leaves it allowed for this run only.
    async fn save(&self, rule: &DomainRule) {
        let (scope, entry) = (self.scope, rule.to_string());
        let saved = self
            .db
            .call(move |c| add_domain(c, scope, &entry).map(|_| ()))
            .await;
        if let Err(e) = saved {
            tracing::warn!(error = %e, "an allowed domain couldn't be saved");
        }
    }
}

/// One command's gate.
pub(crate) struct CommandGate {
    run: Arc<RunNetwork>,
    /// Domains no rule covers are put to the user.
    ask: bool,
    blocked: Vec<DomainRule>,
    /// Settings' and the scope's.
    allowed: Vec<DomainRule>,
    asked: AtomicUsize,
}

/// Most ports on this computer one command may connect to directly.
pub const MAX_DIRECT_PORTS: usize = 256;

impl CommandGate {
    /// The ports on this computer the lists open, which the sandbox lets the command connect
    /// to directly (database clients don't use a proxy): the allowed `localhost` entries'
    /// ports, less blocked ones, at most [`MAX_DIRECT_PORTS`].
    pub fn local_ports(&self) -> Vec<u16> {
        let mut ports: Vec<u16> = self
            .allowed
            .iter()
            .filter_map(DomainRule::local_ports)
            .flat_map(|p| p.ranges().iter().flat_map(|&(lo, hi)| lo..=hi))
            .filter(|&port| {
                let target = Target {
                    host: Host::Name("localhost".into()),
                    port,
                };
                !self.blocked.iter().any(|r| r.blocks(&target))
            })
            .collect();
        ports.sort_unstable();
        ports.dedup();
        if ports.len() > MAX_DIRECT_PORTS {
            tracing::warn!(
                count = ports.len(),
                "too many local ports allowed; the rest go only through the proxy"
            );
            ports.truncate(MAX_DIRECT_PORTS);
        }
        ports
    }

    /// `Some` when the lists decide `target` (answers in the run are in [`Answers`]).
    fn decided(&self, target: &Target) -> Option<Result<(), Refusal>> {
        if self.blocked.iter().any(|r| r.blocks(target)) {
            return Some(Err(Refusal::Blocked));
        }
        // An address no rule can open (reserved, private and not listed, or a port on this
        // computer not listed) is refused before anyone is asked: those are opened only in
        // the lists, never by an answer.
        let address = match target.host {
            Host::Ip(ip) => Some(ip),
            ref host if is_local_host(host) => Some(Ipv4Addr::LOCALHOST.into()),
            Host::Name(_) => None,
        };
        if let Some(ip) = address {
            if let Err(refusal) = self.address(std::net::SocketAddr::new(ip, target.port)) {
                return Some(Err(refusal));
            }
        }
        if self.allowed.iter().any(|r| r.matches(target)) {
            return Some(Ok(()));
        }
        None
    }

    async fn decide(&self, target: &Target) -> Result<(), Refusal> {
        if let Some(decided) = self.decided(target) {
            return decided;
        }
        loop {
            let turn = {
                let mut answers = self.run.answered.lock().expect("answers lock");
                if let Some(decided) = answers.decided(target) {
                    return decided;
                }
                if !self.ask {
                    return Err(Refusal::NotAllowed);
                }
                match answers.pending.iter().find(|(r, _)| r.matches(target)) {
                    Some((_, rx)) => Turn::Wait(rx.clone()),
                    None => {
                        if self.asked.fetch_add(1, Ordering::Relaxed) >= MAX_ASKS_PER_COMMAND {
                            return Err(Refusal::TooMany);
                        }
                        let (tx, rx) = watch::channel(None);
                        answers.pending.push((DomainRule::exact(target), rx));
                        Turn::Ask(Asking {
                            answers: &self.run.answered,
                            tx,
                        })
                    }
                }
            };
            match turn {
                Turn::Ask(asking) => return self.ask_user(target, asking).await,
                Turn::Wait(mut rx) => {
                    let outcome = rx.wait_for(Option::is_some).await.ok().and_then(|o| *o);
                    match outcome {
                        // The user answered: that answer is this request's too.
                        Some(Ok(())) => return Ok(()),
                        Some(Err(Refusal::UserDenied)) => return Err(Refusal::UserDenied),
                        // It closed unanswered (timed out, or its command ended): look again,
                        // and ask if nothing else is.
                        _ => continue,
                    }
                }
            }
        }
    }

    /// Puts `target` to the user; `asking` is the open question other requests wait on.
    async fn ask_user(&self, target: &Target, asking: Asking<'_>) -> Result<(), Refusal> {
        let question = Question::Network {
            host: target.host.to_string(),
            port: target.port,
        };
        let Some(decision) = self.run.asks.ask(question).await else {
            asking.finish(None, Err(Refusal::NoAnswer));
            return Err(Refusal::NoAnswer);
        };
        // The answer covers the host on its default ports, or this one port.
        let rule = DomainRule::exact(target);
        match decision {
            ApprovalDecision::Deny => {
                asking.finish(Some((rule, false)), Err(Refusal::UserDenied));
                Err(Refusal::UserDenied)
            }
            ApprovalDecision::AllowOnce => {
                asking.finish(Some((rule, true)), Ok(()));
                Ok(())
            }
            ApprovalDecision::AlwaysAllow => {
                asking.finish(Some((rule.clone(), true)), Ok(()));
                self.run.save(&rule).await;
                Ok(())
            }
        }
    }
}

impl Gate for CommandGate {
    fn check<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<(), Refusal>> {
        Box::pin(self.decide(target))
    }

    /// Private addresses only where Settings' or the scope's list names them; answers given
    /// in the run never open one.
    fn address(&self, address: std::net::SocketAddr) -> Result<(), Refusal> {
        address_rules(address, &self.blocked, &self.allowed)
    }
}

/// A scope's allowed domains (an agent's, or a plain chat's).
pub fn domains(conn: &rusqlite::Connection, scope: PermissionScope) -> Result<Vec<String>> {
    Ok(load_config(conn, scope)?.domains)
}

/// Adds `entry`, in any spelling a user might paste, to a scope's allowed domains in its
/// canonical form; the scope's list after. Already there: unchanged.
pub fn add_domain(
    conn: &rusqlite::Connection,
    scope: PermissionScope,
    entry: &str,
) -> Result<Vec<String>> {
    let mut config = load_config(conn, scope)?;
    let mut next = config.domains.clone();
    next.push(entry.to_owned());
    let next = normalize_domains(&next).map_err(Error::InvalidInput)?;
    if next.len() > MAX_DOMAINS {
        return Err(Error::InvalidInput(format!(
            "a list holds at most {MAX_DOMAINS} domains"
        )));
    }
    if next != config.domains {
        config.domains = next;
        store_config(conn, scope, config.clone())?;
    }
    Ok(config.domains)
}

/// Removes `entry` (in its canonical form, as listed) from a scope's allowed domains; the
/// scope's list after.
pub fn remove_domain(
    conn: &rusqlite::Connection,
    scope: PermissionScope,
    entry: &str,
) -> Result<Vec<String>> {
    let mut config = load_config(conn, scope)?;
    let before = config.domains.len();
    config.domains.retain(|d| d != entry);
    if config.domains.len() != before {
        store_config(conn, scope, config.clone())?;
    }
    Ok(config.domains)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AskInbox;
    use crate::config::resolve_data_root;
    use crate::storage::chats as chats_repo;
    use serde_json::json;
    use std::path::PathBuf;

    struct Fixture {
        tmp: PathBuf,
        settings: Arc<SettingsStore>,
        db: Db,
        scope: PermissionScope,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.tmp);
        }
    }

    fn fixture(native: serde_json::Value) -> Fixture {
        let tmp = std::env::temp_dir().join(format!("opengent-net-{}", uuid::Uuid::new_v4()));
        let root = resolve_data_root(Some(&tmp)).unwrap();
        let settings = Arc::new(SettingsStore::load(&root).unwrap());
        settings.update(&json!({ "native_tools": native })).unwrap();
        let db = Db::in_memory().unwrap();
        let chat = db
            .call_blocking(|c| chats_repo::create_chat(c, "x"))
            .unwrap();
        Fixture {
            tmp,
            settings,
            db,
            scope: PermissionScope::Chat(chat.id),
        }
    }

    impl Fixture {
        fn run(&self, asks: RunAsks) -> Arc<RunNetwork> {
            Arc::new(RunNetwork::new(
                self.settings.clone(),
                self.db.clone(),
                self.scope,
                asks,
                Vec::new(),
            ))
        }

        fn add(&self, entry: &str) -> Vec<String> {
            let (scope, entry) = (self.scope, entry.to_owned());
            self.db
                .call_blocking(move |c| add_domain(c, scope, &entry))
                .unwrap()
        }

        fn listed(&self) -> Vec<String> {
            let scope = self.scope;
            self.db.call_blocking(move |c| domains(c, scope)).unwrap()
        }
    }

    fn target(s: &str) -> Target {
        Target::parse_authority(s, None).unwrap()
    }

    /// How many questions `answer` answered, once every asker is gone.
    async fn asked(answering: tokio::task::JoinHandle<usize>) -> usize {
        tokio::time::timeout(std::time::Duration::from_secs(10), answering)
            .await
            .expect("a run's asks are still alive")
            .unwrap()
    }

    /// Answers each question by its host's first label; counts them.
    fn answer(mut inbox: AskInbox) -> tokio::task::JoinHandle<usize> {
        tokio::spawn(async move {
            let mut asked = 0;
            while let Some(ask) = inbox.0.recv().await {
                asked += 1;
                let Question::Network { host, .. } = &ask.question;
                let decision = match host.split('.').next().unwrap() {
                    "once" => ApprovalDecision::AllowOnce,
                    "always" => ApprovalDecision::AlwaysAllow,
                    "silent" => continue,
                    _ => ApprovalDecision::Deny,
                };
                let _ = ask.reply.send(decision);
            }
            asked
        })
    }

    #[tokio::test]
    async fn rules_decide_blocked_first_then_allowed() {
        let f = fixture(json!({
            "network": "allowed",
            "allowed_domains": ["*.example.com", "plain.test"],
            "blocked_domains": ["bad.example.com"]
        }));
        f.add("https://Own.test/path");
        assert_eq!(f.listed(), ["own.test"]);
        let gate = f.run(RunAsks::unattended()).command_gate().unwrap();
        for (t, want) in [
            ("bad.example.com:443", Err(Refusal::Blocked)),
            ("api.example.com:443", Ok(())),
            ("example.com:443", Err(Refusal::NotAllowed)),
            ("plain.test:80", Ok(())),
            ("plain.test:8080", Err(Refusal::NotAllowed)),
            ("own.test:443", Ok(())),
            ("other.test:443", Err(Refusal::NotAllowed)),
        ] {
            assert_eq!(gate.check(&target(t)).await, want, "{t}");
        }
        // Off: no gate, no proxy.
        f.settings
            .update(&json!({ "native_tools": { "network": "off" } }))
            .unwrap();
        assert!(f.run(RunAsks::unattended()).command_gate().is_none());
    }

    /// What the model is told is open is, and the newest entries come first (#156).
    #[test]
    fn the_brief_leaves_out_what_is_blocked_and_puts_the_newest_first() {
        let f = fixture(json!({
            "network": "allowed",
            "allowed_domains": ["old.test", "*.example.com", "new.test"],
            "blocked_domains": ["gone.test", "bad.example.com"]
        }));
        for d in ["z.test", "gone.test", "old.test", "a.test"] {
            f.add(d);
        }
        let run = RunNetwork::new(
            f.settings.clone(),
            f.db.clone(),
            f.scope,
            RunAsks::unattended(),
            f.listed(),
        );
        let brief = run.brief(&f.settings.get().native_tools).unwrap();
        // `*.example.com` stays: the block closes only a part of it.
        assert_eq!(
            brief.allowed,
            ["a.test", "old.test", "z.test", "new.test", "*.example.com"]
        );
    }

    #[tokio::test]
    async fn private_addresses_need_an_address_entry_and_are_never_asked_about() {
        let f = fixture(json!({
            "network": "ask",
            "allowed_domains": ["nas.lan.example", "*.corp.example"],
            "blocked_domains": ["192.168.1.66", "evil.test"]
        }));
        f.add("192.168.1.0/24");
        let (asks, inbox) = RunAsks::interactive();
        let answering = answer(inbox);
        let gate = f.run(asks).command_gate().unwrap();
        let at = |s: &str| s.parse::<std::net::SocketAddr>().unwrap();
        // A listed range opens its addresses, for an allowed name or as a literal.
        assert_eq!(gate.address(at("192.168.1.20:5000")), Ok(()));
        assert_eq!(gate.check(&target("192.168.1.20:443")).await, Ok(()));
        // Not listed: refused without asking, also for a name allowed by a wildcard.
        assert_eq!(
            gate.address(at("10.0.0.7:443")),
            Err(Refusal::PrivateAddress)
        );
        assert_eq!(
            gate.check(&target("10.0.0.7:443")).await,
            Err(Refusal::PrivateAddress)
        );
        assert_eq!(
            gate.check(&target("169.254.169.254:80")).await,
            Err(Refusal::ReservedAddress)
        );
        // This computer: unlisted ports are refused without asking, by name or address.
        for t in ["127.0.0.1:443", "localhost:5432"] {
            assert_eq!(gate.check(&target(t)).await, Err(Refusal::LocalPort), "{t}");
        }
        // Blocked entries without a port block every port, addresses included.
        assert_eq!(
            gate.check(&target("evil.test:8443")).await,
            Err(Refusal::Blocked)
        );
        assert_eq!(gate.address(at("192.168.1.66:22")), Err(Refusal::Blocked));
        drop(gate);
        assert_eq!(asked(answering).await, 0);
    }

    #[tokio::test]
    async fn ports_on_an_address_entry_limit_what_it_opens() {
        let f = fixture(json!({
            "network": "ask",
            "allowed_domains": ["10.0.0.5:5432", "192.168.1.0/24:8080,9000-9010", "nas.lan.example"]
        }));
        // The chat's own entry adds its port to Settings'.
        f.add("10.0.0.5:6379");
        let (asks, inbox) = RunAsks::interactive();
        let answering = answer(inbox);
        let gate = f.run(asks).command_gate().unwrap();
        let private = Err(Refusal::PrivateAddress);
        for (t, want) in [
            ("10.0.0.5:5432", Ok(())),
            ("10.0.0.5:6379", Ok(())),
            ("10.0.0.5:22", private),
            ("10.0.0.5:443", private),
            ("192.168.1.20:8080", Ok(())),
            ("192.168.1.20:9005", Ok(())),
            ("192.168.1.20:443", private),
        ] {
            // Asked for as an address, and as what an allowed name resolved to.
            assert_eq!(gate.check(&target(t)).await, want, "{t}");
            assert_eq!(gate.address(t.parse().unwrap()), want, "{t}");
        }
        // The name is allowed on 443; the address it resolves to isn't.
        assert_eq!(gate.check(&target("nas.lan.example:443")).await, Ok(()));
        assert_eq!(gate.address("192.168.1.20:443".parse().unwrap()), private);
        // A port the entry leaves out is refused without a question: an answer couldn't
        // open it.
        drop(gate);
        assert_eq!(asked(answering).await, 0);
    }

    #[tokio::test]
    async fn allowed_entries_add_up_and_blocked_ones_win() {
        let f = fixture(json!({
            "network": "allowed",
            "allowed_domains": ["10.0.0.0/8"],
            "blocked_domains": ["10.0.0.5:22"]
        }));
        f.add("10.0.0.5:5432");
        let gate = f.run(RunAsks::unattended()).command_gate().unwrap();
        // The narrower entry adds its port and takes none of the range's away.
        for t in ["10.0.0.5:5432", "10.0.0.5:443"] {
            assert_eq!(gate.check(&target(t)).await, Ok(()), "{t}");
        }
        assert_eq!(gate.address("10.0.0.5:8080".parse().unwrap()), Ok(()));
        // Asked for as an address, the range still covers only 80 and 443.
        assert_eq!(
            gate.check(&target("10.0.0.6:5432")).await,
            Err(Refusal::NotAllowed)
        );
        let blocked = Err(Refusal::Blocked);
        assert_eq!(gate.check(&target("10.0.0.5:22")).await, blocked);
        assert_eq!(gate.address("10.0.0.5:22".parse().unwrap()), blocked);
    }

    #[tokio::test]
    async fn listed_local_ports_are_allowed_and_opened_in_the_sandbox() {
        let f = fixture(json!({
            "network": "allowed",
            "allowed_domains": ["localhost:5432,8000-8002"],
            "blocked_domains": ["localhost:8001"]
        }));
        f.add("127.0.0.1:6379");
        let gate = f.run(RunAsks::unattended()).command_gate().unwrap();
        for (t, want) in [
            ("localhost:5432", Ok(())),
            ("[::1]:6379", Ok(())),
            ("127.0.0.1:8000", Ok(())),
            ("localhost:8001", Err(Refusal::Blocked)),
            ("localhost:22", Err(Refusal::LocalPort)),
        ] {
            assert_eq!(gate.check(&target(t)).await, want, "{t}");
        }
        assert_eq!(gate.local_ports(), [5432, 6379, 8000, 8002]);
    }

    #[tokio::test]
    async fn answers_last_the_run_and_always_allow_is_saved() {
        let f = fixture(json!({ "network": "ask", "blocked_domains": ["blocked.test"] }));
        let (asks, inbox) = RunAsks::interactive();
        let answering = answer(inbox);
        let run = f.run(asks);
        let first = run.command_gate().unwrap();
        for (t, want) in [
            ("once.test:443", Ok(())),
            ("always.test:443", Ok(())),
            ("no.test:443", Err(Refusal::UserDenied)),
            ("blocked.test:443", Err(Refusal::Blocked)),
        ] {
            assert_eq!(first.check(&target(t)).await, want, "{t}");
        }
        assert_eq!(f.listed(), ["always.test"], "saved to the chat's list");

        // The next command in the run asks nothing again: answers cover the host's default
        // ports, not others.
        let gate = run.command_gate().unwrap();
        for (t, want) in [
            ("once.test:80", Ok(())),
            ("always.test:443", Ok(())),
            ("no.test:80", Err(Refusal::UserDenied)),
        ] {
            assert_eq!(gate.check(&target(t)).await, want, "{t}");
        }
        assert_eq!(gate.check(&target("once.test:8443")).await, Ok(()));

        // A new run remembers only what was saved.
        let next = f.run(RunAsks::unattended()).command_gate().unwrap();
        assert_eq!(next.check(&target("always.test:443")).await, Ok(()));
        assert_eq!(
            next.check(&target("once.test:443")).await,
            Err(Refusal::NotAllowed)
        );
        drop((run, first, gate));
        // once, always, no, then once:8443.
        assert_eq!(asked(answering).await, 4);
    }

    #[tokio::test]
    async fn concurrent_requests_one_answer_covers_share_one_question() {
        let f = fixture(json!({ "network": "ask" }));
        let (asks, inbox) = RunAsks::interactive();
        let answering = answer(inbox);
        let run = f.run(asks);
        let (first, second) = (run.command_gate().unwrap(), run.command_gate().unwrap());
        let (no80, no443, once80, once443) = (
            target("no.test:80"),
            target("no.test:443"),
            target("once.test:80"),
            target("once.test:443"),
        );

        // HTTP and HTTPS to one host, from one command and from another, while the first
        // question is open: one question per host, and its answer is everyone's.
        let got = tokio::join!(
            first.check(&no80),
            first.check(&no443),
            second.check(&no443),
            first.check(&once443),
            second.check(&once80),
        );
        let denied = Err(Refusal::UserDenied);
        assert_eq!(got, (denied, denied, denied, Ok(()), Ok(())));
        // Later requests are decided by those answers, on either port.
        assert_eq!(second.check(&no80).await, denied);
        assert_eq!(second.check(&once443).await, Ok(()));

        // A question that closes unanswered isn't the waiters' answer: they ask again.
        let (silent443, silent80) = (target("silent.test:443"), target("silent.test:80"));
        let got = tokio::join!(first.check(&silent443), second.check(&silent80));
        assert_eq!(got, (Err(Refusal::NoAnswer), Err(Refusal::NoAnswer)));

        // A request that gives up while asking frees its question for the next one.
        // (Polled once, so it asks, then dropped before the answering task runs.)
        let always = target("always.test:443");
        tokio::select! {
            biased;
            _ = first.check(&always) => panic!("answered before it gave up"),
            _ = std::future::ready(()) => {}
        }
        assert!(run.answered.lock().unwrap().pending.is_empty());
        assert_eq!(second.check(&target("always.test:80")).await, Ok(()));

        drop((run, first, second));
        // no, once, silent twice, always twice (the first one's reply was dropped).
        assert_eq!(asked(answering).await, 6);
    }

    #[tokio::test]
    async fn asking_has_limits() {
        // Allowed mode never asks, even with someone watching.
        let f = fixture(json!({ "network": "allowed" }));
        let (asks, inbox) = RunAsks::interactive();
        let gate = f.run(asks).command_gate().unwrap();
        assert_eq!(
            gate.check(&target("once.test:443")).await,
            Err(Refusal::NotAllowed)
        );
        drop(gate);
        assert_eq!(asked(answer(inbox)).await, 0);

        // Ask mode: an unanswered question is `NoAnswer`; past the cap, nothing is asked.
        let f = fixture(json!({ "network": "ask" }));
        let (asks, inbox) = RunAsks::interactive();
        let answering = answer(inbox);
        let run = f.run(asks);
        let first = run.command_gate().unwrap();
        assert_eq!(
            first.check(&target("silent.test:443")).await,
            Err(Refusal::NoAnswer)
        );
        for i in 1..MAX_ASKS_PER_COMMAND {
            assert_eq!(
                first.check(&target(&format!("no{i}.test:443"))).await,
                Err(Refusal::UserDenied)
            );
        }
        assert_eq!(
            first.check(&target("once.test:443")).await,
            Err(Refusal::TooMany)
        );
        // The cap is per command.
        let second = run.command_gate().unwrap();
        assert_eq!(second.check(&target("once.test:443")).await, Ok(()));
        drop((run, first, second));
        assert_eq!(asked(answering).await, MAX_ASKS_PER_COMMAND + 1);

        // Unattended runs in Ask mode get only the rules.
        let gate = f.run(RunAsks::unattended()).command_gate().unwrap();
        assert_eq!(
            gate.check(&target("once.test:443")).await,
            Err(Refusal::NotAllowed)
        );
    }

    #[test]
    fn scope_lists_are_canonical_and_bounded() {
        let f = fixture(json!({}));
        assert_eq!(f.add("Example.com"), ["example.com"]);
        assert_eq!(f.add("example.com."), ["example.com"], "already there");
        let (scope, db) = (f.scope, f.db.clone());
        let bad = db.call_blocking(move |c| add_domain(c, scope, "*"));
        assert!(matches!(bad, Err(Error::InvalidInput(_))));
        for i in 1..MAX_DOMAINS {
            f.add(&format!("d{i}.example.com"));
        }
        let full = db.call_blocking(move |c| add_domain(c, scope, "one-more.example.com"));
        assert!(matches!(full, Err(Error::InvalidInput(_))));
        let left = db
            .call_blocking(move |c| remove_domain(c, scope, "example.com"))
            .unwrap();
        assert_eq!(left.len(), MAX_DOMAINS - 1);
        assert!(!left.contains(&"example.com".to_owned()));
    }
}
