//! Owns every connected phone, bugs, pairing and the state the UI renders.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};

use crate::adb::Adb;
use crate::bugs::BugStore;
use crate::device::{Clip, Device, Hooks};
use crate::model::{AiView, BugSummary, Event, PairingView, Source, StateView};
use crate::util::{captures_dir, now_ms, stamp};

pub struct Paths {
    pub server_jar: PathBuf,
    pub companion_apk: PathBuf,
    pub demoshop_apk: PathBuf,
}

pub type Emit = Arc<dyn Fn(&StateView) + Send + Sync>;
pub type EmitEvent = Arc<dyn Fn(&str, &Event) + Send + Sync>;
pub type Notify = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub struct Manager {
    pub adb: Adb,
    pub paths: Paths,
    pub devices: RwLock<HashMap<String, Arc<Device>>>,
    pub unauthorized: RwLock<Vec<String>>,
    pub active: RwLock<Option<String>>,
    pub bugs: BugStore,
    pub pairing: RwLock<Option<PairingView>>,
    pair_task: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    /// adb serial → the phone's hardware serial, to spot one phone connected twice.
    hw_ids: Mutex<HashMap<String, String>>,
    pub ai: RwLock<AiView>,
    pub busy: RwLock<Option<String>>,
    pub buffer_secs: u32,
    dirty: AtomicBool,
    emit: Emit,
    emit_event: EmitEvent,
    pub notify: Notify,
    last_auto: Mutex<HashMap<String, i64>>,
    me: RwLock<std::sync::Weak<Manager>>,
}

impl Manager {
    pub fn new(adb: Adb, paths: Paths, emit: Emit, emit_event: EmitEvent, notify: Notify) -> Arc<Self> {
        let m = Arc::new(Self {
            adb,
            paths,
            devices: RwLock::new(HashMap::new()),
            unauthorized: RwLock::new(Vec::new()),
            active: RwLock::new(None),
            bugs: BugStore::load(),
            pairing: RwLock::new(None),
            pair_task: Mutex::new(None),
            hw_ids: Mutex::new(HashMap::new()),
            ai: RwLock::new(AiView::default()),
            busy: RwLock::new(None),
            buffer_secs: 60,
            dirty: AtomicBool::new(true),
            emit,
            emit_event,
            notify,
            last_auto: Mutex::new(HashMap::new()),
            me: RwLock::new(std::sync::Weak::new()),
        });
        *m.me.write() = Arc::downgrade(&m);
        m
    }

    fn me(&self) -> Arc<Manager> {
        self.me.read().upgrade().expect("manager alive")
    }

