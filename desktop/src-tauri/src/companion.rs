//! The phone-side companion app: one-time setup over adb, and the live event socket (docs/PROTOCOL.md).

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};

use crate::adb::Adb;

pub const PKG: &str = "dev.phoneloop.companion";
const LINK_START: &str = "am start-foreground-service -n dev.phoneloop.companion/.KeepConnectedService -a dev.phoneloop.companion.LINK >/dev/null 2>&1";
pub const SERVICE: &str = "dev.phoneloop.companion/.LoopAccessibilityService";
const SERVICE_FULL: &str = "dev.phoneloop.companion/dev.phoneloop.companion.LoopAccessibilityService";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Missing,
    NeedsSetup,
    Ready,
}

pub async fn readiness(adb: &Adb, serial: &str) -> Readiness {
    let out = adb
        .shell(serial, &format!(
            "pm path {PKG} >/dev/null 2>&1 && echo installed; settings get secure enabled_accessibility_services; dumpsys package {PKG} | grep -c 'WRITE_SECURE_SETTINGS: granted=true'"
        ))
        .await
        .unwrap_or_default();
    if !out.contains("installed") {
        return Readiness::Missing;
    }
    let a11y = out.contains(SERVICE) || out.contains(SERVICE_FULL);
    let granted = out.lines().last().map(|l| l.trim() != "0").unwrap_or(false);
    if a11y && granted {
        Readiness::Ready
    } else {
        Readiness::NeedsSetup
    }
}

/// Installs the companion, grants WRITE_SECURE_SETTINGS and turns its accessibility service on.
pub async fn setup(adb: &Adb, serial: &str, apk: &Path) -> Result<()> {
    if readiness(adb, serial).await == Readiness::Missing {
        adb.install(serial, apk).await?;
    }
    adb.shell(serial, &format!("pm grant {PKG} android.permission.WRITE_SECURE_SETTINGS")).await?;
    // Android 13+: lets the "Connected to your computer" notification show. Older phones ignore it.
    let _ = adb.shell(serial, &format!("pm grant {PKG} android.permission.POST_NOTIFICATIONS")).await;
    // Battery managers (Samsung's above all) freeze background apps, which stops the event socket.
    // Exempt the companion; this also lets it start its link service from the background.
    let _ = adb
        .shell(
            serial,
            &format!(
                "cmd deviceidle whitelist +{PKG} >/dev/null 2>&1; cmd appops set {PKG} RUN_ANY_IN_BACKGROUND allow 2>/dev/null; \
                 am set-standby-bucket {PKG} active 2>/dev/null"
            ),
        )
        .await;
    let current = adb.shell(serial, "settings get secure enabled_accessibility_services").await.unwrap_or_default();
    let current = current.trim();
    if !current.contains(SERVICE) && !current.contains(SERVICE_FULL) {
        let list = if current.is_empty() || current == "null" { SERVICE.to_string() } else { format!("{current}:{SERVICE}") };
        adb.shell(serial, &format!("settings put secure enabled_accessibility_services '{list}'")).await?;
    }
    adb.shell(serial, "settings put secure accessibility_enabled 1").await?;
    // Give the system a moment to bind the service, then check.
    for _ in 0..10 {
        if readiness(adb, serial).await == Readiness::Ready {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    Err(anyhow!("the phone did not turn the PhoneLoop service on"))
}

type Waiters = Arc<Mutex<VecDeque<(String, oneshot::Sender<Value>)>>>;

/// A live connection to the companion socket. Reconnects by itself while `run` is alive.
#[derive(Clone)]
pub struct Companion {
    cmd_tx: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
    waiters: Waiters,
    pub connected: Arc<std::sync::atomic::AtomicBool>,
}

impl Default for Companion {
    fn default() -> Self {
        Self {
            cmd_tx: Arc::new(Mutex::new(None)),
            waiters: Arc::new(Mutex::new(VecDeque::new())),
            connected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }
}

impl Companion {
    pub fn is_connected(&self) -> bool {
        self.connected.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Sends `{"cmd":…}` and waits for the reply of type `reply_type`.
    pub async fn request(&self, cmd: Value, reply_type: &str, timeout: Duration) -> Result<Value> {
        let tx = self.cmd_tx.lock().clone().ok_or_else(|| anyhow!("PhoneLoop is not running on the phone"))?;
        let (otx, orx) = oneshot::channel();
        self.waiters.lock().push_back((reply_type.to_string(), otx));
        tx.send(format!("{cmd}\n")).map_err(|_| anyhow!("phone connection closed"))?;
        let v = tokio::time::timeout(timeout, orx).await.map_err(|_| anyhow!("the phone did not answer"))?.map_err(|_| anyhow!("phone connection closed"))?;
        if v.get("type").and_then(Value::as_str) == Some("error") {
            let msg = v.get("message").and_then(Value::as_str).unwrap_or("the phone could not do that");
            return Err(anyhow!(msg.to_string()));
        }
        Ok(v)
    }

    pub async fn tree(&self) -> Result<Value> {
        self.request(json!({"cmd":"tree"}), "tree", Duration::from_secs(4)).await
    }

    /// Connect-read loop. `on_event` gets every event line (not replies). Runs until the task is aborted.
    pub async fn run(self, adb: Adb, serial: String, on_event: impl Fn(Value) + Send + Sync + 'static) {
        adb.remove_forwards_to(&serial, "localabstract:phoneloop").await;
        loop {
            // The companion's link service keeps the app from being frozen while we are connected
            // (it stops by itself when we go away). Older companions don't have it: harmless.
            let _ = adb.shell(serial.as_str(), LINK_START).await;
            let port = match adb.forward(&serial, "localabstract:phoneloop").await {
                Ok(p) => p,
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    continue;
                }
            };
            if let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(("127.0.0.1", port))).await {
                let (rd, mut wr) = stream.into_split();
                let (tx, mut rx) = mpsc::unbounded_channel::<String>();
                *self.cmd_tx.lock() = Some(tx);
                let writer = tokio::spawn(async move {
                    while let Some(line) = rx.recv().await {
                        if wr.write_all(line.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
                let mut lines = BufReader::new(rd).lines();
                let mut got_any = false;
                // The hello comes at once; without it the app is stuck (or frozen), so try again soon.
                while let Ok(Ok(Some(line))) =
                    tokio::time::timeout(Duration::from_secs(if got_any { 45 } else { 6 }), lines.next_line()).await
                {
                    let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                    if !got_any {
                        got_any = true;
                        self.connected.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    let ty = v.get("type").and_then(Value::as_str).unwrap_or("").to_string();
                    let waiter = {
                        let mut w = self.waiters.lock();
                        // An "error" reply answers the oldest waiting command.
                        let i = if ty == "error" { if w.is_empty() { None } else { Some(0) } } else { w.iter().position(|(t, _)| *t == ty) };
                        i.and_then(|i| w.remove(i))
                    };
                    if let Some((_, otx)) = waiter {
                        let _ = otx.send(v);
                    } else {
                        on_event(v);
                    }
                }
                writer.abort();
                *self.cmd_tx.lock() = None;
                self.connected.store(false, std::sync::atomic::Ordering::Relaxed);
                self.waiters.lock().clear();
            }
            adb.remove_forward(&serial, port).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    /// Keeps the socket from idling out (the read loop drops a connection silent for 45 s).
    pub async fn keepalive(self) {
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            if let Some(tx) = self.cmd_tx.lock().clone() {
                let _ = tx.send("{\"cmd\":\"ping\"}\n".into());
            }
        }
    }
}
