use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tokio::process::Command;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// A tokio Command that never flashes a console window on Windows.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c.kill_on_drop(true);
    c
}

/// Finds adb: Android SDK locations first (the SDK's adb is what Android Studio uses, so both agree
/// on one server version), then PATH.
pub fn find_adb() -> PathBuf {
    let exe = if cfg!(windows) { "adb.exe" } else { "adb" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(v) = std::env::var(var) {
            candidates.push(PathBuf::from(v).join("platform-tools").join(exe));
        }
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("Library/Android/sdk/platform-tools").join(exe));
        candidates.push(home.join("AppData/Local/Android/Sdk/platform-tools").join(exe));
        candidates.push(home.join("Android/Sdk/platform-tools").join(exe));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin").join(exe));
    candidates.push(PathBuf::from("/usr/local/bin").join(exe));
    for c in candidates {
        if c.exists() {
            return c;
        }
    }
    which::which(exe).unwrap_or_else(|_| PathBuf::from(exe))
}

pub async fn run_output(mut cmd: Command, timeout: Duration) -> Result<(bool, String)> {
    cmd.stdin(std::process::Stdio::null());
    let fut = cmd.output();
    let out = tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| anyhow!("timed out"))?
        .context("could not start process")?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&err);
    }
    Ok((out.status.success(), text))
}

/// ~/PhoneLoop, or PHONELOOP_HOME when set (a clean folder for demos and tests).
pub fn app_home() -> PathBuf {
    let dir = std::env::var_os("PHONELOOP_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(std::env::temp_dir).join("PhoneLoop"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn bugs_dir() -> PathBuf {
    let d = app_home().join("Bugs");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn captures_dir() -> PathBuf {
    let d = app_home().join("Captures");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// "2026-12-05 10-42-13"
pub fn stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H-%M-%S").to_string()
}

pub fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' { c } else { '_' })
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}
