//! macOS consent indicator: an `NSStatusItem` in the menu bar, shown while a
//! remote session is active (docs/SECURITY.md §Controls #3).
//!
//! AppKit is main-thread-only, so this module does NOT use the generic
//! `run_indicator_loop` background thread: [`run_main_loop`] must be called on
//! the main thread (main.rs moves the server to a background thread on macOS).
//! The main run loop is pumped between state checks so AppKit can process the
//! status-item updates.
//!
//! Phase A: compile-gated by the macos-latest CI leg; runtime behavior
//! (item visibility, main-thread pumping cadence) is validated in Phase B.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSStatusBar, NSStatusItem};
use objc2_foundation::NSString;

use super::{SessionTracker, POLL_INTERVAL};

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: *mut c_void;
    fn CFRunLoopRunInMode(
        mode: *mut c_void,
        seconds: f64,
        return_after_source_handled: bool,
    ) -> i32;
}

/// Drive the menu-bar consent indicator from `tracker` until `stop` is set.
///
/// Must run on the main thread. On failure to create the indicator the daemon
/// keeps running (the server is on its own thread); the missing indicator is
/// reported on stderr, matching the other platforms' behavior.
pub fn run_main_loop(tracker: Arc<SessionTracker>, stop: Arc<AtomicBool>) {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("rcc-agent: WARNING: consent indicator unavailable (not on the main thread)");
        return;
    };
    // Initialize AppKit so the status item has an application context.
    let _app = NSApplication::sharedApplication(mtm);
    let bar = NSStatusBar::systemStatusBar();
    let item: Retained<NSStatusItem> = bar.statusItemWithLength(24.0);
    let Some(button) = item.button(mtm) else {
        eprintln!("rcc-agent: WARNING: consent indicator unavailable (no status item button)");
        return;
    };
    button.setTitle(&NSString::from_str("\u{25cf}")); // filled circle
    item.setVisible(false); // hidden until a session starts
    pump();

    let mut last: Option<bool> = None;
    let mut generation = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let (gen, active) = tracker.wait_changed(generation, POLL_INTERVAL);
        generation = gen;
        if last != Some(active) {
            item.setVisible(active);
            last = Some(active);
        }
        // Pump the run loop so AppKit can process the visibility change.
        pump();
    }
    item.setVisible(false);
    pump();
}

/// Give AppKit a slice of the main run loop.
fn pump() {
    unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, false) };
}
