//! Thin async wrapper around the adb executable.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};

use crate::util::{command, run_output};

/// What adb prints when its server vanished or was swapped under the command
/// (for example another tool with a different adb version restarted it).
const HICCUPS: &[&str] = &[
    "protocol fault",
    "connection reset",
    "cannot connect to daemon",
    "daemon not running",
    "failed to check server version",
    "server version",
];

pub fn is_hiccup(out: &str) -> bool {
    let low = out.to_lowercase();
    HICCUPS.iter().any(|h| low.contains(h))
}

#[derive(Clone, Debug)]
pub struct Adb {
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ListedDevice {
    pub serial: String,
    pub state: String,
    pub props: HashMap<String, String>,
}

impl Adb {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub async fn run(&self, args: &[&str], timeout_s: u64) -> Result<(bool, String)> {
        let mut c = command(&self.path);
        c.args(args);
        run_output(c, Duration::from_secs(timeout_s)).await
    }

    pub async fn run_s(&self, serial: &str, args: &[&str], timeout_s: u64) -> Result<(bool, String)> {
        let mut all = vec!["-s", serial];
        all.extend_from_slice(args);
        self.run(&all, timeout_s).await
    }

    /// `adb -s serial shell <cmd>` → stdout (trimmed). Errors on non-zero exit only when adb itself failed.
    pub async fn shell(&self, serial: &str, cmd: &str) -> Result<String> {
        let (ok, out) = self.run_s(serial, &["shell", cmd], 20).await?;
        if !ok && out.contains("error:") {
            bail!(out.trim().to_string());
        }
        Ok(out.trim_end().to_string())
    }

    pub async fn shell_t(&self, serial: &str, cmd: &str, timeout_s: u64) -> Result<String> {
        let (_, out) = self.run_s(serial, &["shell", cmd], timeout_s).await?;
        Ok(out.trim_end().to_string())
    }

    pub async fn start_server(&self) {
        let _ = self.run(&["start-server"], 30).await;
    }

    pub async fn restart_server(&self) {
        let _ = self.run(&["kill-server"], 25).await;
        let _ = self.run(&["start-server"], 30).await;
    }

    pub async fn devices(&self) -> Result<Vec<ListedDevice>> {
        let (_, out) = self.run(&["devices", "-l"], 10).await?;
        Ok(parse_devices(&out))
    }

