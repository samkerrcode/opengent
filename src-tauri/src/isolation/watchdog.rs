//! Hang detection for the app page while a canvas runs (#177).
//!
//! On macOS a canvas frame shares the app page's web content process, so a canvas that never
//! yields (`for (;;) {}`) freezes the app page with it, and WebKit never ends a busy process
//! on its own. While a canvas runs, the host pings the page (a trivial script evaluation,
//! answered only when the page's main thread is free) about once a second. When no ping has
//! been answered within [`SLOW_ANSWER`] for [`HANG_AFTER`], the page counts as hung and the
//! host ends its web content process; the crash path then reloads the page with every canvas
//! stopped.
//!
//! [`Liveness`] is the decision alone, with no clock or webview, so it can be tested.

use std::time::{Duration, Instant};

/// How often the watchdog looks at the page (and sends a ping if none is out).
pub const TICK: Duration = Duration::from_millis(500);
/// An answer slower than this counts as the page not answering. A page that is merely busy
/// (a long render, a slow machine) still answers well within it between tasks.
pub const SLOW_ANSWER: Duration = Duration::from_secs(1);
/// How long the page may go without a prompt answer before it counts as hung. Generous, so a
/// page that is only slow for a while is never killed.
pub const HANG_AFTER: Duration = Duration::from_secs(10);

/// What the watchdog does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Nothing to do this tick.
    Wait,
    /// Send ping `seq` (then report it with [`Liveness::sent`]).
    Ping(u64),
    /// The page is hung: end its web content process.
    Kill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ping {
    /// No ping out.
    Idle,
    /// Handed to the main thread, not sent to the page yet. Time spent here isn't the page's
    /// fault (the app's own main thread is busy), so it never counts.
    Queued(u64),
    /// Sent to the page at the given time.
    Sent(u64, Instant),
}

/// Whether the app page answers, judged from ping round trips.
#[derive(Debug)]
pub struct Liveness {
    ping: Ping,
    next_seq: u64,
    /// When the current run of slow (or missing) answers started: the send time of its first
    /// ping. `None` while the page answers promptly.
    stalled_since: Option<Instant>,
}

impl Default for Liveness {
    fn default() -> Self {
        Self {
            ping: Ping::Idle,
            next_seq: 1,
            stalled_since: None,
        }
    }
}

impl Liveness {
    /// Decides the next step at `now`. `active`: whether a canvas is running; the page is
    /// only watched then, and everything is forgotten while none runs.
    pub fn tick(&mut self, now: Instant, active: bool) -> Action {
        if !active {
            self.ping = Ping::Idle;
            self.stalled_since = None;
            return Action::Wait;
        }
        match self.ping {
            Ping::Idle => {
                let seq = self.next_seq;
                self.next_seq += 1;
                self.ping = Ping::Queued(seq);
                Action::Ping(seq)
            }
            Ping::Queued(_) => Action::Wait,
            Ping::Sent(_, at) => {
                if now.saturating_duration_since(at) >= SLOW_ANSWER {
                    self.stalled_since.get_or_insert(at);
                }
                match self.stalled_since {
                    Some(since) if now.saturating_duration_since(since) >= HANG_AFTER => {
                        // Start over: the next page (after the reload) gets a fresh judgement.
                        self.ping = Ping::Idle;
                        self.stalled_since = None;
                        Action::Kill
                    }
                    _ => Action::Wait,
                }
            }
        }
    }

    /// Ping `seq` was handed to the page at `now`. Ignored if it is no longer the one out.
    pub fn sent(&mut self, seq: u64, now: Instant) {
        if self.ping == Ping::Queued(seq) {
            self.ping = Ping::Sent(seq, now);
        }
    }

    /// Ping `seq` could not be sent (no webview to send it to). Ignored if stale.
    pub fn not_sent(&mut self, seq: u64) {
        if self.ping == Ping::Queued(seq) {
            self.ping = Ping::Idle;
        }
    }

