//! One connected phone: its replay stream, companion events, logs, toggles and timeline.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use phoneloop_stream::{ControlEvent, Stream, StreamConfig};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::adb::Adb;
use crate::companion::{self, Companion, Readiness};
use crate::logcat::{self, Buffer, CrashCollector, LogLine};
use crate::model::{DeviceView, Event, Source, Toggles};
use crate::timeline::{describe_phone, PendingKind, Timeline};
use crate::util::now_ms;

pub const MAX_SIZE: u32 = 720;
pub const BIT_RATE: u32 = 2_500_000;

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub name: String,
    pub android: String,
    pub battery: Option<u8>,
    pub ip: Option<String>,
    pub status: String,
}

#[derive(Clone)]
pub struct Hooks {
    pub on_change: Arc<dyn Fn() + Send + Sync>,
    pub on_event: Arc<dyn Fn(&str, &Event) + Send + Sync>,
    pub on_crash: Arc<dyn Fn(String, Event) + Send + Sync>,
}

/// A screen recording the user started with Record; the task saves it when it stops.
pub struct Clip {
    pub started_ms: i64,
    pub stop: tokio::sync::watch::Sender<bool>,
    pub done: tokio::sync::oneshot::Receiver<Result<PathBuf, String>>,
}

pub struct Device {
    pub serial: String,
    pub adb: Adb,
    pub info: RwLock<Info>,
    pub timeline: Mutex<Timeline>,
    /// App logs (phone clock), last ~10 minutes.
    pub logs: Mutex<VecDeque<LogLine>>,
    pub stream: RwLock<Option<Arc<Stream>>>,
    pub companion: Companion,
    pub readiness: RwLock<String>,
    pub toggles: RwLock<Toggles>,
    pub saved_timeout: tokio::sync::Mutex<Option<String>>,
    pub foreground: RwLock<(Option<String>, Option<String>)>,
    pub app_pids: RwLock<HashSet<u32>>,
    /// Which app each logged pid belonged to, so a bug's log can keep only its own app.
    pub pid_pkg: Mutex<HashMap<u32, String>>,
    /// host_ms - phone_ms
    pub clock_offset: AtomicI64,
    pub events: broadcast::Sender<Event>,
    pub mirror_open: AtomicBool,
    pub clip: Mutex<Option<Clip>>,
    http: Mutex<crate::http_log::HttpLog>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    hooks: Hooks,
    last_log: Mutex<(String, i64, u32, i64)>,
    /// (tag, pid, phone ms) of the last error line, to fold multi-line stack traces into one event.
    last_err: Mutex<(String, u32, i64)>,
}

impl Device {
    pub fn new(serial: String, adb: Adb, hooks: Hooks) -> Arc<Self> {
        let (events, _) = broadcast::channel(512);
        Arc::new(Self {
            serial,
            adb,
            info: RwLock::new(Info { status: "online".into(), ..Default::default() }),
            timeline: Mutex::new(Timeline::default()),
            logs: Mutex::new(VecDeque::new()),
            stream: RwLock::new(None),
            companion: Companion::default(),
            readiness: RwLock::new("missing".into()),
            toggles: RwLock::new(Toggles::default()),
            saved_timeout: tokio::sync::Mutex::new(None),
            foreground: RwLock::new((None, None)),
            app_pids: RwLock::new(HashSet::new()),
            pid_pkg: Mutex::new(HashMap::new()),
            clock_offset: AtomicI64::new(0),
            events,
            mirror_open: AtomicBool::new(false),
            clip: Mutex::new(None),
            http: Mutex::new(Default::default()),
            tasks: Mutex::new(Vec::new()),
            hooks,
            last_log: Mutex::new((String::new(), 0, 0, 0)),
            last_err: Mutex::new((String::new(), 0, 0)),
        })
    }

