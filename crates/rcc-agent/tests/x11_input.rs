//! Linux/X11 input-injection tests (M2, XTest) — Xvfb-testable.
//!
//! Skips silently when no X display is available (local dev box without X);
//! CI runs the whole suite under `xvfb-run`, where these tests exercise real
//! injection against a virtual display: pointer motion is verified with
//! QueryPointer, and clicks/keys are verified by the events a test window
//! actually receives.

// X11-only: x11rb and the X11 backend are linux target dependencies, so
// this test target compiles to nothing on windows/macos (CI --all-targets).
#![cfg(target_os = "linux")]
#![cfg(target_os = "linux")]

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// All tests share one X server (pointer position, input focus), so they must
/// not run concurrently against it.
static X_LOCK: Mutex<()> = Mutex::new(());

fn lock_x() -> MutexGuard<'static, ()> {
    X_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

use rcc_agent::backend::backend;
use rcc_core::{
    codes, KeyParams, MouseButton, MouseClickParams, MouseDragParams, MouseMoveParams, Point,
    ScrollDirection, ScrollParams, TypeTextParams,
};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    ButtonPressEvent, ConnectionExt, CreateWindowAux, EventMask, InputFocus, KeyPressEvent,
    Keycode, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

fn x11_available() -> bool {
    std::env::var("DISPLAY")
        .map(|d| !d.is_empty())
        .unwrap_or(false)
}

