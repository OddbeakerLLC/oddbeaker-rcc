//! Platform-neutral macOS input helpers shared by the CGEvent backend.
//!
//! Compiled on every platform so the pure logic (virtual-keycode mapping,
//! points→pixels scaling) is unit-testable in CI on Linux; the CoreGraphics
//! calls themselves live in [`super::macos_backend`].

use rcc_core::Region;

/// macOS virtual keycode for a `key` parameter name (matched
/// case-insensitively), mirroring the X11/Windows named-key tables (`kVK_*`
/// values, US keyboard layout).
pub fn keycode_for_named_key(name: &str) -> Option<u16> {
    Some(match name.to_ascii_lowercase().as_str() {
        "return" | "enter" => 36,        // kVK_Return
        "tab" => 48,                     // kVK_Tab
        "escape" | "esc" => 53,          // kVK_Escape
        "backspace" => 51,               // kVK_Delete
        "delete" | "del" => 117,         // kVK_ForwardDelete
        "home" => 115,                   // kVK_Home
        "end" => 119,                    // kVK_End
        "page_up" | "pageup" => 116,     // kVK_PageUp
        "page_down" | "pagedown" => 121, // kVK_PageDown
        "left" => 123,                   // kVK_LeftArrow
        "up" => 126,                     // kVK_UpArrow
        "right" => 124,                  // kVK_RightArrow
        "down" => 125,                   // kVK_DownArrow
        "space" => 49,                   // kVK_Space
        // macOS has no Insert key; the closest analog is Help (kVK_Help).
        "insert" => 114,
        "f1" => 122,  // kVK_F1
        "f2" => 120,  // kVK_F2
        "f3" => 99,   // kVK_F3
        "f4" => 118,  // kVK_F4
        "f5" => 96,   // kVK_F5
        "f6" => 97,   // kVK_F6
        "f7" => 98,   // kVK_F7
        "f8" => 100,  // kVK_F8
        "f9" => 101,  // kVK_F9
        "f10" => 109, // kVK_F10
        "f11" => 103, // kVK_F11
        "f12" => 111, // kVK_F12
        // Super maps to Command on macOS (same convention as the modifier
        // path in `macos_backend`).
        "super_l" => 55, // kVK_Command
        "super_r" => 54, // kVK_RightCommand
        _ => return None,
    })
}

/// Virtual keycode for a single character on the US ANSI keyboard layout,
/// plus whether the character requires Shift. Anything not on the US layout
/// returns `None` and is typed through the Unicode-string event path instead
/// (layout-independent, like Windows `KEYEVENTF_UNICODE`).
pub fn keycode_for_char(c: char) -> Option<(u16, bool)> {
    let kc = |code: u16, shift: bool| Some((code, shift));
    match c {
        'a' => kc(0, false),   // kVK_ANSI_A
        's' => kc(1, false),   // kVK_ANSI_S
        'd' => kc(2, false),   // kVK_ANSI_D
        'f' => kc(3, false),   // kVK_ANSI_F
        'h' => kc(4, false),   // kVK_ANSI_H
        'g' => kc(5, false),   // kVK_ANSI_G
        'z' => kc(6, false),   // kVK_ANSI_Z
        'x' => kc(7, false),   // kVK_ANSI_X
        'c' => kc(8, false),   // kVK_ANSI_C
        'v' => kc(9, false),   // kVK_ANSI_V
        'b' => kc(11, false),  // kVK_ANSI_B
        'q' => kc(12, false),  // kVK_ANSI_Q
        'w' => kc(13, false),  // kVK_ANSI_W
        'e' => kc(14, false),  // kVK_ANSI_E
        'r' => kc(15, false),  // kVK_ANSI_R
        'y' => kc(16, false),  // kVK_ANSI_Y
        't' => kc(17, false),  // kVK_ANSI_T
        '1' => kc(18, false),  // kVK_ANSI_1
        '2' => kc(19, false),  // kVK_ANSI_2
        '3' => kc(20, false),  // kVK_ANSI_3
        '4' => kc(21, false),  // kVK_ANSI_4
        '6' => kc(22, false),  // kVK_ANSI_6
        '5' => kc(23, false),  // kVK_ANSI_5
        '=' => kc(24, false),  // kVK_ANSI_Equal
        '9' => kc(25, false),  // kVK_ANSI_9
        '7' => kc(26, false),  // kVK_ANSI_7
        '-' => kc(27, false),  // kVK_ANSI_Minus
        '8' => kc(28, false),  // kVK_ANSI_8
        '0' => kc(29, false),  // kVK_ANSI_0
        ']' => kc(30, false),  // kVK_ANSI_RightBracket
        'o' => kc(31, false),  // kVK_ANSI_O
        'u' => kc(32, false),  // kVK_ANSI_U
        '[' => kc(33, false),  // kVK_ANSI_LeftBracket
        'i' => kc(34, false),  // kVK_ANSI_I
        'p' => kc(35, false),  // kVK_ANSI_P
        'l' => kc(37, false),  // kVK_ANSI_L
        'j' => kc(38, false),  // kVK_ANSI_J
        '\'' => kc(39, false), // kVK_ANSI_Quote
        'k' => kc(40, false),  // kVK_ANSI_K
        ';' => kc(41, false),  // kVK_ANSI_Semicolon
        '\\' => kc(42, false), // kVK_ANSI_Backslash
        ',' => kc(43, false),  // kVK_ANSI_Comma
        '/' => kc(44, false),  // kVK_ANSI_Slash
        'n' => kc(45, false),  // kVK_ANSI_N
        'm' => kc(46, false),  // kVK_ANSI_M
        '.' => kc(47, false),  // kVK_ANSI_Period
        ' ' => kc(49, false),  // kVK_Space
        '`' => kc(50, false),  // kVK_ANSI_Grave
        // Uppercase letters share the lowercase keycode with Shift applied.
        'A'..='Z' => keycode_for_char(c.to_ascii_lowercase()).map(|(code, _)| (code, true)),
        // Shifted punctuation (US layout).
        '!' => kc(18, true),
        '@' => kc(19, true),
        '#' => kc(20, true),
        '$' => kc(21, true),
        '%' => kc(23, true),
        '^' => kc(22, true),
        '&' => kc(26, true),
        '*' => kc(28, true),
        '(' => kc(25, true),
        ')' => kc(29, true),
        '_' => kc(27, true),
        '+' => kc(24, true),
        '{' => kc(33, true),
        '}' => kc(30, true),
        ':' => kc(41, true),
        '"' => kc(39, true),
        '<' => kc(43, true),
        '>' => kc(47, true),
        '?' => kc(44, true),
        '|' => kc(42, true),
        '~' => kc(50, true),
        _ => None,
    }
}

