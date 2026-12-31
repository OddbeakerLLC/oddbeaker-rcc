//! Linux/X11 capture test — Xvfb-testable.
//!
//! Skips silently when no X display is available (local dev box without X);
//! CI runs the whole suite under `xvfb-run`, where this test exercises real
//! capture against a virtual display.

// X11-only: x11rb and the X11 backend are linux target dependencies, so
// this test target compiles to nothing on windows/macos (CI --all-targets).
#![cfg(target_os = "linux")]

use rcc_agent::backend::backend;
use rcc_core::{ImageFormat, Region, ScreenshotParams};

fn x11_available() -> bool {
    std::env::var("DISPLAY")
        .map(|d| !d.is_empty())
        .unwrap_or(false)
}

#[tokio::test]
async fn list_displays_reports_at_least_one_display() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let displays = tokio::task::spawn_blocking(|| backend().list_displays())
        .await
        .unwrap()
        .unwrap();
    assert!(!displays.is_empty());
    assert!(displays[0].width > 0 && displays[0].height > 0);
}

#[tokio::test]
async fn screenshot_returns_jpeg_frame() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let shot = tokio::task::spawn_blocking(|| {
        backend().screenshot(&ScreenshotParams {
            display: Some(0),
            region: Some(Region {
                x: 0,
                y: 0,
                width: 64,
                height: 48,
            }),
            format: Some(ImageFormat::Jpeg),
            quality: Some(80),
        })
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(shot.format, "jpeg");
    assert_eq!((shot.width, shot.height), (64, 48));
    let bytes = base64_decode(&shot.data_base64);
    // JPEG SOI marker.
    assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
    assert!(bytes.len() > 100);
}

#[tokio::test]
async fn screenshot_out_of_bounds_region_is_rejected() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let err = tokio::task::spawn_blocking(|| {
        backend().screenshot(&ScreenshotParams {
            display: Some(0),
            region: Some(Region {
                x: 0,
                y: 0,
                width: 100000,
                height: 100000,
            }),
            format: None,
            quality: None,
        })
    })
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, rcc_core::codes::OUT_OF_BOUNDS);
}

#[tokio::test]
async fn unknown_display_is_rejected() {
    if !x11_available() {
        eprintln!("skipping: no DISPLAY (run under xvfb-run in CI)");
        return;
    }
    let err = tokio::task::spawn_blocking(|| {
        backend().screenshot(&ScreenshotParams {
            display: Some(99),
            region: None,
            format: None,
            quality: None,
        })
    })
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, rcc_core::codes::UNKNOWN_DISPLAY);
}

/// Minimal standard-base64 decoder (mirrors rcc-cli's; avoids a test-only dep).
fn base64_decode(s: &str) -> Vec<u8> {
    fn val(c: u8) -> u32 {
        match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a') as u32 + 26,
            b'0'..=b'9' => (c - b'0') as u32 + 52,
            b'+' => 62,
            b'/' => 63,
            _ => unreachable!(),
        }
    }
    let bytes: Vec<_> = s.bytes().filter(|b| *b != b'=').collect();
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut n = 0;
    for &c in &bytes {
        buf = (buf << 6) | val(c);
        n += 1;
        if n == 4 {
            out.extend_from_slice(&[(buf >> 16) as u8, (buf >> 8) as u8, buf as u8]);
            buf = 0;
            n = 0;
        }
    }
    match n {
        2 => out.push((buf >> 4) as u8),
        3 => {
            out.push((buf >> 10) as u8);
            out.push((buf >> 2) as u8);
        }
        _ => {}
    }
    out
}
