//! Reads logcat (app logs + crash buffer) and turns it into log lines, crash and ANR events.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};

use crate::adb::Adb;
use crate::util::command;

#[derive(Clone, Debug, serde::Serialize)]
pub struct LogLine {
    /// Phone clock, ms since epoch.
    pub t: i64,
    pub pid: u32,
    pub level: char,
    pub tag: String,
    pub msg: String,
}

impl LogLine {
    pub fn format(&self, offset: i64) -> String {
        let t = chrono::DateTime::from_timestamp_millis(self.t + offset)
            .map(|d| d.with_timezone(&chrono::Local).format("%H:%M:%S%.3f").to_string())
            .unwrap_or_default();
        format!("{t} {:>5} {} {}: {}", self.pid, self.level, self.tag, self.msg)
    }
}

/// Parses `logcat -v epoch` lines: "1764931200.123  1234  1250 E Tag: message".
pub fn parse(line: &str) -> Option<LogLine> {
    let line = line.trim_end();
    let mut it = line.split_whitespace();
    let ts = it.next()?;
    let (secs, frac) = ts.split_once('.')?;
    let secs: i64 = secs.parse().ok()?;
    let ms: i64 = frac.get(..3).unwrap_or(frac).parse().ok()?;
    let pid: u32 = it.next()?.parse().ok()?;
    let _tid = it.next()?;
    let level = it.next()?.chars().next()?;
    if !"VDIWEF".contains(level) {
        return None;
    }
    // The rest after the level: "Tag    : message" (tag may be padded with spaces).
    let idx = nth_field_end(line, 4)?;
    let rest = line[idx..].trim_start();
    let (tag, msg) = match rest.find(": ") {
        Some(i) => (rest[..i].trim().to_string(), rest[i + 2..].to_string()),
        None => (rest.trim_end_matches(':').trim().to_string(), String::new()),
    };
    Some(LogLine { t: secs * 1000 + ms, pid, level, tag, msg })
}

/// Byte index just after the n-th whitespace-separated field.
fn nth_field_end(s: &str, n: usize) -> Option<usize> {
    let mut count = 0;
    let mut in_field = false;
    for (i, c) in s.char_indices() {
        if c.is_whitespace() {
            if in_field {
                count += 1;
                in_field = false;
                if count == n {
                    return Some(i);
                }
            }
        } else {
            in_field = true;
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Buffer {
    Main,
}

/// `-T` value that means "from now on" on the phone's own clock. `-T 1` is not enough: it replays
/// the last old entry (for the crash buffer, the whole last crash).
pub async fn since_now(adb: &Adb, serial: &str) -> String {
    let secs = adb.shell(serial, "date +%s").await.ok().and_then(|o| o.trim().parse::<i64>().ok());
    match secs {
        Some(s) => format!("{s}.000"),
        None => "1".to_string(),
    }
}

/// Streams logcat lines until the process ends. Restarts are the caller's job.
pub async fn stream(adb: &Adb, serial: &str, buffer: Buffer, mut on_line: impl FnMut(LogLine)) {
    let since = since_now(adb, serial).await;
    let floor_ms = since.split('.').next().and_then(|s| s.parse::<i64>().ok()).filter(|_| since != "1").map(|s| s * 1000).unwrap_or(0);
    let mut c = command(&adb.path);
    let buffers = match buffer {
        Buffer::Main => "main,system",
    };
    c.args(["-s", serial, "logcat", "-v", "epoch", "-b", buffers, "-T", &since]);
    c.stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null());
    let Ok(mut child) = c.spawn() else {
        tokio::time::sleep(Duration::from_secs(3)).await;
        return;
    };
    let Some(out) = child.stdout.take() else { return };
    let mut lines = BufReader::new(out).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(l) = parse(&line) {
            if l.t >= floor_ms {
                on_line(l);
            }
        }
    }
    let _ = child.kill().await;
}

/// Groups crash-buffer lines of one crash into a title + stack.
#[derive(Default)]
pub struct CrashCollector {
    lines: Vec<LogLine>,
}

impl CrashCollector {
    pub fn push(&mut self, l: LogLine) {
        self.lines.push(l);
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Returns (title, package, stack text, first line time).
    pub fn finish(&mut self) -> Option<(String, Option<String>, String, i64)> {
        if self.lines.is_empty() {
            return None;
        }
        let lines = std::mem::take(&mut self.lines);
        let t0 = lines[0].t;
        let text: Vec<String> = lines.iter().map(|l| l.msg.clone()).collect();
        let stack = text.join("\n");
        let pkg = text.iter().find_map(|m| m.strip_prefix("Process: ").map(|r| r.split(',').next().unwrap_or("").trim().to_string()));
        let exception = text
            .iter()
            .find(|m| {
                let m = m.trim();
                !m.starts_with("FATAL") && !m.starts_with("Process:") && !m.starts_with("at ") && (m.contains("Exception") || m.contains("Error"))
            })
            .map(|m| m.split(':').next().unwrap_or(m).rsplit('.').next().unwrap_or(m).trim().to_string());
        let app_frame = text
            .iter()
            .filter_map(|m| m.trim().strip_prefix("at "))
            .find(|f| pkg.as_deref().map(|p| f.starts_with(p)).unwrap_or(false) || (!f.starts_with("android.") && !f.starts_with("java.") && !f.starts_with("kotlin.") && !f.starts_with("com.android.")))
            .and_then(|f| f.rsplit_once('(').map(|(_, loc)| loc.trim_end_matches(')').to_string()));
        let native = text.iter().any(|m| m.contains("*** *** ***") || m.contains("signal "));
        let title = match (exception, app_frame) {
            (Some(e), Some(loc)) => format!("{e} in {loc}"),
            (Some(e), None) => e,
            (None, _) if native => "Native crash".to_string(),
            _ => "App crashed".to_string(),
        };
        Some((title, pkg, stack, t0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_epoch_lines() {
        let l = parse("1764931200.123  1234  1250 E CheckoutVM: promo response is null").unwrap();
        assert_eq!(l.t, 1764931200123);
        assert_eq!(l.pid, 1234);
        assert_eq!(l.level, 'E');
        assert_eq!(l.tag, "CheckoutVM");
        assert_eq!(l.msg, "promo response is null");
        let l2 = parse("1764931200.500   99   99 I ActivityManager: ANR in dev.x (dev.x/.Main)").unwrap();
        assert_eq!(l2.tag, "ActivityManager");
        assert!(l2.msg.starts_with("ANR in"));
    }

    #[test]
    fn titles_a_java_crash() {
        let mut c = CrashCollector::default();
        for m in [
            "FATAL EXCEPTION: main",
            "Process: dev.phoneloop.demoshop, PID: 4242",
            "java.lang.NullPointerException: promo response is null",
            "\tat dev.phoneloop.demoshop.CheckoutViewModel.applyPromo(CheckoutViewModel.kt:48)",
            "\tat android.view.View.performClick(View.java:7659)",
        ] {
            c.push(LogLine { t: 1, pid: 4242, level: 'E', tag: "AndroidRuntime".into(), msg: m.into() });
        }
        let (title, pkg, _, _) = c.finish().unwrap();
        assert_eq!(title, "NullPointerException in CheckoutViewModel.kt:48");
        assert_eq!(pkg.as_deref(), Some("dev.phoneloop.demoshop"));
    }
}
