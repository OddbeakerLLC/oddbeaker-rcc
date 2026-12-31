//! Consent/visibility (M3): while a remote session is active, the agent shows
//! a visible indicator on the target machine (docs/SECURITY.md §Controls #3).
//!
//! `SessionTracker` counts authenticated connections (the transport reports
//! connect/disconnect via `SessionHooks`); a background thread drives the
//! platform indicator from it. Local pause/kill always wins: the indicator is
//! purely informational and the daemon can be stopped by the operator at any
//! time (Ctrl+C / service stop / kill).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Tracks how many authenticated remote sessions are currently active.
#[derive(Default)]
pub struct SessionTracker {
    active: AtomicUsize,
    /// Bumped on every change so the indicator thread can wait efficiently.
    generation: Mutex<u64>,
    changed: Condvar,
}

impl SessionTracker {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn session_started(&self) {
        self.active.fetch_add(1, Ordering::SeqCst);
        self.bump();
    }

    pub fn session_ended(&self) {
        // Saturating decrement: a stray disconnect must never wrap the count.
        let mut current = self.active.load(Ordering::SeqCst);
        loop {
            if current == 0 {
                return; // nothing to end; state unchanged, no bump
            }
            match self.active.compare_exchange_weak(
                current,
                current - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(now) => current = now,
            }
        }
        self.bump();
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst) > 0
    }

    /// Number of currently active authenticated sessions.
    pub fn count(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    /// Force the count to zero. Used when the server is stopped and its
    /// connection tasks are aborted: aborted tasks never run their
    /// `on_disconnect` hook, so the count must be cleared explicitly (the
    /// generation bump makes indicator loops re-assert the inactive state).
    pub fn reset(&self) {
        self.active.store(0, Ordering::SeqCst);
        self.bump();
    }

    /// Wait until the session state changes or `timeout` elapses; returns
    /// `(generation, is_active)` for the current state either way. The timeout
    /// makes the indicator loop re-assert its state periodically (self-healing
    /// if a platform indicator was externally destroyed).
    pub fn wait_changed(&self, seen_generation: u64, timeout: Duration) -> (u64, bool) {
        let guard = self.generation.lock().unwrap();
        let (guard, _timed_out) = self
            .changed
            .wait_timeout_while(guard, timeout, |g| *g == seen_generation)
            .unwrap();
        (*guard, self.is_active())
    }

    fn bump(&self) {
        let mut guard = self.generation.lock().unwrap();
        *guard += 1;
        self.changed.notify_all();
    }
}

/// A visible indicator on the target machine. `set_active(true)` shows the
/// indicator, `set_active(false)` hides it; both must be cheap and must never
/// panic (a broken indicator must not take down the daemon).
pub trait ConsentIndicator: Send + Sync {
    fn set_active(&self, active: bool);
}

/// Drive `indicator` from `tracker` until `stop` is set: re-assert the state
/// on every change and at least once per `POLL_INTERVAL` otherwise (self-healing
/// if a platform indicator was externally destroyed).
pub fn run_indicator_loop(
    tracker: Arc<SessionTracker>,
    indicator: Box<dyn ConsentIndicator>,
    stop: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut last: Option<bool> = None;
    let mut generation = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let (gen, active) = tracker.wait_changed(generation, POLL_INTERVAL);
        generation = gen;
        if last != Some(active) {
            indicator.set_active(active);
            last = Some(active);
        }
    }
}