/// Convert a display-local point-space region to the pixel space of the
/// display's captured image (Retina: 1 point = `scale` pixels). Edges are
/// rounded and clamped so the rect stays inside the image; the result is
/// `(x, y, width, height)` in pixels with width/height > 0 whenever the input
/// region is non-empty.
pub fn region_to_pixels(
    region: Region,
    scale: f64,
    image_width: usize,
    image_height: usize,
) -> (usize, usize, usize, usize) {
    let axis = |start: i32, len: u32, max: usize| -> (usize, usize) {
        let s = ((f64::from(start) * scale).round() as i64).clamp(0, max as i64) as usize;
        let e = ((f64::from(start) + f64::from(len)) * scale).round() as i64;
        let e = (e.clamp(0, max as i64) as usize).max(s);
        (s, e - s)
    };
    let (x, width) = axis(region.x, region.width, image_width);
    let (y, height) = axis(region.y, region.height, image_height);
    (x, y, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_map_to_virtual_keycodes() {
        assert_eq!(keycode_for_named_key("Return"), Some(36));
        assert_eq!(keycode_for_named_key("ENTER"), Some(36));
        assert_eq!(keycode_for_named_key("esc"), Some(53));
        assert_eq!(keycode_for_named_key("Page_Up"), Some(116));
        assert_eq!(keycode_for_named_key("f12"), Some(111));
        assert_eq!(keycode_for_named_key("space"), Some(49));
        assert_eq!(keycode_for_named_key("super_l"), Some(55));
        assert_eq!(keycode_for_named_key("SUPER_R"), Some(54));
        assert_eq!(keycode_for_named_key("nope"), None);
    }

    #[test]
    fn letters_and_digits_map_on_the_us_layout() {
        assert_eq!(keycode_for_char('a'), Some((0, false)));
        assert_eq!(keycode_for_char('A'), Some((0, true)));
        assert_eq!(keycode_for_char('Z'), Some((6, true)));
        assert_eq!(keycode_for_char('7'), Some((26, false)));
        assert_eq!(keycode_for_char('!'), Some((18, true)));
        assert_eq!(keycode_for_char('?'), Some((44, true)));
        assert_eq!(keycode_for_char(' '), Some((49, false)));
        // Not on the US layout: typed through the Unicode-string path.
        assert_eq!(keycode_for_char('é'), None);
        assert_eq!(keycode_for_char('ü'), None);
    }

    #[test]
    fn region_scaling_is_identity_at_scale_one() {
        let region = Region {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        assert_eq!(
            region_to_pixels(region, 1.0, 1920, 1080),
            (10, 20, 300, 200)
        );
    }

    #[test]
    fn region_scaling_doubles_on_retina() {
        let region = Region {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        assert_eq!(
            region_to_pixels(region, 2.0, 3840, 2160),
            (20, 40, 600, 400)
        );
    }

    #[test]
    fn region_scaling_clamps_to_the_image() {
        let region = Region {
            x: 0,
            y: 0,
            width: 2000,
            height: 2000,
        };
        assert_eq!(
            region_to_pixels(region, 2.0, 1920, 1080),
            (0, 0, 1920, 1080)
        );
        // Rounding never produces an empty rect for a non-empty region.
        let tiny = Region {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        assert_eq!(region_to_pixels(tiny, 1.0, 1920, 1080), (0, 0, 1, 1));
    }
}