    pub fn transport(&self) -> &'static str {
        if self.serial.starts_with("emulator-") {
            "emulator"
        } else if self.serial.contains(':') || self.serial.contains("_adb-tls-connect") {
            "wifi"
        } else {
            "usb"
        }
    }

    fn changed(&self) {
        (self.hooks.on_change)();
    }

    pub fn push(&self, source: Source, kind: &str, text: String, data: Value, level: Option<&str>) -> Event {
        let ev = self.timeline.lock().push(source, kind, text, data, level);
        self.publish(&ev);
        ev
    }

    fn push_at(&self, t: i64, source: Source, kind: &str, text: String, data: Value, level: Option<&str>) -> Event {
        let ev = self.timeline.lock().push_at(t, source, kind, text, data, level);
        self.publish(&ev);
        ev
    }

    fn publish(&self, ev: &Event) {
        let _ = self.events.send(ev.clone());
        (self.hooks.on_event)(&self.serial, ev);
        self.changed();
    }

    pub fn start(self: &Arc<Self>, server_jar: PathBuf, buffer_secs: u32) {
        let mut tasks = self.tasks.lock();
        let d = self.clone();
        tasks.push(tokio::spawn(async move { d.info_loop().await }));
        let d = self.clone();
        tasks.push(tokio::spawn(async move { d.companion_loop().await }));
        let d = self.clone();
        tasks.push(tokio::spawn(async move { d.logcat_loop().await }));
        let d = self.clone();
        tasks.push(tokio::spawn(async move { d.crash_loop().await }));
        let d = self.clone();
        tasks.push(tokio::spawn(async move { d.stream_loop(server_jar, buffer_secs).await }));
        let d = self.clone();
        tasks.push(tokio::spawn(async move { d.pid_loop().await }));
        let d = self.clone();
        tasks.push(tokio::spawn(d.companion.clone().keepalive()));
    }

    pub async fn stop(&self) {
        for t in self.tasks.lock().drain(..) {
            t.abort();
        }
        let s = self.stream.write().take();
        if let Some(s) = s {
            s.close().await;
        }
    }

    pub fn view(&self) -> DeviceView {
        let info = self.info.read().clone();
        let (fg, screen) = self.foreground.read().clone();
        let stream = self.stream.read().clone();
        let buffered = stream.as_ref().map(|s| (s.stats().buffer.span_us / 1_000_000) as u32).unwrap_or(0);
        DeviceView {
            serial: self.serial.clone(),
            name: if info.name.is_empty() { self.serial.clone() } else { info.name.clone() },
            android: info.android.clone(),
            battery: info.battery,
            transport: self.transport().into(),
            ip: info.ip.clone(),
            status: info.status.clone(),
            companion: self.readiness.read().clone(),
            recording: stream.as_ref().map(|s| s.is_alive()).unwrap_or(false),
            buffered: buffered.min(60),
            foreground: fg,
            screen,
            toggles: self.toggles.read().clone(),
            mirror_open: self.mirror_open.load(Ordering::Relaxed),
            clip_since: self.clip.lock().as_ref().map(|c| c.started_ms),
        }
    }

    // ---------------------------------------------------------------- info
    async fn info_loop(self: Arc<Self>) {
        loop {
            self.refresh_info().await;
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    }

    pub async fn refresh_info(&self) {
        let p = self
            .adb
            .getprops(&self.serial, &["ro.product.model", "ro.product.manufacturer", "ro.build.version.release", "ro.boot.qemu.avd_name", "ro.kernel.qemu.avd_name"])
            .await;
        let avd = p.get("ro.boot.qemu.avd_name").or(p.get("ro.kernel.qemu.avd_name")).filter(|s| !s.is_empty()).map(|s| s.replace('_', " "));
        let model = p.get("ro.product.model").cloned().unwrap_or_default();
        let name = avd.unwrap_or(model);
        let extra = self
            .adb
            .shell(&self.serial, "dumpsys battery 2>/dev/null | grep -m1 level; ip -f inet addr show wlan0 2>/dev/null | grep -m1 inet")
            .await
            .unwrap_or_default();
        let battery = extra.lines().find_map(|l| l.trim().strip_prefix("level:").and_then(|v| v.trim().parse::<u8>().ok()));
        let ip = extra
            .lines()
            .find_map(|l| l.trim().strip_prefix("inet ").map(|r| r.split('/').next().unwrap_or("").to_string()))
            .filter(|s| !s.is_empty());
        {
            let mut info = self.info.write();
            info.name = name;
            info.android = p.get("ro.build.version.release").cloned().unwrap_or_default();
            info.battery = battery;
            info.ip = ip;
        }
        let t = crate::toggles::read(&self.adb, &self.serial).await;
        *self.toggles.write() = t;
        self.changed();
    }

    // ----------------------------------------------------------- companion
    async fn companion_loop(self: Arc<Self>) {
        loop {
            let r = companion::readiness(&self.adb, &self.serial).await;
            if *self.readiness.read() != "setting_up" {
                *self.readiness.write() = match r {
                    Readiness::Missing => "missing",
                    Readiness::NeedsSetup => "needs_setup",
                    Readiness::Ready => "ready",
                }
                .into();
                self.changed();
            }
            if r == Readiness::Ready {
                let d = self.clone();
                let fg_task = tokio::spawn({
                    let d = self.clone();
                    async move { d.foreground_fallback_loop().await }
                });
                self.companion.clone().run(self.adb.clone(), self.serial.clone(), move |v| d.on_companion(v)).await;
                fg_task.abort();
            } else {
                // No companion: still learn the foreground app from dumpsys.
                let d = self.clone();
                let fg_task = tokio::spawn(async move { d.foreground_fallback_loop().await });
                tokio::time::sleep(Duration::from_secs(8)).await;
                fg_task.abort();
            }
        }
    }

    fn on_companion(self: &Arc<Self>, v: Value) {
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        let phone_t = v.get("t").and_then(Value::as_i64).unwrap_or(0);
        match ty {
            "hello" => {
                if phone_t > 0 {
                    let off = now_ms() - phone_t;
                    // Only correct real clock drift; small differences are transfer time.
                    self.clock_offset.store(if off.abs() > 800 { off } else { 0 }, Ordering::Relaxed);
                }
                self.changed();
                return;
            }
            "pong" | "status" | "tree" | "keyboard" => return,
            _ => {}
        }
        let t = if phone_t > 0 { phone_t + self.clock_offset.load(Ordering::Relaxed) } else { now_ms() };
        let pkg = v.get("pkg").and_then(Value::as_str).map(str::to_string);
        if ty == "screen" {
            let screen = v.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()).or(v.get("screen").and_then(Value::as_str)).map(|s| crate::timeline::friendly_screen(pkg.as_deref().unwrap_or(""), s));
            let changed_pkg = { self.foreground.read().0 != pkg };
            *self.foreground.write() = (pkg.clone(), screen);
            if changed_pkg {
                if let Some(p) = pkg.clone() {
                    let d = self.clone();
                    tokio::spawn(async move {
                        let set = pidof(&d.adb, &d.serial, &p).await;
                        d.set_app_pids(&p, set);
                    });
                }
            }
        }
        if ty == "scroll" && self.timeline.lock().merge_scroll(t) {
            return;
        }
        let attributed = match ty {
            "tap" | "long_press" => self.timeline.lock().take_attribution(t, true),
            "text" => self.timeline.lock().take_attribution(t, false),
            _ => None,
        };
        let Some((source, kind, text)) = describe_phone(&v, attributed.as_ref()) else { return };
        let field = v.get("field").and_then(Value::as_str).unwrap_or("").to_string();
        if kind == "text" {
            // Some keyboards report one burst of typing as several changes: keep it one step.
            let merged = self.timeline.lock().merge_text(t, &field, source, &text, &v);
            if let Some(ev) = merged {
                self.publish(&ev);
                return;
            }
        }
        let ev = self.push_at(t, source, &kind, text, v, None);
        if kind == "scroll" {
            self.timeline.lock().note_scroll(t, ev.id);
        } else if kind == "text" {
            self.timeline.lock().note_text(t, ev.id, &field);
        }
    }

    async fn foreground_fallback_loop(self: Arc<Self>) {
        // This loop is restarted every few seconds while the companion is missing, so "what was on
        // screen" lives on the device, not here, or every restart would log the same screen again.
        loop {
            if !self.companion.is_connected() {
                let out = self
                    .adb
                    .shell(&self.serial, "dumpsys activity activities 2>/dev/null | grep -m1 -E 'topResumedActivity|mResumedActivity'")
                    .await
                    .unwrap_or_default();
                if let Some(comp) = out.split_whitespace().find(|w| w.contains('/')) {
                    let comp = comp.trim_end_matches('}').to_string();
                    let (pkg, act) = comp.split_once('/').unwrap_or((&comp, ""));
                    let short = crate::timeline::friendly_screen(pkg, act.rsplit('.').next().unwrap_or(act));
                    let same = { *self.foreground.read() == (Some(pkg.to_string()), Some(short.clone())) };
                    if !same {
                        *self.foreground.write() = (Some(pkg.to_string()), Some(short.clone()));
                        let set = pidof(&self.adb, &self.serial, pkg).await;
                        self.set_app_pids(pkg, set);
                        self.push(Source::Phone, "screen", format!("Opened {short}"), json!({"pkg": pkg, "screen": short}), None);
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    async fn pid_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(4)).await;
            let pkg = self.foreground.read().0.clone();
            if let Some(p) = pkg {
                if !p.contains("launcher") {
                    let set = pidof(&self.adb, &self.serial, &p).await;
                    if !set.is_empty() {
                        self.set_app_pids(&p, set);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------- logcat
    async fn logcat_loop(self: Arc<Self>) {
        loop {
            let d = self.clone();
            logcat::stream(&self.adb, &self.serial, Buffer::Main, move |l| d.on_log(l)).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    fn set_app_pids(&self, pkg: &str, set: HashSet<u32>) {
        // The home screen is not "the app": its log stays out (Samsung's is very chatty).
        if pkg.contains("launcher") {
            return;
        }
        {
            let mut m = self.pid_pkg.lock();
            if m.len() > 500 {
                m.clear();
            }
            for pid in &set {
                m.insert(*pid, pkg.to_string());
            }
        }
        *self.app_pids.write() = set;
    }

    fn on_log(&self, l: LogLine) {
        let offset = self.clock_offset.load(Ordering::Relaxed);
        if l.tag == "ActivityManager" && l.msg.starts_with("ANR in ") {
            let pkg = l.msg[7..].split_whitespace().next().unwrap_or("").to_string();
            let ev = self.push_at(l.t + offset, Source::Crash, "anr", format!("App not responding: {pkg}"), json!({"pkg": pkg, "detail": l.msg}), Some("error"));
            (self.hooks.on_crash)(self.serial.clone(), ev);
            return;
        }
        if !self.app_pids.read().contains(&l.pid) {
            return;
        }
        {
            let mut logs = self.logs.lock();
            logs.push_back(l.clone());
            let cutoff = l.t - 10 * 60 * 1000;
            while logs.len() > 20000 || logs.front().map(|x| x.t < cutoff).unwrap_or(false) {
                logs.pop_front();
            }
        }
        let call = self.http.lock().feed(l.pid, l.t, &l.msg);
        if let Some(c) = call {
            let data = json!({"method": c.method, "url": c.url, "host": c.host(), "path": c.path(), "status": c.status, "ms": c.ms, "error": c.error, "ok": c.ok()});
            self.push_at(l.t + offset, Source::Net, "http", c.text(), data, if c.ok() { None } else { Some("error") });
            return;
        }
        if (l.level == 'E' || l.level == 'F') && !is_framework_noise(&l.tag) {
            {
                // A stack trace is logged as many lines with the same tag and pid in the same instant.
                // Only its first line becomes an event; the full text stays in the app log.
                let mut le = self.last_err.lock();
                let follow = le.0 == l.tag && le.1 == l.pid && (l.t - le.2).abs() <= 60;
                *le = (l.tag.clone(), l.pid, l.t);
                if follow {
                    return;
                }
            }
            let key = format!("{}:{}", l.tag, l.msg);
            {
                let mut last = self.last_log.lock();
                let sec = l.t / 1000;
                if last.0 == key && l.t - last.1 < 2000 {
                    return;
                }
                if last.3 == sec {
                    if last.2 >= 3 {
                        return;
                    }
                    last.2 += 1;
                } else {
                    last.2 = 1;
                    last.3 = sec;
                }
                last.0 = key;
                last.1 = l.t;
            }
            self.push_at(
                l.t + offset,
                Source::Log,
                "log",
                format!("{}: {}", l.tag, crate::util::truncate(&l.msg, 90)),
                json!({"tag": l.tag, "msg": l.msg, "pid": l.pid, "level": l.level.to_string()}),
                Some("error"),
            );
        }
    }

    async fn crash_loop(self: Arc<Self>) {
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, BufReader};
        loop {
            let since = logcat::since_now(&self.adb, &self.serial).await;
            let floor_ms = if since == "1" { 0 } else { since.split('.').next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0) * 1000 };
            let mut c = crate::util::command(&self.adb.path);
            c.args(["-s", &self.serial, "logcat", "-v", "epoch", "-b", "crash", "-T", &since]);
            c.stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null());
            if let Ok(mut child) = c.spawn() {
                if let Some(out) = child.stdout.take() {
                    let mut lines = BufReader::new(out).lines();
                    let mut col = CrashCollector::default();
                    loop {
                        match tokio::time::timeout(Duration::from_millis(500), lines.next_line()).await {
                            Ok(Ok(Some(line))) => {
                                if let Some(l) = logcat::parse(&line).filter(|l| l.t >= floor_ms) {
                                    if l.msg.starts_with("FATAL EXCEPTION") && !col.is_empty() {
                                        self.flush_crash(&mut col);
                                    }
                                    col.push(l);
                                }
                            }
                            Ok(_) => break,
                            Err(_) => {
                                if !col.is_empty() {
                                    self.flush_crash(&mut col);
                                }
                            }
                        }
                    }
                }
                let _ = child.kill().await;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    fn flush_crash(&self, col: &mut CrashCollector) {
        let Some((title, pkg, stack, t0)) = col.finish() else { return };
        let offset = self.clock_offset.load(Ordering::Relaxed);
        let ev = self.push_at(t0 + offset, Source::Crash, "crash", format!("Crash: {title}"), json!({"title": title, "pkg": pkg, "stack": stack}), Some("error"));
        (self.hooks.on_crash)(self.serial.clone(), ev);
    }

    // ------------------------------------------------------------- stream
    async fn stream_loop(self: Arc<Self>, server_jar: PathBuf, buffer_secs: u32) {
        let mut wait = 2u64;
        loop {
            let alive = self.stream.read().as_ref().map(|s| s.is_alive()).unwrap_or(false);
            if !alive {
                let old = self.stream.write().take();
                if let Some(old) = old {
                    old.close().await;
                }
                let mut cfg = StreamConfig::new(self.adb.path.clone(), server_jar.clone(), self.serial.clone());
                cfg.max_size = MAX_SIZE;
                cfg.bit_rate = BIT_RATE;
                cfg.max_fps = 30;
                cfg.buffer_secs = buffer_secs;
                cfg.control = true;
                match Stream::start(cfg).await {
                    Ok(s) => {
                        *self.stream.write() = Some(Arc::new(s));
                        wait = 2;
                        self.changed();
                    }
                    Err(e) => {
                        eprintln!("[{}] replay stream failed: {e:#}", self.serial);
                        wait = (wait * 2).min(30);
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    }

    pub fn stream(&self) -> Option<Arc<Stream>> {
        self.stream.read().clone()
    }

    /// Sends input from the mirror window or an AI tool, and remembers it so the phone's report of
    /// the same action is labelled with the right source.
    pub async fn input(&self, ev: ControlEvent, source: Source) -> anyhow::Result<()> {
        let s = self.stream().ok_or_else(|| anyhow::anyhow!("the phone's video is not running yet"))?;
        match &ev {
            ControlEvent::Touch { action: phoneloop_stream::TouchAction::Up, .. } => {
                self.timeline.lock().expect(source, PendingKind::Tap, 1200);
            }
            ControlEvent::Text(_) => self.timeline.lock().expect(source, PendingKind::Type, 2500),
            ControlEvent::SetClipboard { text, paste: true } => {
                self.timeline.lock().expect(source, PendingKind::Paste(text.clone()), 2500);
            }
            ControlEvent::Key { keycode, action: phoneloop_stream::KeyAction::Down, .. } if source == Source::Computer => {
                let name = match keycode {
                    3 => Some("Pressed Home"),
                    4 => Some("Pressed Back"),
                    187 => Some("Opened recent apps"),
                    _ => None,
                };
                if let Some(n) = name {
                    self.push(source, "key", n.to_string(), json!({"keycode": keycode}), None);
                }
            }
            ControlEvent::BackOrScreenOn if source == Source::Computer => {
                self.push(source, "key", "Pressed Back".into(), json!({"keycode": 4}), None);
            }
            ControlEvent::RotateDevice => {
                self.push(source, "key", "Rotated the phone".into(), Value::Null, None);
            }
            _ => {}
        }
        s.control(ev).await
    }
}

pub async fn pidof(adb: &Adb, serial: &str, pkg: &str) -> HashSet<u32> {
    adb.shell(serial, &format!("pidof {pkg}"))
        .await
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect()
}

/// Graphics/IME/framework tags that log "errors" in every healthy app. Kept in the app log, not shown
/// as activity.
pub(crate) fn is_framework_noise(tag: &str) -> bool {
    const NOISE: &[&str] = &[
        "OpenGLRenderer", "FrameTracker", "FrameEvents", "EGL_emulation", "libEGL", "HostConnection", "Gralloc4", "gralloc4",
        "AdrenoGLES", "AdrenoGLES-0", "chatty", "ViewRootImpl", "InsetsController", "ImeTracker", "HWUI", "SurfaceComposerClient",
        "BLASTBufferQueue", "TransactionExecutor", "Choreographer", "ion", "qdgralloc", "libc", "EGL", "Surface", "SurfaceView",
        "ResourcesManager", "ziparchive", "nativeloader", "VRI", "AutofillManager", "TextClassifier", "cutils-trace",
        "InputMethodManager", "InputMethodManager_LC", "InsetsSourceConsumer", "SurfaceControl", "BufferQueueProducer",
        "DecorView", "ScrollIdentify", "MSHandlerLifeCycle", "NativeCustomFrequencyManager", "IDS_TAG", "WindowOnBackDispatcher",
        "InputTransport", "AssistStructure", "BLASTBufferQueue_Java", "InteractionJankMonitor", "InputMethodManagerUtils",
        "RemoteInputConnectionImpl", "ImeFocusController", "ScrollView", "CompatChangeReporter", "DesktopModeFlags",
        "ProfileInstaller", "WindowManager", "ViewConfiguration", "SecTileUtils", "Toast", "ImeBackAnimationController",
    ];
    NOISE.contains(&tag) || tag.starts_with("VRI[")
}