/// How often the indicator loop re-asserts the current state.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Build the platform consent indicator, or `None` when the platform has no
/// display surface available (e.g. headless box, no X server) — the daemon
/// still runs, the missing indicator is reported at startup.
pub fn platform_indicator() -> Option<Box<dyn ConsentIndicator>> {
    #[cfg(target_os = "linux")]
    {
        match crate::consent::x11_indicator::X11Indicator::new() {
            Ok(indicator) => Some(Box::new(indicator)),
            Err(e) => {
                eprintln!("rcc-agent: no consent indicator available: {e}");
                None
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        match crate::consent::windows_indicator::WindowsIndicator::new() {
            Ok(indicator) => Some(Box::new(indicator)),
            Err(e) => {
                eprintln!("rcc-agent: no consent indicator available: {e}");
                None
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        // macOS: the status-item indicator is driven on the main thread by
        // `macos_indicator::run_main_loop` (AppKit is main-thread-only), not
        // through this background-thread factory. Other platforms: stub.
        None
    }
}

#[cfg(target_os = "linux")]
pub mod x11_indicator;

#[cfg(target_os = "windows")]
pub mod windows_indicator;

#[cfg(target_os = "macos")]
pub mod macos_indicator;

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct RecordingIndicator {
        calls: Mutex<Vec<bool>>,
    }

    impl ConsentIndicator for RecordingIndicator {
        fn set_active(&self, active: bool) {
            self.calls.lock().unwrap().push(active);
        }
    }

    /// Shareable wrapper so the test thread can inspect what the driver recorded.
    #[derive(Default, Clone)]
    struct SharedRecorder(Arc<RecordingIndicator>);

    impl ConsentIndicator for SharedRecorder {
        fn set_active(&self, active: bool) {
            self.0.set_active(active);
        }
    }

    #[test]
    fn tracker_counts_sessions() {
        let tracker = SessionTracker::new();
        assert!(!tracker.is_active());
        tracker.session_started();
        tracker.session_started();
        assert!(tracker.is_active());
        tracker.session_ended();
        assert!(tracker.is_active());
        tracker.session_ended();
        assert!(!tracker.is_active());
        // Underflow-safe: extra ends must not corrupt the count.
        tracker.session_ended();
        assert!(!tracker.is_active());
    }

    #[test]
    fn wait_changed_returns_immediately_on_change() {
        let tracker = SessionTracker::new();
        let (gen0, active0) = tracker.wait_changed(0, Duration::from_millis(0));
        assert_eq!(gen0, 0);
        assert!(!active0);
        tracker.session_started();
        let (gen1, active1) = tracker.wait_changed(gen0, Duration::from_millis(0));
        assert!(gen1 > gen0);
        assert!(active1);
    }

    #[test]
    fn wait_changed_times_out_quietly() {
        let tracker = SessionTracker::new();
        let start = std::time::Instant::now();
        let (gen, active) = tracker.wait_changed(0, Duration::from_millis(50));
        assert_eq!(gen, 0);
        assert!(!active);
        assert!(start.elapsed() >= Duration::from_millis(40));
    }

    #[test]
    fn indicator_loop_shows_and_hides_on_changes() {
        let tracker = SessionTracker::new();
        let recorder = SharedRecorder::default();
        let recorder_for_check = recorder.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let driver_stop = Arc::clone(&stop);
        let driver_tracker = Arc::clone(&tracker);
        let driver = std::thread::spawn(move || {
            run_indicator_loop(driver_tracker, Box::new(recorder), driver_stop);
        });
        // Loop starts inactive: first re-assert happens within one poll interval.
        std::thread::sleep(POLL_INTERVAL + Duration::from_millis(150));
        tracker.session_started();
        std::thread::sleep(POLL_INTERVAL + Duration::from_millis(150));
        tracker.session_ended();
        std::thread::sleep(POLL_INTERVAL + Duration::from_millis(150));
        stop.store(true, Ordering::Relaxed);
        driver.join().unwrap();
        let calls = recorder_for_check.0.calls.lock().unwrap().clone();
        assert_eq!(calls.first(), Some(&false), "initial state asserted");
        assert!(calls.contains(&true), "activation shown: {calls:?}");
        assert_eq!(calls.last(), Some(&false), "deactivation shown: {calls:?}");
        // Consecutive states are deduplicated (no spam while idle).
        let trues = calls.iter().filter(|c| **c).count();
        assert_eq!(trues, 1, "no duplicate activations: {calls:?}");
    }
}