    /// The page answered ping `seq` at `now` (an error counts: the page answered). A stale
    /// answer, from before a reset or a kill, is ignored.
    pub fn answered(&mut self, seq: u64, now: Instant) {
        let Ping::Sent(current, at) = self.ping else {
            return;
        };
        if current != seq {
            return;
        }
        self.ping = Ping::Idle;
        if now.saturating_duration_since(at) < SLOW_ANSWER {
            self.stalled_since = None;
        } else {
            self.stalled_since.get_or_insert(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// Drives `liveness` like the watchdog thread: one tick every [`TICK`] from `start` for
    /// `ticks` ticks, sending each ping at once and answering it after `latency(seq)` (never
    /// for `None`). Returns the tick time of the first kill.
    fn drive(
        liveness: &mut Liveness,
        start: Instant,
        ticks: u32,
        latency: impl Fn(u64) -> Option<Duration>,
    ) -> Option<Duration> {
        let mut pending: Vec<(u64, Instant)> = Vec::new();
        for i in 0..ticks {
            let now = start + TICK * i;
            pending.retain(|&(seq, due)| {
                if due <= now {
                    liveness.answered(seq, due);
                    false
                } else {
                    true
                }
            });
            match liveness.tick(now, true) {
                Action::Ping(seq) => {
                    liveness.sent(seq, now);
                    if let Some(after) = latency(seq) {
                        pending.push((seq, now + after));
                    }
                }
                Action::Kill => return Some(now - start),
                Action::Wait => {}
            }
        }
        None
    }

    #[test]
    fn a_responsive_page_is_never_killed() {
        let mut liveness = Liveness::default();
        let start = Instant::now();
        assert_eq!(drive(&mut liveness, start, 2000, |_| Some(MS(5))), None);
    }

    #[test]
    fn a_page_that_stops_answering_is_killed_after_hang_after() {
        let mut liveness = Liveness::default();
        let start = Instant::now();
        // Answers the first three pings, then nothing.
        let killed =
            drive(&mut liveness, start, 100, |seq| (seq <= 3).then_some(MS(5))).expect("killed");
        // The fourth ping goes out at 1.5 s; the kill comes HANG_AFTER after it.
        assert_eq!(killed, HANG_AFTER + MS(1500));
    }

    #[test]
    fn a_page_that_yields_only_now_and_then_is_still_killed() {
        // A canvas that blocks for 3 s at a time and yields briefly: every ping is answered,
        // but late, so the app stays unusable. That counts as hung.
        let mut liveness = Liveness::default();
        let start = Instant::now();
        let killed = drive(&mut liveness, start, 100, |_| Some(Duration::from_secs(3)));
        assert!(killed.is_some_and(|k| k <= HANG_AFTER + Duration::from_secs(4)));
    }

    #[test]
    fn slow_stretches_shorter_than_hang_after_are_forgiven() {
        // Slow for a few seconds (a long render), then prompt again, over and over.
        let mut liveness = Liveness::default();
        let start = Instant::now();
        let latency = |seq: u64| {
            Some(if seq.is_multiple_of(10) {
                Duration::from_secs(6)
            } else {
                MS(20)
            })
        };
        assert_eq!(drive(&mut liveness, start, 2000, latency), None);
    }

    #[test]
    fn time_spent_queued_on_the_apps_main_thread_never_counts() {
        let mut liveness = Liveness::default();
        let start = Instant::now();
        let Action::Ping(seq) = liveness.tick(start, true) else {
            panic!("expected a ping");
        };
        // The app's main thread doesn't get to the ping for a minute.
        let later = start + Duration::from_secs(60);
        assert_eq!(liveness.tick(later, true), Action::Wait);
        liveness.sent(seq, later);
        liveness.answered(seq, later + MS(5));
        assert!(matches!(
            liveness.tick(later + MS(500), true),
            Action::Ping(_)
        ));
    }

    #[test]
    fn nothing_is_watched_while_no_canvas_runs() {
        let mut liveness = Liveness::default();
        let start = Instant::now();
        let Action::Ping(seq) = liveness.tick(start, true) else {
            panic!("expected a ping");
        };
        liveness.sent(seq, start);
        // The canvas stops; the unanswered ping is forgotten.
        let later = start + Duration::from_secs(60);
        assert_eq!(liveness.tick(later, false), Action::Wait);
        // A stale answer changes nothing; a new canvas starts a fresh judgement.
        liveness.answered(seq, later);
        let Action::Ping(next) = liveness.tick(later, true) else {
            panic!("expected a fresh ping");
        };
        assert_ne!(next, seq);
        liveness.sent(next, later);
        assert_eq!(
            liveness.tick(later + Duration::from_secs(5), true),
            Action::Wait
        );
    }

    #[test]
    fn after_a_kill_the_judgement_starts_over() {
        let mut liveness = Liveness::default();
        let start = Instant::now();
        let killed = drive(&mut liveness, start, 100, |_| None).expect("killed");
        let after = start + killed;
        let Action::Ping(seq) = liveness.tick(after, true) else {
            panic!("expected a fresh ping");
        };
        liveness.sent(seq, after);
        assert_eq!(
            liveness.tick(after + Duration::from_secs(9), true),
            Action::Wait
        );
    }

    #[test]
    fn a_ping_that_could_not_be_sent_is_retried() {
        let mut liveness = Liveness::default();
        let now = Instant::now();
        let Action::Ping(seq) = liveness.tick(now, true) else {
            panic!("expected a ping");
        };
        liveness.not_sent(seq);
        assert!(matches!(liveness.tick(now, true), Action::Ping(s) if s != seq));
    }
}
