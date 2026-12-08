//! Canvas tokens: which `(chat, artifact)` each live token may load. A token is minted when
//! the user starts a canvas and lives as long as its frame: requesting the same URL again
//! (a canvas calling `location.reload()`, WebKit re-requesting it after its web content
//! process restarted) keeps working until the token is revoked (Stop, the card unmounting,
//! the chat being deleted, isolation revoked, the app page's renderer ending) or reaches
//! [`MAX_AGE`]. Tokens are in memory only, so none survives the app quitting, and a revoked
//! token never works again: tokens are random and never reissued.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use agent_core::domain::{ArtifactId, ChatId};
use uuid::Uuid;

use crate::isolation::Isolation;

/// Backstop on a token's life, for a frame nobody stopped: past it, the canvas can no longer
/// be reloaded (the running page is unaffected).
pub const MAX_AGE: Duration = Duration::from_secs(4 * 60 * 60);
/// Live tokens at once; minting another drops the oldest.
pub const MAX_LIVE: usize = 64;
/// Characters of a token: lowercase hex.
const TOKEN_LEN: usize = 64;

/// A capability to load one canvas. Not a secret in the `SecretStore` sense (it is
/// short-lived and in memory only), but it must never be logged, so `Debug` hides it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CanvasToken(String);

impl CanvasToken {
    /// 244 random bits from the OS generator (`uuid` draws v4 ids from `getrandom`).
    fn generate() -> Self {
        Self(format!(
            "{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        ))
    }

    /// A token as a URL or IPC argument carries it; `None` if it can't be one.
    pub fn parse(s: &str) -> Option<Self> {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        (s.len() == TOKEN_LEN && s.bytes().all(hex)).then(|| Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CanvasToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CanvasToken(<redacted>)")
    }
}

struct Grant {
    chat: ChatId,
    artifact: ArtifactId,
    minted: Instant,
}

impl Grant {
    fn live(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.minted) < MAX_AGE
    }
}

type Table = HashMap<CanvasToken, Grant>;

/// Managed state: the live tokens. Minting and every check happen under one lock together
/// with a look at the isolation status, so revoking isolation leaves no token usable.
#[derive(Clone)]
pub struct CanvasTokens {
    isolation: Isolation,
    table: Arc<Mutex<Table>>,
}

impl CanvasTokens {
    /// Tokens that work only while `isolation` is enforced, and are all dropped whenever it
    /// resets its frames.
    pub fn new(isolation: Isolation) -> Self {
        let table: Arc<Mutex<Table>> = Arc::default();
        let dropped = table.clone();
        isolation.on_frames_reset(move || lock(&dropped).clear());
        Self { isolation, table }
    }

    /// A new token for `artifact` in `chat`; `None` while isolation isn't enforced. The
    /// caller checks that the artifact is this chat's canvas.
    pub fn mint(&self, chat: ChatId, artifact: ArtifactId) -> Option<CanvasToken> {
        self.mint_at(chat, artifact, Instant::now())
    }

    fn mint_at(&self, chat: ChatId, artifact: ArtifactId, now: Instant) -> Option<CanvasToken> {
        let mut table = lock(&self.table);
        // Under the lock: a revoke publishes its status before its hook clears the table,
        // so a token minted here is either refused now or cleared by that hook.
        if !self.isolation.enforced() {
            return None;
        }
        table.retain(|_, g| g.live(now));
        if table.len() >= MAX_LIVE {
            let oldest = table
                .iter()
                .min_by_key(|(_, g)| g.minted)
                .map(|(t, _)| t.clone());
            if let Some(oldest) = oldest {
                table.remove(&oldest);
            }
        }
        let token = CanvasToken::generate();
        table.insert(
            token.clone(),
            Grant {
                chat,
                artifact,
                minted: now,
            },
        );
        Some(token)
    }

    /// Whether `token` is live, was minted for exactly this chat and artifact, and isolation
    /// is enforced right now (never waits for it).
    pub fn allows(&self, chat: ChatId, artifact: ArtifactId, token: &CanvasToken) -> bool {
        self.allows_at(chat, artifact, token, Instant::now())
    }

    fn allows_at(
        &self,
        chat: ChatId,
        artifact: ArtifactId,
        token: &CanvasToken,
        now: Instant,
    ) -> bool {
        let mut table = lock(&self.table);
        if !self.isolation.enforced() {
            return false;
        }
        match table.get(token) {
            Some(g) if !g.live(now) => {
                table.remove(token);
                false
            }
            Some(g) => g.chat == chat && g.artifact == artifact,
            None => false,
        }
    }

    /// Revokes one token (Stop, or the card unmounting). Returns whether it was live.
    pub fn revoke(&self, token: &CanvasToken) -> bool {
        lock(&self.table).remove(token).is_some()
    }

    /// Revokes every token of `chat` (the chat is being deleted). Returns how many.
    pub fn revoke_chat(&self, chat: ChatId) -> usize {
        let mut table = lock(&self.table);
        let before = table.len();
        table.retain(|_, g| g.chat != chat);
        before - table.len()
    }

    /// Whether a canvas may be running: some token hasn't been revoked. A token past
    /// [`MAX_AGE`] counts until it is pruned, since its frame may still run.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn any_granted(&self) -> bool {
        !lock(&self.table).is_empty()
    }

    #[cfg(test)]
    pub(super) fn live_count(&self) -> usize {
        lock(&self.table).len()
    }
}

fn lock(table: &Mutex<Table>) -> MutexGuard<'_, Table> {
    table.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Tokens over an isolation that is enforced (as after a passing startup check).
    pub fn enforced() -> (Isolation, CanvasTokens) {
        let isolation = Isolation::default();
        isolation.publish(Ok(()));
        let tokens = CanvasTokens::new(isolation.clone());
        (isolation, tokens)
    }