    pub async fn getprops(&self, serial: &str, keys: &[&str]) -> HashMap<String, String> {
        let cmd = keys.iter().map(|k| format!("echo \"{k}=$(getprop {k})\"")).collect::<Vec<_>>().join(";");
        let mut map = HashMap::new();
        if let Ok(out) = self.shell(serial, &cmd).await {
            for line in out.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    map.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
        map
    }

    pub async fn screencap_png(&self, serial: &str) -> Result<Vec<u8>> {
        let mut c = command(&self.path);
        c.args(["-s", serial, "exec-out", "screencap", "-p"]);
        c.stdin(std::process::Stdio::null());
        let out = tokio::time::timeout(Duration::from_secs(15), c.output())
            .await
            .map_err(|_| anyhow!("screenshot timed out"))??;
        if out.stdout.len() < 100 || &out.stdout[1..4] != b"PNG" {
            bail!("screenshot failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(out.stdout)
    }

    pub async fn install(&self, serial: &str, apk: &Path) -> Result<()> {
        let p = apk.to_string_lossy().to_string();
        let (ok, out) = self.run_s(serial, &["install", "-r", "-d", "-g", &p], 180).await?;
        if !ok || !out.contains("Success") {
            if out.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE") {
                bail!("install failed: the phone has a copy of this app signed with a different key. Uninstall it first (that deletes its data), then install again.");
            }
            bail!("install failed: {}", out.lines().last().unwrap_or("").trim());
        }
        Ok(())
    }

    /// Forwards a free local TCP port to a device socket and returns the port.
    pub async fn forward(&self, serial: &str, remote: &str) -> Result<u16> {
        let (ok, out) = self.run_s(serial, &["forward", "tcp:0", remote], 10).await?;
        if !ok {
            bail!("forward failed: {}", out.trim());
        }
        out.trim().lines().last().unwrap_or("").trim().parse::<u16>().map_err(|_| anyhow!("forward gave no port: {out}"))
    }

    /// Removes forwards to `remote` left behind by an earlier run that did not shut down cleanly.
    pub async fn remove_forwards_to(&self, serial: &str, remote: &str) {
        let Ok((_, out)) = self.run(&["forward", "--list"], 5).await else { return };
        for line in out.lines() {
            // "<serial> tcp:<port> <remote>"; the serial itself can hold a space ("adb-… (2)._adb-tls-connect._tcp").
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() >= 3 && f[..f.len() - 2].join(" ") == serial && f[f.len() - 1] == remote {
                if let Some(port) = f[f.len() - 2].strip_prefix("tcp:").and_then(|p| p.parse::<u16>().ok()) {
                    self.remove_forward(serial, port).await;
                }
            }
        }
    }

    pub async fn remove_forward(&self, serial: &str, port: u16) {
        let _ = self.run_s(serial, &["forward", "--remove", &format!("tcp:{port}")], 5).await;
    }

    /// `adb pair`, retried after a server restart when the server let it down. A real refusal
    /// (wrong code, the phone left its pairing screen) is not retried.
    pub async fn pair(&self, addr: &str, code: &str) -> (bool, String) {
        let mut last = String::new();
        for _ in 0..3 {
            let out = self.run(&["pair", addr, code], 45).await.map(|o| o.1).unwrap_or_else(|e| e.to_string());
            if out.contains("Successfully paired") {
                return (true, out);
            }
            if !is_hiccup(&out) {
                return (false, out);
            }
            last = out;
            self.restart_server().await;
        }
        (false, last)
    }

    pub async fn connect(&self, addr: &str) -> (bool, String) {
        let mut last = String::new();
        for _ in 0..3 {
            let out = self.run(&["connect", addr], 30).await.map(|o| o.1).unwrap_or_else(|e| e.to_string());
            let low = out.to_lowercase();
            if low.contains("connected") && !low.contains("cannot") && !low.contains("failed") {
                return (true, out);
            }
            if !is_hiccup(&out) {
                return (false, out);
            }
            last = out;
            self.restart_server().await;
        }
        (false, last)
    }

    pub async fn disconnect(&self, addr: &str) {
        let _ = self.run(&["disconnect", addr], 10).await;
    }

    /// adb's own mDNS view: lines "name  _adb-tls-pairing._tcp  ip:port".
    pub async fn mdns_services(&self) -> Vec<(String, String, String)> {
        let out = self.run(&["mdns", "services"], 8).await.map(|o| o.1).unwrap_or_default();
        parse_mdns(&out)
    }
}

const STATES: &[&str] = &[
    "device", "offline", "unauthorized", "authorizing", "connecting", "recovery", "rescue", "sideload", "bootloader", "host", "unknown", "detached", "no",
];

/// `adb devices -l`. A phone found over Wi-Fi can have a space in its name: Android adds " (2)" when
/// it advertises again while the old name is still remembered ("adb-RZ…-Q7tLm2 (2)._adb-tls-connect._tcp").
/// So the serial is everything before the first state word, not just the first word.
pub fn parse_devices(out: &str) -> Vec<ListedDevice> {
    let mut list = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('*') || line.starts_with("List of devices") {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some(i) = words.iter().skip(1).position(|w| STATES.contains(w)).map(|i| i + 1) else { continue };
        let state = if words[i] == "no" { "no permissions" } else { words[i] };
        let mut props = HashMap::new();
        for p in &words[i + 1..] {
            if let Some((k, v)) = p.split_once(':') {
                props.insert(k.to_string(), v.to_string());
            }
        }
        list.push(ListedDevice { serial: words[..i].join(" "), state: state.to_string(), props });
    }
    list
}

/// `adb mdns services`: "name<TAB>type<TAB>ip:port". The name can hold a space, so read from the right.
pub fn parse_mdns(out: &str) -> Vec<(String, String, String)> {
    out.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            if p.len() < 3 {
                return None;
            }
            let (addr, ty) = (p[p.len() - 1], p[p.len() - 2]);
            ty.contains("_adb-tls").then(|| (p[..p.len() - 2].join(" "), ty.trim_end_matches('.').to_string(), addr.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn devices_with_a_space_in_the_wifi_name() {
        let out = "List of devices attached\n\
adb-R5CX12AB34Z-Q7tLm2 (2)._adb-tls-connect._tcp device product:a54xnsxx model:SM_A546E device:a54x transport_id:2\n\
emulator-5554          device product:sdk_gphone64_arm64 model:sdk_gphone64_arm64 device:emu64a transport_id:1\n\
R5CX12AB34Z            unauthorized usb:1-1 transport_id:3\n\n";
        let l = parse_devices(out);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].serial, "adb-R5CX12AB34Z-Q7tLm2 (2)._adb-tls-connect._tcp");
        assert_eq!(l[0].state, "device");
        assert_eq!(l[0].props.get("model").map(String::as_str), Some("SM_A546E"));
        assert_eq!(l[1].serial, "emulator-5554");
        assert_eq!(l[2].state, "unauthorized");
    }

    #[test]
    fn mdns_with_a_space_in_the_name() {
        let out = "List of discovered mdns services\n\
adb-R5CX12AB34Z-Q7tLm2 (2)\t_adb-tls-connect._tcp\t192.168.1.20:35995\n\
adb-R5CX12AB34Z-Q7tLm2\t_adb-tls-connect._tcp\t192.168.1.20:34247\n";
        let m = parse_mdns(out);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0], ("adb-R5CX12AB34Z-Q7tLm2 (2)".into(), "_adb-tls-connect._tcp".into(), "192.168.1.20:35995".into()));
        assert_eq!(m[1].2, "192.168.1.20:34247");
    }
}
