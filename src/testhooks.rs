//! Test-only deterministic pause hooks for subprocess kill testing.
//! Activated ONLY when both DK_TEST_PAUSE_AT and DK_TEST_PAUSE_DIR environment
//! variables are explicitly provided. Production invocations never set these.

use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub fn maybe_pause(stage: &str, info: Value) {
    let requested = std::env::var("DK_TEST_PAUSE_AT").unwrap_or_default();
    if requested != stage {
        return;
    }
    let Ok(dir) = std::env::var("DK_TEST_PAUSE_DIR") else {
        return;
    };
    if dir.trim().is_empty() {
        return;
    }
    let dir_p = PathBuf::from(&dir);
    if fs::create_dir_all(&dir_p).is_err() {
        return;
    }
    let ready_path = dir_p.join(format!("{stage}.ready.json"));
    let payload = json!({
        "stage": stage,
        "pid": std::process::id(),
        "time": crate::db::now_rfc3339(),
        "info": info,
    });
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let tmp = dir_p.join(format!("{stage}.ready.tmp"));
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, &ready_path);
        }
    }
    let release_path = dir_p.join(format!("{stage}.release"));
    // Hard 60-second ceiling so a forgotten test child can never run indefinitely.
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if release_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