fn connect() -> (RustConnection, usize, Window) {
    // Xvfb resets itself when its last client disconnects and briefly refuses
    // new connections during the reset, so retry for a few seconds.
    let start = Instant::now();
    loop {
        match x11rb::connect(None) {
            Ok((conn, screen)) => {
                let root = conn.setup().roots[screen].root;
                return (conn, screen, root);
            }
            Err(e) => {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "cannot connect to X11: {e}"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Map a small test window at (300, 300) that reports button/key/motion events.
fn test_window(conn: &RustConnection, screen: usize) -> Window {
    let root = conn.setup().roots[screen].root;
    let win = conn.generate_id().unwrap();
    conn.create_window(
        0u8,
        win,
        root,
        300,
        300,
        100,
        100,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(
            EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::KEY_PRESS
                | EventMask::KEY_RELEASE
                | EventMask::POINTER_MOTION,
        ),
    )
    .unwrap();
    conn.map_window(win).unwrap();
    // Roundtrip so the window is viewable before anything depends on it.
    conn.get_geometry(win).unwrap().reply().unwrap();
    win
}

/// Drain queued events for up to `ms`, stopping once nothing new arrives.
fn collect_events(conn: &RustConnection, ms: u64) -> Vec<x11rb::protocol::Event> {
    let mut out = Vec::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(ms) {
        std::thread::sleep(Duration::from_millis(25));
        while let Some(ev) = conn.poll_for_event().unwrap() {
            out.push(ev);
        }
        if !out.is_empty() && start.elapsed() > Duration::from_millis(150) {
            break;
        }
    }
    out
}

/// Wait until the pointer sits at (x, y) — the injection connection flushes
/// asynchronously, so poll instead of asserting once.
fn verify_pointer_at(conn: &RustConnection, root: Window, x: i16, y: i16) {
    let start = Instant::now();
    loop {
        let reply = conn.query_pointer(root).unwrap().reply().unwrap();
        if (reply.root_x, reply.root_y) == (x, y) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "pointer never reached {x},{y} (at {},{})",
            reply.root_x,
            reply.root_y
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// All keysyms bound to a keycode (column 0 = unshifted, 1 = shifted).
fn keysyms_for_keycode(conn: &RustConnection, keycode: Keycode) -> Vec<u32> {
    let setup = conn.setup();
    let count = (setup.max_keycode - setup.min_keycode).saturating_add(1);
    let reply = conn
        .get_keyboard_mapping(setup.min_keycode, count)
        .unwrap()
        .reply()
        .unwrap();
    let per = reply.keysyms_per_keycode as usize;
    let idx = (keycode - setup.min_keycode) as usize * per;
    reply.keysyms[idx..idx + per].to_vec()
}

/// First non-zero keysym bound to a keycode.
fn keycode_to_keysym(conn: &RustConnection, keycode: Keycode) -> u32 {
    keysyms_for_keycode(conn, keycode)
        .into_iter()
        .find(|ks| *ks != 0)
        .unwrap_or(0)
}

/// Decode received key events into characters, tracking Shift press/release.
fn decode_typed(conn: &RustConnection, events: &[x11rb::protocol::Event]) -> Vec<char> {
    let mut typed = Vec::new();
    let mut shift = false;
    for e in events {
        match e {
            x11rb::protocol::Event::KeyPress(k) => {
                let keysyms = keysyms_for_keycode(conn, k.detail);
                if keysyms.contains(&0xffe1) {
                    shift = true;
                    continue;
                }
                let column = if shift && keysyms.len() > 1 { 1 } else { 0 };
                if let Some(c) = char::from_u32(keysyms[column]) {
                    typed.push(c);
                }
            }
            x11rb::protocol::Event::KeyRelease(k)
                if keysyms_for_keycode(conn, k.detail).contains(&0xffe1) =>
            {
                shift = false;
            }
            _ => {}
        }
    }
    typed
}

#[test]
fn mouse_move_moves_the_pointer() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    // Hold a connection open for the whole test: Xvfb resets itself (pointer
    // back to screen center) when its last client disconnects.
    let (conn, _screen, root) = connect();
    backend()
        .mouse_move(&MouseMoveParams {
            display: Some(0),
            x: 100,
            y: 100,
        })
        .unwrap();
    let reply = conn.query_pointer(root).unwrap().reply().unwrap();
    assert_eq!((reply.root_x, reply.root_y), (100, 100));
}

#[test]
fn mouse_move_outside_the_display_is_out_of_bounds() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    let err = backend()
        .mouse_move(&MouseMoveParams {
            display: Some(0),
            x: 100_000,
            y: 0,
        })
        .unwrap_err();
    assert_eq!(err.code, codes::OUT_OF_BOUNDS);
}

#[test]
fn mouse_click_delivers_button_events_to_the_window_under_the_pointer() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    let (conn, screen, root) = connect();
    let win = test_window(&conn, screen);
    backend()
        .mouse_move(&MouseMoveParams {
            display: Some(0),
            x: 350,
            y: 350,
        })
        .unwrap();
    verify_pointer_at(&conn, root, 350, 350);
    backend()
        .mouse_click(&MouseClickParams {
            display: Some(0),
            x: None,
            y: None,
            button: MouseButton::Left,
            count: Some(1),
        })
        .unwrap();
    let events = collect_events(&conn, 500);
    let presses: Vec<&ButtonPressEvent> = events
        .iter()
        .filter_map(|e| match e {
            x11rb::protocol::Event::ButtonPress(b) => Some(b),
            _ => None,
        })
        .collect();
    assert_eq!(
        presses.len(),
        1,
        "expected exactly one ButtonPress, got {events:?}"
    );
    assert_eq!(presses[0].detail, 1);
    assert_eq!(presses[0].event, win);
    let releases: Vec<&x11rb::protocol::xproto::ButtonReleaseEvent> = events
        .iter()
        .filter_map(|e| match e {
            x11rb::protocol::Event::ButtonRelease(b) => Some(b),
            _ => None,
        })
        .collect();
    assert_eq!(releases.len(), 1);
}

#[test]
fn mouse_double_click_delivers_two_presses() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    let (conn, screen, root) = connect();
    let _win = test_window(&conn, screen);
    backend()
        .mouse_move(&MouseMoveParams {
            display: Some(0),
            x: 350,
            y: 350,
        })
        .unwrap();
    verify_pointer_at(&conn, root, 350, 350);
    backend()
        .mouse_click(&MouseClickParams {
            display: Some(0),
            x: None,
            y: None,
            button: MouseButton::Left,
            count: Some(2),
        })
        .unwrap();
    let events = collect_events(&conn, 500);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, x11rb::protocol::Event::ButtonPress(_)))
            .count(),
        2
    );
}

#[test]
fn mouse_drag_presses_moves_and_releases() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    let (conn, screen, root) = connect();
    let _win = test_window(&conn, screen);
    backend()
        .mouse_drag(&MouseDragParams {
            display: Some(0),
            from: Point { x: 350, y: 350 },
            to: Point { x: 360, y: 360 },
            button: Some(MouseButton::Left),
        })
        .unwrap();
    verify_pointer_at(&conn, root, 360, 360);
    let events = collect_events(&conn, 500);
    let press = events
        .iter()
        .position(|e| matches!(e, x11rb::protocol::Event::ButtonPress(_)));
    let release = events
        .iter()
        .position(|e| matches!(e, x11rb::protocol::Event::ButtonRelease(_)));
    let motion = events
        .iter()
        .position(|e| matches!(e, x11rb::protocol::Event::MotionNotify(_)));
    // The entering motion may precede the press, so assert ordering, not position.
    assert!(press.is_some(), "no ButtonPress in {events:?}");
    assert!(release.is_some(), "no ButtonRelease in {events:?}");
    assert!(motion.is_some(), "no MotionNotify in {events:?}");
    assert!(press.unwrap() < release.unwrap());
}

