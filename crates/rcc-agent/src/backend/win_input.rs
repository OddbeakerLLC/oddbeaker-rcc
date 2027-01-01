//! Platform-neutral input helpers shared by the Windows SendInput backend.
//!
//! Compiled on every platform so the pure logic (absolute-coordinate
//! normalization, key-name mapping) is unit-testable in CI on Linux; the
//! Win32 calls themselves live in [`super::windows_backend`].

use rcc_core::{codes, DisplayInfo, Region, RpcError};

/// Wheel delta per scroll "click" (the Windows `WHEEL_DELTA` constant).
pub const WHEEL_DELTA: i32 = 120;

/// Resolve the effective capture region for a screenshot: `None` (or a
/// region wider than the display) defaults to the full display, then the
/// region is bounds-checked with the same semantics both backends use
/// (`INVALID_PARAMS` for a zero-sized region, `OUT_OF_BOUNDS` when it does
/// not fit inside the display).
pub fn resolve_region(display: &DisplayInfo, region: Option<Region>) -> Result<Region, RpcError> {
    let region = region.unwrap_or(Region {
        x: 0,
        y: 0,
        width: display.width,
        height: display.height,
    });
    if region.width == 0 || region.height == 0 {
        return Err(RpcError::new(
            codes::INVALID_PARAMS,
            "region width/height must be > 0",
        ));
    }
    if region.x < 0
        || region.y < 0
        || i64::from(region.x) + i64::from(region.width) > i64::from(display.width)
        || i64::from(region.y) + i64::from(region.height) > i64::from(display.height)
    {
        return Err(RpcError::new(
            codes::OUT_OF_BOUNDS,
            format!(
                "region {}x{}+{}+{} exceeds display {}x{}",
                region.width, region.height, region.x, region.y, display.width, display.height
            ),
        ));
    }
    Ok(region)
}

/// Normalize an absolute screen point into SendInput's 0..=65535 absolute
/// space over a rectangle with top-left `(vx, vy)` and size `(vw, vh)`.
///
/// Uses the same `* 65535 / (size - 1)` mapping the Win32 absolute-mouse
/// convention expects, so 0 maps to the rectangle's first pixel/column and
/// 65535 to its last. Results are clamped into range.
pub fn normalize_abs(x: i32, y: i32, vx: i32, vy: i32, vw: i32, vh: i32) -> (i32, i32) {
    let axis = |v: i32, origin: i32, size: i32| -> i32 {
        if size > 1 {
            ((i64::from(v - origin) * 65535) / i64::from(size - 1)) as i32
        } else {
            0
        }
        .clamp(0, 65535)
    };
    (axis(x, vx, vw), axis(y, vy, vh))
}

/// Virtual-key code for a `key` parameter name (matched case-insensitively),
/// mirroring the X11 backend's named-key table (`VK_*` values).
pub fn vk_for_named_key(name: &str) -> Option<u16> {
    Some(match name.to_ascii_lowercase().as_str() {
        "return" | "enter" => 0x0d,       // VK_RETURN
        "tab" => 0x09,                    // VK_TAB
        "escape" | "esc" => 0x1b,         // VK_ESCAPE
        "backspace" => 0x08,              // VK_BACK
        "delete" | "del" => 0x2e,         // VK_DELETE
        "home" => 0x24,                   // VK_HOME
        "end" => 0x23,                    // VK_END
        "page_up" | "pageup" => 0x21,     // VK_PRIOR
        "page_down" | "pagedown" => 0x22, // VK_NEXT
        "left" => 0x25,                   // VK_LEFT
        "up" => 0x26,                     // VK_UP
        "right" => 0x27,                  // VK_RIGHT
        "down" => 0x28,                   // VK_DOWN
        "space" => 0x20,                  // VK_SPACE
        "insert" => 0x2d,                 // VK_INSERT
        "f1" => 0x70,                     // VK_F1
        "f2" => 0x71,
        "f3" => 0x72,
        "f4" => 0x73,
        "f5" => 0x74,
        "f6" => 0x75,
        "f7" => 0x76,
        "f8" => 0x77,
        "f9" => 0x78,
        "f10" => 0x79,
        "f11" => 0x7a,
        "f12" => 0x7b,     // VK_F12
        "super_l" => 0x5b, // VK_LWIN
        "super_r" => 0x5c, // VK_RWIN
        _ => return None,
    })
}