    pub fn mark(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn start(self: &Arc<Self>) {
        let m = self.clone();
        tokio::spawn(async move {
            m.adb.start_server().await;
            loop {
                m.poll().await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        let m = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if m.dirty.swap(false, Ordering::Relaxed) {
                    let s = m.state();
                    (m.emit)(&s);
                }
            }
        });
        // Live buffer counter in the UI while the replay fills up.
        let m = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if m.devices.read().values().any(|d| d.view().buffered < 60) {
                    m.mark();
                }
            }
        });
    }

    async fn poll(self: &Arc<Self>) {
        let Ok(mut list) = self.adb.devices().await else { return };
        // PHONELOOP_ONLY=<serial,…>: only these phones (a demo recording that must not show anyone's own phone).
        if let Ok(only) = std::env::var("PHONELOOP_ONLY") {
            let only: Vec<&str> = only.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            if !only.is_empty() {
                list.retain(|d| only.contains(&d.serial.as_str()));
            }
        }
        let online: Vec<String> = list.iter().filter(|d| d.state == "device").map(|d| d.serial.clone()).collect();
        let online = self.one_per_phone(online).await;
        let unauthorized: Vec<String> = list.iter().filter(|d| d.state == "unauthorized").map(|d| d.serial.clone()).collect();
        let mut changed = *self.unauthorized.read() != unauthorized;
        *self.unauthorized.write() = unauthorized;

        let gone: Vec<Arc<Device>> = {
            let mut devs = self.devices.write();
            let gone_keys: Vec<String> = devs.keys().filter(|k| !online.contains(k)).cloned().collect();
            gone_keys.iter().filter_map(|k| devs.remove(k)).collect()
        };
        for d in gone {
            changed = true;
            d.stop().await;
        }
        for serial in online {
            if self.devices.read().contains_key(&serial) {
                continue;
            }
            changed = true;
            let dev = Device::new(serial.clone(), self.adb.clone(), self.hooks());
            dev.start(self.paths.server_jar.clone(), self.buffer_secs);
            self.devices.write().insert(serial, dev);
        }
        {
            let devs = self.devices.read();
            let mut active = self.active.write();
            if active.as_ref().map(|a| !devs.contains_key(a)).unwrap_or(true) {
                let mut keys: Vec<&String> = devs.keys().collect();
                keys.sort();
                *active = keys.first().map(|s| s.to_string());
                changed = true;
            }
        }
        if changed {
            self.mark();
        }
    }

    /// One phone can be in `adb devices` more than once (USB and Wi-Fi, or adb's mDNS name and an
    /// ip:port connect). Keep one connection per phone, so it isn't recorded and listed twice.
    async fn one_per_phone(&self, online: Vec<String>) -> Vec<String> {
        let mut keyed: Vec<(String, String)> = Vec::new();
        for serial in online {
            let cached = self.hw_ids.lock().get(&serial).cloned();
            let hw = match cached {
                Some(h) => h,
                None => {
                    let h = match crate::pairing::hw_serial_from_name(&serial) {
                        Some(h) => h,
                        None => self.adb.shell(&serial, "getprop ro.serialno").await.map(|s| s.trim().to_string()).unwrap_or_default(),
                    };
                    if h.is_empty() {
                        serial.clone() // ask again next time
                    } else {
                        self.hw_ids.lock().insert(serial.clone(), h.clone());
                        h
                    }
                }
            };
            keyed.push((hw, serial));
        }
        let current = self.devices.read();
        let mut keep: Vec<String> = Vec::new();
        for (hw, _) in &keyed {
            if keep.iter().any(|k| keyed.iter().any(|(h, s)| s == k && h == hw)) {
                continue;
            }
            let mut same: Vec<&String> = keyed.iter().filter(|(h, _)| h == hw).map(|(_, s)| s).collect();
            // Best connection first; on a tie, the one already in use (no restart).
            same.sort_by_key(|s| (crate::pairing::connection_rank(s), !current.contains_key(*s), (*s).clone()));
            keep.push(same[0].clone());
        }
        keep
    }

    fn hooks(&self) -> Hooks {
        let m1 = self.me();
        let m2 = self.me();
        let m3 = self.me();
        Hooks {
            on_change: Arc::new(move || m1.mark()),
            on_event: Arc::new(move |serial, ev| (m2.emit_event)(serial, ev)),
            on_crash: Arc::new(move |serial, ev| m3.on_crash(serial, ev)),
        }
    }

    /// A crash or ANR: save the bug automatically, a moment later so the crash screen is in the video.
    fn on_crash(&self, serial: String, ev: Event) {
        {
            let mut last = self.last_auto.lock();
            let prev = last.get(&serial).copied().unwrap_or(0);
            if now_ms() - prev < 15_000 {
                return;
            }
            last.insert(serial.clone(), now_ms());
        }
        let m = self.me();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(2500)).await;
            if let Ok(dev) = m.device(Some(&serial)) {
                match m.bugs.capture(&dev, m.buffer_secs, true).await {
                    Ok(b) => {
                        (m.notify)("Crash saved", &format!("{} · the last minute is saved", ev.text.trim_start_matches("Crash: ")));
                        let _ = b;
                    }
                    Err(e) => eprintln!("auto capture failed: {e:#}"),
                }
                m.mark();
            }
        });
    }

    pub fn device(&self, serial: Option<&str>) -> Result<Arc<Device>> {
        let devs = self.devices.read();
        if let Some(s) = serial.filter(|s| !s.is_empty()) {
            return devs.get(s).cloned().ok_or_else(|| anyhow!("phone {s} is not connected"));
        }
        if let Some(a) = self.active.read().as_ref() {
            if let Some(d) = devs.get(a) {
                return Ok(d.clone());
            }
        }
        devs.values().next().cloned().ok_or_else(|| anyhow!("no phone is connected"))
    }

    pub fn state(&self) -> StateView {
        let devs = self.devices.read();
        let mut devices: Vec<_> = devs.values().map(|d| d.view()).collect();
        for s in self.unauthorized.read().iter() {
            devices.push(crate::model::DeviceView {
                serial: s.clone(),
                name: s.clone(),
                android: String::new(),
                battery: None,
                transport: if s.contains(':') { "wifi".into() } else { "usb".into() },
                ip: None,
                status: "unauthorized".into(),
                companion: "missing".into(),
                recording: false,
                buffered: 0,
                foreground: None,
                screen: None,
                toggles: Default::default(),
                mirror_open: false,
                clip_since: None,
            });
        }
        devices.sort_by(|a, b| a.serial.cmp(&b.serial));
        let active = self.active.read().clone();
        let recent = active.as_ref().and_then(|a| devs.get(a)).map(|d| d.timeline.lock().last(60)).unwrap_or_default();
        StateView {
            devices,
            active,
            recent,
            bugs: self.bugs.list().into_iter().take(30).collect(),
            ai: self.ai.read().clone(),
            pairing: self.pairing.read().clone(),
            buffer_secs: self.buffer_secs,
            busy: self.busy.read().clone(),
        }
    }

    pub fn set_active(&self, serial: &str) {
        if self.devices.read().contains_key(serial) {
            *self.active.write() = Some(serial.to_string());
            self.mark();
        }
    }

    // ------------------------------------------------------------ actions
    pub async fn capture_bug(&self, serial: Option<&str>, auto: bool) -> Result<BugSummary> {
        let dev = self.device(serial)?;
        *self.busy.write() = Some("Saving the last minute…".into());
        self.mark();
        let r = self.bugs.capture(&dev, self.buffer_secs, auto).await;
        *self.busy.write() = None;
        self.mark();
        r
    }

    pub async fn screenshot(&self, serial: Option<&str>) -> Result<(PathBuf, Vec<u8>)> {
        let dev = self.device(serial)?;
        let png = self.adb.screencap_png(&dev.serial).await?;
        let path = captures_dir().join(format!("Screenshot {}.png", stamp()));
        std::fs::write(&path, &png)?;
        dev.push(Source::Computer, "capture", "Took a screenshot".into(), json!({"file": path}), None);
        Ok((path, png))
    }

    /// Starts recording the phone's screen (from the latest keyframe) until [`Manager::record_stop`],
    /// the stream ends, or the size/length cap. Saved as an MP4 in Captures.
    pub fn record_start(&self, serial: Option<&str>) -> Result<()> {
        const MAX_MS: i64 = 20 * 60_000;
        const MAX_BYTES: usize = 400 << 20;
        let dev = self.device(serial)?;
        let mut slot = dev.clip.lock();
        if slot.is_some() {
            return Ok(());
        }
        let stream = dev.stream().ok_or_else(|| anyhow!("the phone's video is not running yet"))?;
        let (mut pkts, mut rx) = stream.subscribe_with_snapshot();
        let (stop, mut stop_rx) = tokio::sync::watch::channel(false);
        let (done_tx, done) = tokio::sync::oneshot::channel();
        let started = now_ms();
        // The snapshot starts at the latest keyframe, which may be long ago on a still screen: the
        // file starts at "now" (the lead is squeezed to a moment), in the stream's own clock.
        let at_pts = |p: &phoneloop_stream::Packet, host_ms: i64| p.pts_us + ((host_ms - p.host_ms).max(0) as u64) * 1000;
        let window_start = pkts.iter().rev().find(|p| !p.config).map(|p| at_pts(p, started));
        *slot = Some(Clip { started_ms: started, stop, done });
        drop(slot);
        let (m, d) = (self.me(), dev.clone());
        tauri::async_runtime::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            let mut bytes: usize = pkts.iter().map(|p| p.data.len()).sum();
            let mut need_key = false;
            let mut by_hand = false;
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => { by_hand = true; break; }
                    r = rx.recv() => match r {
                        Ok(p) => {
                            // After a gap the decoder needs a keyframe, or the file shows smeared frames.
                            if need_key && !p.keyframe && !p.config { continue; }
                            need_key = false;
                            bytes += p.data.len();
                            pkts.push(p);
                            if bytes > MAX_BYTES || now_ms() - started > MAX_MS { break; }
                        }
                        Err(RecvError::Lagged(_)) => need_key = true,
                        Err(RecvError::Closed) => break,
                    }
                }
            }
            let stopped = now_ms();
            let secs = ((stopped - started) / 1000).max(1);
            // The last frame stays on screen until Stop.
            let end = pkts.iter().rev().find(|p| !p.config).map(|p| at_pts(p, stopped));
            let out = captures_dir().join(format!("Recording {}.mp4", stamp()));
            let out2 = out.clone();
            let res = match tokio::task::spawn_blocking(move || phoneloop_stream::write_mp4(&pkts, window_start, end, &out2)).await {
                Ok(Ok(_)) => Ok(out.clone()),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(e) => Err(e.to_string()),
            };
            let len = if secs >= 60 { format!("{} min {} s", secs / 60, secs % 60) } else { format!("{secs} s") };
            if res.is_ok() {
                d.push(Source::Computer, "capture", format!("Recorded {len} of the screen"), json!({"file": out}), None);
            }
            // Stopped by itself (cap, phone gone): nobody is waiting, so say so.
            if !by_hand && d.clip.lock().take().is_some() {
                match &res {
                    Ok(_) => (m.notify)("Recording saved", &format!("{len} · in Captures")),
                    Err(e) => (m.notify)("Couldn't save the recording", e),
                }
            }
            let _ = done_tx.send(res);
            m.mark();
        });
        self.mark();
        Ok(())
    }

    pub async fn record_stop(&self, serial: Option<&str>) -> Result<PathBuf> {
        let dev = self.device(serial)?;
        let clip = dev.clip.lock().take().ok_or_else(|| anyhow!("Not recording"))?;
        let _ = clip.stop.send(true);
        *self.busy.write() = Some("Saving the recording…".into());
        self.mark();
        let r = clip.done.await.map_err(|_| anyhow!("the recording stopped")).and_then(|r| r.map_err(|e| anyhow!(e)));
        *self.busy.write() = None;
        self.mark();
        r
    }

    /// GIF of the last `secs` seconds of the replay (10 fps, small enough to paste anywhere).
    pub async fn make_gif(&self, serial: Option<&str>, secs: u32) -> Result<PathBuf> {
        let dev = self.device(serial)?;
        let stream = dev.stream().ok_or_else(|| anyhow!("the phone's video is not running yet"))?;
        *self.busy.write() = Some("Making a GIF…".into());
        self.mark();
        let tmp = std::env::temp_dir().join(format!("phoneloop-gif-{}.mp4", now_ms()));
        let result = async {
            let clip = stream.save_last(secs, &tmp).await?;
            let dur = (clip.end_host_ms - clip.start_host_ms).max(100) as u64;
            let times: Vec<u64> = (0..dur).step_by(100).collect();
            let out = captures_dir().join(format!("GIF {}.gif", stamp()));
            let (tmp2, out2) = (tmp.clone(), out.clone());
            tokio::task::spawn_blocking(move || -> Result<()> {
                let frames = phoneloop_stream::extract_frames(&tmp2, &times, 400)?;
                phoneloop_stream::write_gif(&frames, 100, &out2)?;
                Ok(())
            })
            .await??;
            Ok::<PathBuf, anyhow::Error>(out)
        }
        .await;
        let _ = std::fs::remove_file(&tmp);
        *self.busy.write() = None;
        self.mark();
        let out = result?;
        dev.push(Source::Computer, "capture", format!("Made a GIF of the last {secs} s"), json!({"file": out}), None);
        Ok(out)
    }

    pub async fn toggle(&self, serial: Option<&str>, name: &str, on: bool) -> Result<String> {
        let dev = self.device(serial)?;
        let msg = {
            let mut saved = dev.saved_timeout.lock().await;
            crate::toggles::set(&self.adb, &dev.serial, name, on, &mut saved).await?
        };
        dev.push(Source::Computer, "toggle", msg.clone(), json!({"toggle": name, "on": on}), None);
        dev.refresh_info().await;
        Ok(msg)
    }

    pub async fn reverse(&self, serial: Option<&str>, port: u16, on: bool) -> Result<String> {
        let dev = self.device(serial)?;
        let msg = crate::toggles::reverse(&self.adb, &dev.serial, port, on).await?;
        dev.push(Source::Computer, "toggle", msg.clone(), json!({"reverse": port, "on": on}), None);
        dev.refresh_info().await;
        Ok(msg)
    }

    pub async fn setup_phone(&self, serial: Option<&str>) -> Result<()> {
        let dev = self.device(serial)?;
        *dev.readiness.write() = "setting_up".into();
        self.mark();
        let r = crate::companion::setup(&self.adb, &dev.serial, &self.paths.companion_apk).await;
        *dev.readiness.write() = if r.is_ok() { "ready".into() } else { "needs_setup".into() };
        self.mark();
        if r.is_ok() {
            dev.push(Source::System, "note", "PhoneLoop is set up on this phone".into(), Value::Null, None);
        }
        r
    }

    // ------------------------------------------------------------ pairing
    pub fn pair_qr_start(&self) {
        self.pair_cancel();
        let ticket = crate::pairing::new_ticket();
        *self.pairing.write() = Some(PairingView { stage: "waiting".into(), qr_svg: Some(ticket.svg.clone()), message: "Scan with the phone".into() });
        self.mark();
        let m = self.me();
        // Called from the panel on the main thread, outside Tokio: tauri's runtime spawns from anywhere.
        let task = tauri::async_runtime::spawn(async move {
            let addr = crate::pairing::find_pairing(&m.adb, &ticket.name, 120).await;
            let Some(addr) = addr else {
                m.set_pairing("failed", "The phone didn't answer. Try the code instead.");
                return;
            };
            m.run_pair(&addr, &ticket.password).await;
        });
        *self.pair_task.lock() = Some(task);
    }

    pub fn pair_code_start(&self, addr: String, code: String) {
        self.pair_cancel();
        *self.pairing.write() = Some(PairingView { stage: "pairing".into(), qr_svg: None, message: "Pairing with the phone…".into() });
        self.mark();
        let m = self.me();
        let task = tauri::async_runtime::spawn(async move { m.run_pair(addr.trim(), code.trim()).await });
        *self.pair_task.lock() = Some(task);
    }

    async fn run_pair(&self, addr: &str, code: &str) {
        let m = self.me();
        let r = crate::pairing::pair_and_connect(&self.adb, addr, code, move |stage, msg| m.set_pairing(stage, msg)).await;
        match r {
            Ok(serial) => {
                self.set_pairing("done", "Connected");
                tokio::time::sleep(Duration::from_millis(400)).await;
                self.poll_now().await;
                self.set_active(&serial);
                tokio::time::sleep(Duration::from_secs(2)).await;
                *self.pairing.write() = None;
                self.mark();
            }
            Err(e) => self.set_pairing("failed", &e.to_string()),
        }
    }

    async fn poll_now(&self) {
        self.me().poll().await;
    }

    fn set_pairing(&self, stage: &str, msg: &str) {
        let mut p = self.pairing.write();
        let qr = if stage == "waiting" { p.as_ref().and_then(|x| x.qr_svg.clone()) } else { None };
        *p = Some(PairingView { stage: stage.into(), qr_svg: qr, message: msg.into() });
        drop(p);
        self.mark();
    }

    pub fn pair_cancel(&self) {
        if let Some(t) = self.pair_task.lock().take() {
            t.abort();
        }
        *self.pairing.write() = None;
        self.mark();
    }

    pub fn note_ai_call(&self, what: String) {
        let mut ai = self.ai.write();
        ai.last_call = Some(what);
        ai.last_call_t = Some(now_ms());
        drop(ai);
        self.mark();
    }
}
