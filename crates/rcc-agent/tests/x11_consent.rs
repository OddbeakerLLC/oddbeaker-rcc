//! Xvfb-gated consent-indicator test: the X11 banner windows appear (mapped)
//! while a session is active and disappear (unmapped) when it ends. Run under
//! `xvfb-run -a -s "-noreset"` (CI linux-x11-injection job).

// X11-only: x11rb and the X11 backend are linux target dependencies, so
// this test target compiles to nothing on windows/macos (CI --all-targets).
#![cfg(target_os = "linux")]

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rcc_agent::consent::x11_indicator::{map_state, X11Indicator};
use rcc_agent::consent::{run_indicator_loop, ConsentIndicator, SessionTracker};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{ConnectionExt, MapState};

/// Serialize the X-state-mutating tests (they share the Xvfb server and would
/// otherwise see each other's banner windows).
static X_LOCK: Mutex<()> = Mutex::new(());

fn lock_x() -> MutexGuard<'static, ()> {
    X_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// Find the banner windows on every root by their WM_CLASS property.
fn find_banners(
    conn: &x11rb::rust_connection::RustConnection,
) -> Vec<x11rb::protocol::xproto::Window> {
    let mut found = Vec::new();
    for root in conn.setup().roots.iter() {
        let tree = conn.query_tree(root.root).unwrap().reply().unwrap();
        for &win in &tree.children {
            let reply = conn
                .get_property(
                    false,
                    win,
                    x11rb::protocol::xproto::AtomEnum::WM_CLASS,
                    x11rb::protocol::xproto::AtomEnum::STRING,
                    0,
                    64,
                )
                .unwrap()
                .reply()
                .unwrap();
            // WM_CLASS is "instance\0class\0"; compare the first NUL-terminated field.
            let first = reply.value.split(|b| *b == 0).next().unwrap_or(&[]);
            if first == b"rcc-consent" {
                found.push(win);
            }
        }
    }
    found
}

#[test]
fn consent_banner_maps_while_session_active() {
    let _x = lock_x();
    let indicator = match X11Indicator::new() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("skipping: no X11 display: {e}");
            return;
        }
    };
    let conn = x11rb::connect(None).unwrap().0;

    // Inactive: banners exist but are not mapped.
    let banners = find_banners(&conn);
    assert!(
        !banners.is_empty(),
        "banner windows must be created upfront"
    );
    for &win in &banners {
        assert_eq!(
            map_state(&conn, win).unwrap(),
            MapState::UNMAPPED,
            "banner must start unmapped"
        );
    }

    // Active: mapped (VIEWABLE).
    indicator.set_active(true);
    std::thread::sleep(Duration::from_millis(200));
    for &win in &banners {
        assert_eq!(map_state(&conn, win).unwrap(), MapState::VIEWABLE);
    }

    // Inactive again: unmapped.
    indicator.set_active(false);
    std::thread::sleep(Duration::from_millis(200));
    for &win in &banners {
        assert_eq!(map_state(&conn, win).unwrap(), MapState::UNMAPPED);
    }
}

#[test]
fn indicator_loop_drives_banner_from_tracker() {
    let _x = lock_x();
    let indicator = match X11Indicator::new() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("skipping: no X11 display: {e}");
            return;
        }
    };
    let conn = x11rb::connect(None).unwrap().0;
    let banners = find_banners(&conn);
    assert!(!banners.is_empty());

    let tracker = SessionTracker::new();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let driver_stop = std::sync::Arc::clone(&stop);
    let driver_tracker = std::sync::Arc::clone(&tracker);
    let driver = std::thread::spawn(move || {
        run_indicator_loop(driver_tracker, Box::new(indicator), driver_stop);
    });

    tracker.session_started();
    std::thread::sleep(rcc_agent::consent::POLL_INTERVAL + Duration::from_millis(300));
    for &win in &banners {
        assert_eq!(map_state(&conn, win).unwrap(), MapState::VIEWABLE);
    }

    tracker.session_ended();
    std::thread::sleep(rcc_agent::consent::POLL_INTERVAL + Duration::from_millis(300));
    for &win in &banners {
        assert_eq!(map_state(&conn, win).unwrap(), MapState::UNMAPPED);
    }

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    driver.join().unwrap();
}