/// Virtual-key code for a single character that is layout-independent
/// (letters and digits map to their `VK_*` codes on every layout). Anything
/// else returns `None` and is resolved at runtime through `VkKeyScanW` so
/// punctuation follows the active keyboard layout, like the X11 backend
/// follows the server keymap.
pub fn vk_for_char(c: char) -> Option<u16> {
    let cp = c as u32;
    match c {
        'a'..='z' => Some((0x41 + cp - u32::from('a')) as u16),
        'A'..='Z' => Some((0x41 + cp - u32::from('A')) as u16),
        '0'..='9' => Some((0x30 + cp - u32::from('0')) as u16),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_maps_rectangle_corners_to_0_and_65535() {
        assert_eq!(normalize_abs(0, 0, 0, 0, 1920, 1080), (0, 0));
        assert_eq!(normalize_abs(1919, 1079, 0, 0, 1920, 1080), (65535, 65535));
    }

    #[test]
    fn normalize_offsets_by_the_rectangle_origin() {
        // Virtual desktop with a secondary monitor to the right of the primary.
        let (nx, ny) = normalize_abs(1920, 0, 0, 0, 3840, 1080);
        // 1920 * 65535 / 3839 — the first column of the second monitor.
        assert_eq!(nx, 32776);
        assert_eq!(ny, 0);
    }

    #[test]
    fn normalize_clamps_and_handles_degenerate_sizes() {
        assert_eq!(normalize_abs(-5, 9999, 0, 0, 1920, 1080), (0, 65535));
        assert_eq!(normalize_abs(0, 0, 100, 100, 1, 1), (0, 0));
    }

    #[test]
    fn named_keys_map_to_virtual_key_codes() {
        assert_eq!(vk_for_named_key("Return"), Some(0x0d));
        assert_eq!(vk_for_named_key("ENTER"), Some(0x0d));
        assert_eq!(vk_for_named_key("esc"), Some(0x1b));
        assert_eq!(vk_for_named_key("Page_Up"), Some(0x21));
        assert_eq!(vk_for_named_key("f12"), Some(0x7b));
        assert_eq!(vk_for_named_key("space"), Some(0x20));
        assert_eq!(vk_for_named_key("super_l"), Some(0x5b));
        assert_eq!(vk_for_named_key("SUPER_R"), Some(0x5c));
        assert_eq!(vk_for_named_key("nope"), None);
    }

    #[test]
    fn letters_and_digits_map_layout_independently() {
        assert_eq!(vk_for_char('a'), Some(0x41));
        assert_eq!(vk_for_char('Z'), Some(0x5a));
        assert_eq!(vk_for_char('7'), Some(0x37));
        assert_eq!(vk_for_char('!'), None); // layout-dependent, runtime-resolved
        assert_eq!(vk_for_char('é'), None);
    }

    fn display(width: u32, height: u32) -> DisplayInfo {
        DisplayInfo {
            id: 0,
            x: 0,
            y: 0,
            width,
            height,
            scale_factor: 1.0,
        }
    }

    #[test]
    fn region_defaults_to_the_full_display() {
        let d = display(1920, 1080);
        assert_eq!(
            resolve_region(&d, None).unwrap(),
            Region {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080
            }
        );
    }

    #[test]
    fn region_inside_the_display_is_kept() {
        let d = display(1920, 1080);
        let r = Region {
            x: 100,
            y: 50,
            width: 640,
            height: 480,
        };
        assert_eq!(resolve_region(&d, Some(r.clone())).unwrap(), r);
    }

    #[test]
    fn zero_sized_region_is_invalid_params() {
        let d = display(1920, 1080);
        let err = resolve_region(
            &d,
            Some(Region {
                x: 0,
                y: 0,
                width: 0,
                height: 10,
            }),
        )
        .unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
    }

    #[test]
    fn region_outside_the_display_is_out_of_bounds() {
        let d = display(1920, 1080);
        for region in [
            Region {
                x: -1,
                y: 0,
                width: 10,
                height: 10,
            },
            Region {
                x: 0,
                y: 0,
                width: 1921,
                height: 10,
            },
            Region {
                x: 0,
                y: 1000,
                width: 10,
                height: 81,
            },
        ] {
            let err = resolve_region(&d, Some(region)).unwrap_err();
            assert_eq!(err.code, codes::OUT_OF_BOUNDS);
        }
    }
}
