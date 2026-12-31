//! Local audit log (M3): every input action and screenshot request is appended
//! to a JSONL file on the target machine (see docs/SECURITY.md §Controls #4).
//!
//! The log stays on the target machine; nothing is uploaded. Entries carry a
//! UTC timestamp, the method name, coarse parameters, and the outcome. Typed
//! text is deliberately NOT logged verbatim (it may contain passwords) — only
//! its length is recorded.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Methods that are audited: all input actions plus screenshot requests.
pub const AUDITED_METHODS: [&str; 8] = [
    rcc_core::methods::SCREENSHOT,
    rcc_core::methods::MOUSE_MOVE,
    rcc_core::methods::MOUSE_CLICK,
    rcc_core::methods::MOUSE_DOUBLE_CLICK,
    rcc_core::methods::MOUSE_DRAG,
    rcc_core::methods::SCROLL,
    rcc_core::methods::KEY,
    rcc_core::methods::TYPE_TEXT,
];

pub fn is_audited(method: &str) -> bool {
    AUDITED_METHODS.contains(&method)
}

/// Append-only JSONL audit log at a fixed path (typically `<data-dir>/audit.log`).
#[derive(Clone)]
pub struct AuditLog {
    path: PathBuf,
}

impl AuditLog {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Control-plane events recorded by the GUI app's enable/disable toggle
    /// (not RPCs): `control_enabled` / `control_disabled`.
    pub const EVENT_CONTROL_ENABLED: &str = "control_enabled";
    pub const EVENT_CONTROL_DISABLED: &str = "control_disabled";

    /// Record a control-plane event (toggle transitions) with no params.
    pub fn record_event(&self, event: &str) {
        self.record(event, None, Outcome::Ok);
    }

    /// Append one entry. Audit-write failures are reported on stderr but never
    /// fail the RPC itself — losing one audit line must not take down control
    /// of the machine; the operator sees the warning on the agent console.
    pub fn record(&self, method: &str, params: Option<&serde_json::Value>, outcome: Outcome) {
        let entry = serde_json::json!({
            "ts": rfc3339_utc(now_unix_secs()),
            "method": method,
            "params": coarse_params(method, params),
            "ok": outcome.is_ok(),
            "error": outcome.error_code(),
        });
        let line = entry.to_string();
        let result = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut f| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &self.path,
                        std::fs::Permissions::from_mode(0o600),
                    );
                }
                f.write_all(line.as_bytes())
                    .and_then(|_| f.write_all(b"\n"))
                    .and_then(|_| f.flush())
            });
        if let Err(e) = result {
            eprintln!(
                "rcc-agent: audit log write failed ({}): {e}",
                self.path.display()
            );
        }
    }
}

/// RPC outcome recorded in the audit entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Error(i32),
}

impl Outcome {
    pub fn is_ok(self) -> bool {
        matches!(self, Outcome::Ok)
    }

    /// JSON value: `null` on success, the error code otherwise.
    pub fn error_code(self) -> serde_json::Value {
        match self {
            Outcome::Ok => serde_json::Value::Null,
            Outcome::Error(code) => code.into(),
        }
    }

    pub fn from_response(response: &rcc_core::Response) -> Self {
        match &response.error {
            None => Outcome::Ok,
            Some(err) => Outcome::Error(err.code),
        }
    }
}

/// Coarse parameters for the audit entry. `type_text` content is replaced by
/// its length (typed text can contain passwords); everything else is already
/// coarse (coordinates, button names, key names, capture geometry).
pub fn coarse_params(method: &str, params: Option<&serde_json::Value>) -> serde_json::Value {
    if method == rcc_core::methods::TYPE_TEXT {
        if let Some(serde_json::Value::Object(map)) = params {
            if let Some(serde_json::Value::String(text)) = map.get("text") {
                return serde_json::json!({ "text_len": text.chars().count() });
            }
        }
        return serde_json::json!({});
    }
    params.cloned().unwrap_or(serde_json::json!({}))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Format unix seconds as `YYYY-MM-DDTHH:MM:SSZ` (UTC). Std-only: days since
/// epoch → civil date via the standard days-from-civil inverse algorithm.
pub fn rfc3339_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 → (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rfc3339_known_timestamps() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(86_399), "1970-01-01T23:59:59Z");
        assert_eq!(rfc3339_utc(86_400), "1970-01-02T00:00:00Z");
        // 2023-11-14T22:13:20Z (well-known round epoch value).
        assert_eq!(rfc3339_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        // Leap day: 2024-02-29T00:00:00Z.
        assert_eq!(rfc3339_utc(1_709_164_800), "2024-02-29T00:00:00Z");
        // Century non-leap: 2100-03-01T00:00:00Z = 4107542400.
        assert_eq!(rfc3339_utc(4_107_542_400), "2100-03-01T00:00:00Z");
    }

    #[test]
    fn type_text_params_are_reduced_to_length() {
        let params = json!({ "text": "hunter2" });
        assert_eq!(
            coarse_params(rcc_core::methods::TYPE_TEXT, Some(&params)),
            json!({ "text_len": 7 })
        );
        // Unicode counted in chars, not bytes.
        let params = json!({ "text": "héllo" });
        assert_eq!(
            coarse_params(rcc_core::methods::TYPE_TEXT, Some(&params)),
            json!({ "text_len": 5 })
        );
        // Missing/malformed params degrade to an empty object, never content.
        assert_eq!(coarse_params(rcc_core::methods::TYPE_TEXT, None), json!({}));
    }

    #[test]
    fn other_methods_keep_their_coarse_params() {
        let params = json!({ "x": 10, "y": 20 });
        assert_eq!(
            coarse_params(rcc_core::methods::MOUSE_MOVE, Some(&params)),
            params
        );
        assert_eq!(
            coarse_params(rcc_core::methods::MOUSE_MOVE, None),
            json!({})
        );
    }

    #[test]
    fn audited_method_set_covers_input_and_capture() {
        for m in AUDITED_METHODS {
            assert!(is_audited(m));
        }
        assert!(!is_audited(rcc_core::methods::PING));
        assert!(!is_audited(rcc_core::methods::LIST_DISPLAYS));
        assert!(!is_audited("bogus"));
    }

    #[test]
    fn record_appends_jsonl_lines() {
        let dir = std::env::temp_dir().join(format!(
            "rcc-audit-test-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audit.log");
        let log = AuditLog::new(path.clone());
        log.record(
            rcc_core::methods::TYPE_TEXT,
            Some(&json!({ "text": "secret" })),
            Outcome::Ok,
        );
        log.record(
            rcc_core::methods::MOUSE_MOVE,
            Some(&json!({ "x": 1, "y": 2 })),
            Outcome::Error(rcc_core::codes::OUT_OF_BOUNDS),
        );
        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<serde_json::Value> = content
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["method"], "type_text");
        assert_eq!(lines[0]["params"], json!({ "text_len": 6 }));
        assert_eq!(lines[0]["ok"], true);
        assert_eq!(lines[0]["error"], serde_json::Value::Null);
        assert_eq!(lines[1]["method"], "mouse_move");
        assert_eq!(lines[1]["ok"], false);
        assert_eq!(lines[1]["error"], rcc_core::codes::OUT_OF_BOUNDS);
        // Timestamp parses back as RFC3339 UTC.
        let ts = lines[0]["ts"].as_str().unwrap();
        assert_eq!(ts.len(), 20);
        assert!(ts.ends_with('Z'));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