    #[test]
    fn tokens_are_random_hex_and_never_shown() {
        let (a, b) = (CanvasToken::generate(), CanvasToken::generate());
        assert_ne!(a, b);
        assert_eq!(a.as_str().len(), TOKEN_LEN);
        assert_eq!(CanvasToken::parse(a.as_str()), Some(a.clone()));
        assert_eq!(format!("{a:?}"), "CanvasToken(<redacted>)");
        for bad in [
            "",
            &a.as_str()[1..],
            &format!("{}0", a.as_str()),
            &a.as_str().to_uppercase(),
            &format!("{}/", &a.as_str()[1..]),
            &"g".repeat(TOKEN_LEN),
        ] {
            assert_eq!(CanvasToken::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_token_serves_only_its_chat_and_artifact_and_keeps_working() {
        let (_, tokens) = enforced();
        let (chat, artifact) = (ChatId::new(), ArtifactId::new());
        let token = tokens.mint(chat, artifact).unwrap();
        // Lasts as long as its frame: a reload asks again with the same token.
        for _ in 0..3 {
            assert!(tokens.allows(chat, artifact, &token));
        }
        assert!(
            !tokens.allows(ChatId::new(), artifact, &token),
            "wrong chat"
        );
        assert!(
            !tokens.allows(chat, ArtifactId::new(), &token),
            "wrong artifact"
        );
        let unknown = CanvasToken::generate();
        assert!(!tokens.allows(chat, artifact, &unknown));
        // A wrong guess doesn't spend the real token.
        assert!(tokens.allows(chat, artifact, &token));
    }

    #[test]
    fn a_revoked_token_never_works_again() {
        let (_, tokens) = enforced();
        let (chat, artifact) = (ChatId::new(), ArtifactId::new());
        let stopped = tokens.mint(chat, artifact).unwrap();
        let running = tokens.mint(chat, artifact).unwrap();
        assert!(tokens.revoke(&stopped), "Stop or unmount");
        assert!(!tokens.allows(chat, artifact, &stopped));
        assert!(!tokens.revoke(&stopped), "already gone");
        // Running the same canvas again mints a new token; the old one stays dead.
        let again = tokens.mint(chat, artifact).unwrap();
        assert_ne!(again, stopped);
        assert!(!tokens.allows(chat, artifact, &stopped));
        assert!(tokens.allows(chat, artifact, &running));
        assert!(tokens.allows(chat, artifact, &again));
    }

    #[test]
    fn deleting_a_chat_revokes_only_its_tokens() {
        let (_, tokens) = enforced();
        let (chat, other) = (ChatId::new(), ChatId::new());
        let (a, b) = (ArtifactId::new(), ArtifactId::new());
        let t1 = tokens.mint(chat, a).unwrap();
        let t2 = tokens.mint(chat, b).unwrap();
        let kept = tokens.mint(other, a).unwrap();
        assert_eq!(tokens.revoke_chat(chat), 2);
        assert!(!tokens.allows(chat, a, &t1));
        assert!(!tokens.allows(chat, b, &t2));
        assert!(tokens.allows(other, a, &kept));
    }

    #[test]
    fn tokens_expire_at_the_hard_cap() {
        let (_, tokens) = enforced();
        let (chat, artifact) = (ChatId::new(), ArtifactId::new());
        let start = Instant::now();
        let token = tokens.mint_at(chat, artifact, start).unwrap();
        let just_before = start + MAX_AGE - Duration::from_secs(1);
        assert!(tokens.allows_at(chat, artifact, &token, just_before));
        assert!(!tokens.allows_at(chat, artifact, &token, start + MAX_AGE));
        // Expired means gone, even if the clock reading were earlier again.
        assert!(!tokens.allows_at(chat, artifact, &token, just_before));
        assert_eq!(tokens.live_count(), 0);
    }

    #[test]
    fn minting_past_the_limit_drops_the_oldest_and_prunes_expired() {
        let (_, tokens) = enforced();
        let (chat, artifact) = (ChatId::new(), ArtifactId::new());
        let start = Instant::now();
        let at = |i: u64| start + Duration::from_secs(i);
        let minted: Vec<_> = (0..MAX_LIVE as u64)
            .map(|i| tokens.mint_at(chat, artifact, at(i)).unwrap())
            .collect();
        let newest = tokens.mint_at(chat, artifact, at(MAX_LIVE as u64)).unwrap();
        assert_eq!(tokens.live_count(), MAX_LIVE);
        assert!(!tokens.allows_at(chat, artifact, &minted[0], at(100)));
        assert!(tokens.allows_at(chat, artifact, &minted[1], at(100)));
        assert!(tokens.allows_at(chat, artifact, &newest, at(100)));
        // Long after, minting prunes everything that expired.
        let late = at(MAX_LIVE as u64) + MAX_AGE;
        tokens.mint_at(chat, artifact, late).unwrap();
        assert_eq!(tokens.live_count(), 1);
    }

    #[test]
    fn nothing_is_minted_or_served_without_enforced_isolation() {
        let (chat, artifact) = (ChatId::new(), ArtifactId::new());
        // Startup check unfinished: refuse rather than wait.
        let tokens = CanvasTokens::new(Isolation::default());
        assert!(tokens.mint(chat, artifact).is_none());
        // Unavailable.
        let isolation = Isolation::default();
        isolation.publish(Err("missing SPI".into()));
        let tokens = CanvasTokens::new(isolation);
        assert!(tokens.mint(chat, artifact).is_none());
    }

    #[test]
    fn revoking_isolation_drops_every_live_token() {
        let (isolation, tokens) = enforced();
        let (chat, artifact) = (ChatId::new(), ArtifactId::new());
        let token = tokens.mint(chat, artifact).unwrap();
        tokens.mint(ChatId::new(), ArtifactId::new()).unwrap();
        isolation.revoke("a frame could not be guarded".into());
        assert_eq!(tokens.live_count(), 0, "dropped, not just refused");
        assert!(!tokens.allows(chat, artifact, &token));
        assert!(tokens.mint(chat, artifact).is_none());
    }

    #[test]
    fn a_renderer_crash_drops_every_live_token_but_keeps_isolation() {
        let (isolation, tokens) = enforced();
        let (chat, artifact) = (ChatId::new(), ArtifactId::new());
        let token = tokens.mint(chat, artifact).unwrap();
        isolation.reset_frames();
        assert!(!tokens.allows(chat, artifact, &token));
        let fresh = tokens.mint(chat, artifact).unwrap();
        assert!(tokens.allows(chat, artifact, &fresh));
    }
}