#[test]
fn scroll_delivers_wheel_button_events() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    let (conn, screen, root) = connect();
    let _win = test_window(&conn, screen);
    backend()
        .mouse_move(&MouseMoveParams {
            display: Some(0),
            x: 350,
            y: 350,
        })
        .unwrap();
    backend()
        .scroll(&ScrollParams {
            display: Some(0),
            x: None,
            y: None,
            delta: 2,
            direction: ScrollDirection::Down,
        })
        .unwrap();
    verify_pointer_at(&conn, root, 350, 350);
    let events = collect_events(&conn, 500);
    let downs: Vec<u8> = events
        .iter()
        .filter_map(|e| match e {
            x11rb::protocol::Event::ButtonPress(b) => Some(b.detail),
            _ => None,
        })
        .collect();
    assert_eq!(downs, vec![5, 5], "two wheel-down clicks expected");
}

#[test]
fn key_tap_delivers_key_events_to_the_focused_window() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    let (conn, screen, _root) = connect();
    let win = test_window(&conn, screen);
    conn.set_input_focus(InputFocus::PARENT, win, 0u32).unwrap();
    // Roundtrip so the focus is in effect before injecting keys.
    let focus = conn.get_input_focus().unwrap().reply().unwrap().focus;
    assert_eq!(focus, win, "input focus was not applied");
    backend()
        .key(&KeyParams {
            key: "a".into(),
            modifiers: None,
            direction: None,
        })
        .unwrap();
    let events = collect_events(&conn, 500);
    let presses: Vec<&KeyPressEvent> = events
        .iter()
        .filter_map(|e| match e {
            x11rb::protocol::Event::KeyPress(k) => Some(k),
            _ => None,
        })
        .collect();
    assert_eq!(
        presses.len(),
        1,
        "expected exactly one KeyPress, got {events:?}"
    );
    assert_eq!(keycode_to_keysym(&conn, presses[0].detail), 0x61); // XK_a
    assert!(events
        .iter()
        .any(|e| matches!(e, x11rb::protocol::Event::KeyRelease(_))));
}

#[test]
fn key_with_modifier_delivers_shifted_event() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    let (conn, screen, _root) = connect();
    let win = test_window(&conn, screen);
    conn.set_input_focus(InputFocus::PARENT, win, 0u32).unwrap();
    // Roundtrip so the focus is in effect before injecting keys.
    let focus = conn.get_input_focus().unwrap().reply().unwrap().focus;
    assert_eq!(focus, win, "input focus was not applied");
    backend()
        .key(&KeyParams {
            key: "a".into(),
            modifiers: Some(vec![rcc_core::Modifier::Shift]),
            direction: None,
        })
        .unwrap();
    let events = collect_events(&conn, 500);
    let presses: Vec<&KeyPressEvent> = events
        .iter()
        .filter_map(|e| match e {
            x11rb::protocol::Event::KeyPress(k) => Some(k),
            _ => None,
        })
        .collect();
    // First press is the Shift modifier, second is the key.
    assert_eq!(
        presses.len(),
        2,
        "expected Shift + key presses, got {events:?}"
    );
    assert_eq!(keycode_to_keysym(&conn, presses[0].detail), 0xffe1); // XK_Shift_L
    assert_eq!(keycode_to_keysym(&conn, presses[1].detail), 0x61); // XK_a
}

#[test]
fn type_text_types_the_string() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    let (conn, screen, _root) = connect();
    let win = test_window(&conn, screen);
    conn.set_input_focus(InputFocus::PARENT, win, 0u32).unwrap();
    // Roundtrip so the focus is in effect before injecting keys.
    let focus = conn.get_input_focus().unwrap().reply().unwrap().focus;
    assert_eq!(focus, win, "input focus was not applied");
    backend()
        .type_text(&TypeTextParams { text: "Hi!".into() })
        .unwrap();
    let events = collect_events(&conn, 500);
    let typed = decode_typed(&conn, &events);
    assert_eq!(typed, vec!['H', 'i', '!']);
}

#[test]
fn unknown_key_name_is_invalid_params() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let _x = lock_x();
    let err = backend()
        .key(&KeyParams {
            key: "not-a-real-key".into(),
            modifiers: None,
            direction: None,
        })
        .unwrap_err();
    assert_eq!(err.code, codes::INVALID_PARAMS);
}
