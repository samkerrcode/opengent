//! A holder for one spare, made ahead of time in the background: how the next proxied
//! command's [`relay::Relay`](super::relay::Relay) is kept ready. Generic so that its
//! bookkeeping is tested without starting any.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Makes a spare; gives up with an error once the function it's passed returns true.
type Make<T> = fn(&dyn Fn() -> bool) -> Result<T, String>;

/// At most one spare, made and watched by at most one thread (the keeper), which discards it
/// when nobody has taken it within `idle`.
pub(super) struct Spare<T: 'static> {
    make: Make<T>,
    idle: Duration,
    state: Mutex<State<T>>,
    /// Signalled whenever `state` changes in a way somebody waits for.
    changed: Condvar,
}

struct State<T> {
    ready: Option<T>,
    keeper: Keeper,
    /// The process is ending: no more spares.
    closed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Keeper {
    /// No thread.
    Gone,
    /// Making a spare, or told to make the next one.
    Making,
    /// Waiting for the spare to be taken or to have idled too long.
    Watching,
}

impl<T: Send + 'static> Spare<T> {
    pub(super) const fn new(make: Make<T>, idle: Duration) -> Self {
        Self {
            make,
            idle,
            state: Mutex::new(State {
                ready: None,
                keeper: Keeper::Gone,
                closed: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The spare, if one is ready. It's the caller's alone.
    pub(super) fn take(&self) -> Option<T> {
        let taken = self.lock().ready.take();
        self.changed.notify_all();
        taken
    }

    /// Makes a spare in the background, unless one is ready or being made.
    pub(super) fn warm(&'static self) {
        let mut state = self.lock();
        if state.closed || state.ready.is_some() || state.keeper == Keeper::Making {
            return;
        }
        let gone = state.keeper == Keeper::Gone;
        state.keeper = Keeper::Making;
        self.changed.notify_all();
        if gone {
            // Under the lock, so nobody sees a keeper that didn't start.
            let started = std::thread::Builder::new()
                .name("command-relay-spare".into())
                .spawn(|| self.keep());
            if started.is_err() {
                state.keeper = Keeper::Gone;
            }
        }
    }

    /// The keeper thread.
    fn keep(&self) {
        loop {
            let begun = Instant::now();
            let made = (self.make)(&|| self.lock().closed);
            let mut state = self.lock();
            match made {
                Ok(spare) if !state.closed => state.ready = Some(spare),
                unusable => {
                    drop(state);
                    if let Err(e) = &unusable {
                        tracing::debug!(error = %e, "command sandbox: no spare relay");
                    }
                    // Gone before `close` stops waiting for this thread.
                    drop(unusable);
                    self.lock().keeper = Keeper::Gone;
                    self.changed.notify_all();
                    return;
                }
            }
            tracing::debug!(
                ms = begun.elapsed().as_millis(),
                "command sandbox: spare relay ready"
            );
            state.keeper = Keeper::Watching;
            self.changed.notify_all();
            let (mut state, _) = self
                .changed
                .wait_timeout_while(state, self.idle, |s| {
                    s.keeper == Keeper::Watching && s.ready.is_some()
                })
                .unwrap_or_else(PoisonError::into_inner);
            if state.keeper == Keeper::Making {
                continue;
            }
            let idle = state.ready.take();
            state.keeper = Keeper::Gone;
            drop(state);
            drop(idle);
            return;
        }
    }

    /// `f` of the spare, if one is ready; it stays the spare.
    #[cfg(test)]
    pub(super) fn peek<R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        self.lock().ready.as_ref().map(f)
    }

    /// Takes the spare out of use, waiting up to `wait` for one being made. It ends when the
    /// caller drops it.
    pub(super) fn discard(&self, wait: Duration) -> Option<T> {
        let (mut state, _) = self
            .changed
            .wait_timeout_while(self.lock(), wait, |s| s.keeper == Keeper::Making)
            .unwrap_or_else(PoisonError::into_inner);
        let spare = state.ready.take();
        drop(state);
        self.changed.notify_all();
        spare
    }

    /// Discards the spare, stops one being made (waiting up to `wait` for that) and makes no
    /// more.
    pub(super) fn close(&self, wait: Duration) {
        self.lock().closed = true;
        drop(self.discard(wait));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread::sleep;

    const LONG: Duration = Duration::from_secs(60);

    /// Numbered in the order made; counts its drop.
    struct Item {
        number: usize,
        dropped: &'static AtomicUsize,
    }

    impl Drop for Item {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A `Spare<Item>` with counters of its own; making one takes `$ms` milliseconds, or ends
    /// early when told to stop.
    macro_rules! spare {
        ($ms:expr, $idle:expr) => {{
            static MADE: AtomicUsize = AtomicUsize::new(0);
            static DROPPED: AtomicUsize = AtomicUsize::new(0);
            fn make(stop: &dyn Fn() -> bool) -> Result<Item, String> {
                let number = MADE.fetch_add(1, Ordering::SeqCst);
                let begun = Instant::now();
                while begun.elapsed() < Duration::from_millis($ms) {
                    if stop() {
                        return Err("stopped".into());
                    }
                    sleep(Duration::from_millis(1));
                }
                Ok(Item {
                    number,
                    dropped: &DROPPED,
                })
            }
            static SPARE: Spare<Item> = Spare::new(make, $idle);
            (&SPARE, &MADE, &DROPPED)
        }};
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + LONG;
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            sleep(Duration::from_millis(1));
        }
    }

    fn ready(spare: &Spare<Item>) -> bool {
        spare.peek(|_| ()).is_some()
    }

    #[test]
    fn many_callers_at_once_make_one_spare() {
        let (spare, made, dropped) = spare!(20, LONG);
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    // Past the moment the spare becomes ready.
                    for _ in 0..60 {
                        spare.warm();
                        sleep(Duration::from_millis(1));
                    }
                });
            }
        });
        wait_until("no spare", || ready(spare));
        assert_eq!(made.load(Ordering::SeqCst), 1);
        assert_eq!(dropped.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_taken_spare_is_never_handed_out_again_and_ends_its_watch() {
        let (spare, made, dropped) = spare!(0, LONG);
        assert!(spare.take().is_none(), "nothing asked for one");
        let mut numbers = Vec::new();
        for _ in 0..20 {
            spare.warm();
            wait_until("no spare", || ready(spare));
            let item = spare.take().unwrap();
            assert!(spare.take().is_none());
            numbers.push(item.number);
        }
        assert_eq!(numbers, (0..20).collect::<Vec<_>>());
        assert_eq!(made.load(Ordering::SeqCst), 20);
        assert_eq!(dropped.load(Ordering::SeqCst), 20, "only by their takers");
        // Long before `idle`: no thread sleeps on for a spare that's gone.
        wait_until("the keeper stayed", || spare.lock().keeper == Keeper::Gone);
    }

    #[test]
    fn an_idle_spare_is_discarded_and_another_can_follow() {
        let (spare, made, dropped) = spare!(0, Duration::from_millis(20));
        for n in 1..=2 {
            spare.warm();
            wait_until("kept", || dropped.load(Ordering::SeqCst) == n);
            assert!(spare.take().is_none());
            assert_eq!(made.load(Ordering::SeqCst), n);
        }
    }

    #[test]
    fn closing_discards_the_spare_and_makes_no_more() {
        let (spare, made, dropped) = spare!(0, LONG);
        spare.warm();
        wait_until("no spare", || ready(spare));
        spare.close(LONG);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        spare.warm();
        assert!(spare.lock().keeper != Keeper::Making);
        assert_eq!(made.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn closing_stops_a_spare_being_made() {
        let (spare, made, _) = spare!(60_000, LONG);
        spare.warm();
        wait_until("not started", || made.load(Ordering::SeqCst) == 1);
        let begun = Instant::now();
        spare.close(LONG);
        assert!(begun.elapsed() < LONG / 2, "it was waited for");
        assert!(!ready(spare));
        assert!(spare.lock().keeper == Keeper::Gone);
    }
}
