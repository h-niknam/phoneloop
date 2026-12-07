//! One scrcpy-server 5.0.1 session per phone: start, demux the video socket, feed the replay
//! buffer and subscribers, inject control messages, stop.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use bytes::{Bytes, BytesMut};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::process::Child;
use tokio::net::TcpStream;
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;

use crate::h264;
use crate::protocol::{self as proto, DeviceMessage, Header};
use crate::ring::{BufferStats, Ring};
use crate::{
    adb, mp4, ControlEvent, DeviceEvent, KeyAction, Packet, SavedClip, StreamConfig, TouchAction,
    VideoInfo,
};

/// Where the server jar is pushed on the device: `/data/local/tmp/phoneloop-server-<scid>.jar`.
/// One file per session, so several sessions on the same phone (desktop app + tests + tools)
/// cannot race; the server's cleanup process deletes it as soon as the server has started.
pub fn device_server_path(scid: u32) -> String {
    format!("/data/local/tmp/phoneloop-server-{scid:08x}.jar")
}

const BROADCAST_CAPACITY: usize = 1024;
const SERVER_LOG_LINES: usize = 80;
const CONNECT_ATTEMPTS: u32 = 100;
const CONNECT_DELAY: Duration = Duration::from_millis(100);
const MAX_PACKET_SIZE: u32 = 64 << 20;

struct BufState {
    ring: Ring,
    /// Latest config packet (SPS/PPS).
    config: Option<Packet>,
    /// PTS and arrival time of the newest media packet.
    last_media: Option<(u64, Instant)>,
}

struct Shared {
    serial: String,
    info: Mutex<VideoInfo>,
    buf: Mutex<BufState>,
    tx: broadcast::Sender<Packet>,
    dev_tx: broadcast::Sender<DeviceEvent>,
    alive: AtomicBool,
    server_log: Mutex<VecDeque<String>>,
    acks: Mutex<HashMap<u64, oneshot::Sender<()>>>,
    bytes_received: AtomicU64,
    packets_received: AtomicU64,
    started: Instant,
}

impl Shared {
    fn new(serial: &str, window_us: u64, max_bytes: usize) -> Arc<Shared> {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (dev_tx, _) = broadcast::channel(64);
        Arc::new(Shared {
            serial: serial.to_string(),
            info: Mutex::new(VideoInfo::default()),
            buf: Mutex::new(BufState {
                ring: Ring::new(window_us, max_bytes),
                config: None,
                last_media: None,
            }),
            tx,
            dev_tx,
            alive: AtomicBool::new(true),
            server_log: Mutex::new(VecDeque::new()),
            acks: Mutex::new(HashMap::new()),
            bytes_received: AtomicU64::new(0),
            packets_received: AtomicU64::new(0),
            started: Instant::now(),
        })
    }

    fn push_log(&self, line: String) {
        let mut log = self.server_log.lock().unwrap();
        if log.len() >= SERVER_LOG_LINES {
            log.pop_front();
        }
        log.push_back(line);
    }

    fn log_tail(&self) -> String {
        let log = self.server_log.lock().unwrap();
        if log.is_empty() {
            return "(no server output)".into();
        }
        log.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

/// Totals since the session started plus the replay buffer state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamStats {
    pub bytes_received: u64,
    pub packets_received: u64,
    pub uptime_ms: u64,
    pub buffer: BufferStats,
}

/// State of the video demuxer (owned by the reader task).
struct Demux {
    reader: BufReader<TcpStream>,
    /// Current SPS + PPS as Annex-B, prepended to keyframes that lack them.
    params: Option<Bytes>,
    last_pts: Option<u64>,
    last_raw_pts: Option<u64>,
    pts_adjust: i64,
    last_arrival: Option<Instant>,
}

struct ServerProcess {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<bool>,
}

/// A running mirroring session with one phone.
pub struct Stream {
    shared: Arc<Shared>,
    control: Option<tokio::sync::Mutex<Option<OwnedWriteHalf>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    process: Mutex<Option<ServerProcess>>,
    adb: PathBuf,
    scid: u32,
    seq: AtomicU64,
    closed: AtomicBool,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Random 31-bit session id (std only: RandomState is randomly seeded per process).
fn random_scid() -> u32 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.write_u32(std::process::id());
    (h.finish() as u32) & 0x7fff_ffff
}

fn server_args(cfg: &StreamConfig, scid: u32) -> Vec<String> {
    let mut a = vec![
        format!("CLASSPATH={}", device_server_path(scid)),
        "app_process".into(),
        "/".into(),
        "com.genymobile.scrcpy.Server".into(),
        proto::SCRCPY_VERSION.into(),
        format!("scid={scid:08x}"),
        "log_level=info".into(),
        "audio=false".into(),
        "video_codec=h264".into(),
        "tunnel_forward=true".into(),
        "send_frame_meta=true".into(),
        format!("video_bit_rate={}", cfg.bit_rate),
    ];
    if cfg.max_size > 0 {
        a.push(format!("max_size={}", cfg.max_size));
    }
    if cfg.max_fps > 0 {
        a.push(format!("max_fps={}", cfg.max_fps));
    }
    if !cfg.control {
        a.push("control=false".into());
    }
    // Key frames: the server default is every 10 s. Encoders often count the interval in
    // frames at the configured frame rate (60 by default in scrcpy), so also set the frame
    // rate to max_fps: then "1 s" means max_fps frames, i.e. 1 s when the screen is busy.
    let mut codec_opts = Vec::new();
    if cfg.keyframe_interval_secs > 0 {
        codec_opts.push(format!("i-frame-interval={}", cfg.keyframe_interval_secs));
        if cfg.max_fps > 0 {
            codec_opts.push(format!("frame-rate={}", cfg.max_fps));
        }
    }
    if !codec_opts.is_empty() {
        a.push(format!("video_codec_options={}", codec_opts.join(",")));
    }
    if let Some(enc) = &cfg.video_encoder {
        a.push(format!("video_encoder={enc}"));
    }
    if cfg.stay_awake {
        a.push("stay_awake=true".into());
    }
    if !cfg.power_on {
        a.push("power_on=false".into());
    }
    a.extend(cfg.extra_server_args.iter().cloned());
    a
}

async fn read_exact_timeout<R: AsyncRead + Unpin>(
    r: &mut R,
    buf: &mut [u8],
    timeout: Duration,
    what: &str,
) -> Result<()> {
    tokio::time::timeout(timeout, r.read_exact(buf))
        .await
        .with_context(|| format!("timed out waiting for {what}"))?
        .with_context(|| format!("connection closed while reading {what}"))?;
    Ok(())
}

impl Stream {
    /// Push the server, start it, connect the sockets and wait for the first video config.
    pub async fn start(cfg: StreamConfig) -> Result<Stream> {
        ensure!(
            cfg.server_jar.is_file(),
            "scrcpy server jar not found: {}",
            cfg.server_jar.display()
        );
        ensure!(!cfg.serial.is_empty(), "empty device serial");
        let adb = cfg.adb.clone();
        let serial = cfg.serial.clone();

        let scid = random_scid();
        let remote_jar = device_server_path(scid);
        let jar = cfg.server_jar.to_string_lossy().into_owned();
        adb::run(
            &adb,
            &serial,
            &["push", &jar, &remote_jar],
            Duration::from_secs(120),
        )
        .await
        .context("pushing the scrcpy server")?;

        let socket_name = format!("scrcpy_{scid:08x}");
        let port = match adb::forward_any_port(&adb, &serial, &socket_name).await {
            Ok(p) => p,
            Err(e) => {
                remove_remote_jar(&adb, &serial, &remote_jar).await;
                return Err(e.context("setting up adb forward"));
            }
        };
        // If this future is dropped before the end, the guard removes the forward.
        let mut forward_guard = adb::ForwardGuard {
            adb: adb.clone(),
            serial: serial.clone(),
            port,
            armed: true,
        };

        let window_us = cfg.buffer_secs.max(1) as u64 * 1_000_000;
        let max_bytes = if cfg.max_buffer_bytes > 0 {
            cfg.max_buffer_bytes
        } else {
            // Twice the expected size of the window plus lead, at least 32 MB.
            let per_sec = (cfg.bit_rate.max(1_000_000) / 8) as usize;
            (per_sec * (cfg.buffer_secs as usize + 15) * 2).max(32 << 20)
        };
        let shared = Shared::new(&serial, window_us, max_bytes);

        let mut cmd = adb::command(&adb, &serial);
        cmd.arg("shell")
            .args(server_args(&cfg, scid))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = adb::forward_remove(&adb, &serial, port).await;
                remove_remote_jar(&adb, &serial, &remote_jar).await;
                return Err(e).context("starting the scrcpy server");
            }
        };
        let mut tasks = Vec::new();
        if let Some(out) = child.stdout.take() {
            tasks.push(spawn_log_reader(out, shared.clone(), "stdout"));
        }
        if let Some(err) = child.stderr.take() {
            tasks.push(spawn_log_reader(err, shared.clone(), "stderr"));
        }

        let handshake = Self::handshake(&cfg, &shared, &mut child, port).await;
        // The tunnel is only needed to open the sockets (scrcpy removes it too).
        if adb::forward_remove(&adb, &serial, port).await.is_ok() {
            forward_guard.armed = false;
        }
        let (demux, control_socket) = match handshake {
            Ok(v) => v,
            Err(e) => {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                for t in &tasks {
                    t.abort();
                }
                // Normally deleted by the server's cleanup process; not if it never started.
                remove_remote_jar(&adb, &serial, &remote_jar).await;
                return Err(e.context(format!("server output:\n{}", shared.log_tail())));
            }
        };

        // Video reader.
        {
            let sh = shared.clone();
            tasks.push(tokio::spawn(async move {
                let mut demux = demux;
                loop {
                    if let Err(e) = read_packet(&mut demux, &sh).await {
                        if sh.alive.load(Ordering::SeqCst) {
                            log::info!("[{}] video stream ended: {e:#}", sh.serial);
                        }
                        break;
                    }
                }
                sh.alive.store(false, Ordering::SeqCst);
            }));
        }

        // Control socket: device messages in, control messages out.
        let control = match control_socket {
            Some(sock) => {
                let (rd, wr) = sock.into_split();
                let sh = shared.clone();
                tasks.push(tokio::spawn(device_message_loop(rd, sh)));
                Some(tokio::sync::Mutex::new(Some(wr)))
            }
            None => None,
        };

        // Server process watcher.
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let sh = shared.clone();
        let process_task = tokio::spawn(async move {
            tokio::select! {
                status = child.wait() => {
                    log::info!("[{}] scrcpy server exited: {:?}", sh.serial, status);
                    sh.alive.store(false, Ordering::SeqCst);
                    false
                }
                _ = stop_rx => {
                    // Sockets are closed by now; the server exits on its own when it notices.
                    match tokio::time::timeout(Duration::from_millis(1500), child.wait()).await {
                        Ok(_) => false,
                        Err(_) => {
                            let _ = child.kill().await;
                            true
                        }
                    }
                }
            }
        });

        Ok(Stream {
            shared,
            control,
            tasks: Mutex::new(tasks),
            process: Mutex::new(Some(ServerProcess {
                stop: Some(stop_tx),
                task: process_task,
            })),
            adb,
            scid,
            seq: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        })
    }

    async fn handshake(
        cfg: &StreamConfig,
        shared: &Arc<Shared>,
        child: &mut Child,
        port: u16,
    ) -> Result<(Demux, Option<TcpStream>)> {
        // 1. Video socket: retry until the server listens and sends the dummy byte.
        let mut video = None;
        for _ in 0..CONNECT_ATTEMPTS {
            if let Some(status) = child.try_wait()? {
                bail!("scrcpy server exited during startup ({status})");
            }
            if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)).await {
                let mut b = [0u8; 1];
                match tokio::time::timeout(Duration::from_secs(5), s.read(&mut b)).await {
                    Ok(Ok(1)) => {
                        video = Some(s);
                        break;
                    }
                    Ok(_) => {} // EOF: nothing listening behind the tunnel yet
                    Err(_) => bail!("server accepted the connection but sent no data"),
                }
            }
            tokio::time::sleep(CONNECT_DELAY).await;
        }
        let video = video.context("could not connect to the scrcpy server")?;

        // 2. Control socket (no dummy byte on the second socket).
        let control = if cfg.control {
            let s = TcpStream::connect(("127.0.0.1", port))
                .await
                .context("connecting the control socket")?;
            s.set_nodelay(true)?;
            Some(s)
        } else {
            None
        };

        let mut reader = BufReader::with_capacity(256 * 1024, video);
        let t = Duration::from_secs(15);

        // 3. Device meta: 64-byte NUL-padded device name.
        let mut name = [0u8; proto::DEVICE_NAME_FIELD_LENGTH];
        read_exact_timeout(&mut reader, &mut name, t, "device name").await?;
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let device_name = String::from_utf8_lossy(&name[..end]).into_owned();

        // 4. Codec id.
        let mut codec = [0u8; 4];
        read_exact_timeout(&mut reader, &mut codec, t, "codec id").await?;
        match u32::from_be_bytes(codec) {
            proto::CODEC_ID_H264 => {}
            0 => bail!("the device disabled the video stream"),
            1 => bail!("video configuration error on the device"),
            other => bail!("unexpected video codec id {other:#010x}"),
        }

        // 5. First session packet.
        let mut hdr = [0u8; proto::HEADER_SIZE];
        read_exact_timeout(&mut reader, &mut hdr, t, "session header").await?;
        let Header::Session { width, height, .. } = proto::parse_header(&hdr) else {
            bail!("expected a session header first");
        };
        ensure!(width > 0 && height > 0, "invalid video size {width}x{height}");
        {
            let mut info = shared.info.lock().unwrap();
            info.width = width;
            info.height = height;
            info.device_name = device_name;
        }

        // 6. Read until the first config packet so info().codec_string is known.
        let mut demux = Demux {
            reader,
            params: None,
            last_pts: None,
            last_raw_pts: None,
            pts_adjust: 0,
            last_arrival: None,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while demux.params.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), "timed out waiting for the video configuration");
            tokio::time::timeout(left, read_packet(&mut demux, shared))
                .await
                .context("timed out waiting for the video configuration")??;
        }
        Ok((demux, control))
    }

    /// Current video size, codec string and device name (updated on rotation).
    pub fn info(&self) -> VideoInfo {
        self.shared.info.lock().unwrap().clone()
    }

    /// Device serial of this session.
    pub fn serial(&self) -> &str {
        &self.shared.serial
    }

    /// The scrcpy session id (`scid`, 8 hex digits) used in the socket name and server args.
    pub fn session_id(&self) -> String {
        format!("{:08x}", self.scid)
    }

    /// Live packets. Lagging receivers get `RecvError::Lagged`: resync with
    /// [`Stream::subscribe_with_snapshot`].
    pub fn subscribe(&self) -> broadcast::Receiver<Packet> {
        self.shared.tx.subscribe()
    }

    /// Config + latest keyframe and the packets after it, so a new viewer can start decoding
    /// at once. Keyframes carry SPS/PPS in-band, so the config packet is optional to feed.
    pub fn snapshot_for_new_viewer(&self) -> Vec<Packet> {
        let b = self.shared.buf.lock().unwrap();
        snapshot(&b)
    }

    /// Snapshot and subscription taken atomically: no packet is missed or repeated between the
    /// end of the snapshot and the first received packet.
    pub fn subscribe_with_snapshot(&self) -> (Vec<Packet>, broadcast::Receiver<Packet>) {
        let b = self.shared.buf.lock().unwrap();
        let rx = self.shared.tx.subscribe();
        (snapshot(&b), rx)
    }

    /// Clipboard changes and other messages from the device.
    pub fn device_events(&self) -> broadcast::Receiver<DeviceEvent> {
        self.shared.dev_tx.subscribe()
    }

    /// Received totals and replay buffer state.
    pub fn stats(&self) -> StreamStats {
        let buffer = self.shared.buf.lock().unwrap().ring.stats();
        StreamStats {
            bytes_received: self.shared.bytes_received.load(Ordering::Relaxed),
            packets_received: self.shared.packets_received.load(Ordering::Relaxed),
            uptime_ms: self.shared.started.elapsed().as_millis() as u64,
            buffer,
        }
    }

    /// The last lines printed by the scrcpy server (for error reports).
    pub fn server_log(&self) -> String {
        self.shared.log_tail()
    }

    /// Save the last `secs` seconds (starting at the keyframe before that point) as MP4.
    ///
    /// The clip ends "now": if the screen has not changed since the last frame, the last frame
    /// is held until now, so the clip covers real time. It starts at the keyframe before
    /// `now - secs`, so it is up to one keyframe interval longer than asked (idle gaps in that
    /// lead are shortened to 100 ms, so an old keyframe on a static screen adds little).
    pub async fn save_last(&self, secs: u32, path: &Path) -> Result<SavedClip> {
        ensure!(secs > 0, "secs must be > 0");
        let span_us = secs as u64 * 1_000_000;
        let (packets, start, end, end_host_ms) = {
            let b = self.shared.buf.lock().unwrap();
            let (last_pts, at) = b.last_media.context("no video received yet")?;
            // The clip ends now: the last frame is still on screen.
            let held_us = at.elapsed().as_micros() as u64;
            let end = last_pts + held_us;
            let start = end.saturating_sub(span_us);
            let packets = b.ring.packets_from(start);
            let last_host = packets.last().map(|p| p.host_ms).unwrap_or_else(now_ms);
            (packets, start, end, last_host + (held_us / 1000) as i64)
        };
        ensure!(!packets.is_empty(), "the replay buffer is empty");
        let out = path.to_path_buf();
        let sum = tokio::task::spawn_blocking(move || {
            mp4::write_mp4(&packets, Some(start), Some(end), &out)
        })
        .await
        .context("MP4 writer task failed")??;
        let duration_ms = sum.duration_us / 1000;
        Ok(SavedClip {
            path: path.to_path_buf(),
            start_host_ms: end_host_ms - duration_ms as i64,
            end_host_ms,
            width: sum.width,
            height: sum.height,
            duration_ms,
            frames: sum.frames,
            bytes: sum.bytes,
        })
    }

    fn map_point(&self, x: u32, y: u32, frame_w: u32, frame_h: u32) -> Result<(i32, i32, u16, u16)> {
        let info = self.info();
        let (vw, vh) = (info.width, info.height);
        ensure!(frame_w > 0 && frame_h > 0, "frame size must be > 0");
        ensure!(vw > 0 && vh > 0, "video size unknown");
        if (frame_w, frame_h) == (vw, vh) {
            return Ok((x as i32, y as i32, vw as u16, vh as u16));
        }
        if frame_w != frame_h && vw != vh && (frame_w > frame_h) != (vw > vh) {
            bail!(
                "touch frame {frame_w}x{frame_h} does not match the video orientation {vw}x{vh} \
                 (the phone rotated?)"
            );
        }
        let sx = ((x as u64 * vw as u64) / frame_w as u64).min(vw as u64 - 1);
        let sy = ((y as u64 * vh as u64) / frame_h as u64).min(vh as u64 - 1);
        Ok((sx as i32, sy as i32, vw as u16, vh as u16))
    }

    /// Inject an input event or command through the control socket.
    pub async fn control(&self, ev: ControlEvent) -> Result<()> {
        let ctl = self.control.as_ref().context("control is disabled for this stream")?;
        ensure!(self.is_alive(), "the stream is not running");
        let mut ack: Option<(u64, oneshot::Receiver<()>)> = None;
        let msgs: Vec<Vec<u8>> = match ev {
            ControlEvent::Touch {
                action,
                x,
                y,
                frame_w,
                frame_h,
            } => {
                let (x, y, w, h) = self.map_point(x, y, frame_w, frame_h)?;
                let (a, pressure) = match action {
                    TouchAction::Down => (proto::MOTION_ACTION_DOWN, 1.0),
                    TouchAction::Move => (proto::MOTION_ACTION_MOVE, 1.0),
                    TouchAction::Up => (proto::MOTION_ACTION_UP, 0.0),
                };
                vec![proto::msg_inject_touch(
                    a,
                    proto::POINTER_ID_GENERIC_FINGER,
                    x,
                    y,
                    w,
                    h,
                    pressure,
                    0,
                    0,
                )]
            }
            ControlEvent::Scroll {
                x,
                y,
                frame_w,
                frame_h,
                h,
                v,
            } => {
                let (x, y, w, hh) = self.map_point(x, y, frame_w, frame_h)?;
                vec![proto::msg_inject_scroll(x, y, w, hh, h, v, 0)]
            }
            ControlEvent::Key {
                keycode,
                action,
                repeat,
                meta,
            } => {
                let a = match action {
                    KeyAction::Down => proto::KEY_ACTION_DOWN,
                    KeyAction::Up => proto::KEY_ACTION_UP,
                };
                vec![proto::msg_inject_keycode(a, keycode, repeat, meta)]
            }
            ControlEvent::Text(text) => proto::utf8_chunks(&text, proto::INJECT_TEXT_MAX_LENGTH)
                .into_iter()
                .map(proto::msg_inject_text)
                .collect(),
            ControlEvent::SetClipboard { text, paste } => {
                let seq = self.seq.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = oneshot::channel();
                self.shared.acks.lock().unwrap().insert(seq, tx);
                ack = Some((seq, rx));
                vec![proto::msg_set_clipboard(seq, paste, &text)]
            }
            ControlEvent::BackOrScreenOn => vec![
                proto::msg_back_or_screen_on(proto::KEY_ACTION_DOWN),
                proto::msg_back_or_screen_on(proto::KEY_ACTION_UP),
            ],
            ControlEvent::RotateDevice => vec![proto::msg_empty(proto::TYPE_ROTATE_DEVICE)],
            ControlEvent::ResetVideo => vec![proto::msg_empty(proto::TYPE_RESET_VIDEO)],
        };
        let mut all = Vec::with_capacity(msgs.iter().map(|m| m.len()).sum());
        for m in &msgs {
            all.extend_from_slice(m);
        }
        let written = async {
            let mut guard = ctl.lock().await;
            let w = guard.as_mut().context("the stream is stopped")?;
            w.write_all(&all).await.context("writing to the control socket")?;
            w.flush().await?;
            anyhow::Ok(())
        }
        .await;
        if let Some((seq, rx)) = ack {
            let res = match written {
                Ok(()) => tokio::time::timeout(Duration::from_secs(3), rx)
                    .await
                    .context("the device did not confirm the clipboard change")
                    .and_then(|r| r.context("the stream stopped before the clipboard was set")),
                Err(e) => Err(e),
            };
            self.shared.acks.lock().unwrap().remove(&seq);
            return res;
        }
        written
    }

    /// False after the phone disconnects or the server stops.
    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::SeqCst) && !self.closed.load(Ordering::SeqCst)
    }

    /// Stop the session: close the sockets, let the server exit (kill it after 1.5 s), and
    /// make sure no adb forward is left.
    pub async fn stop(self) {
        self.close().await;
    }

    /// Same as [`Stream::stop`] but usable through a shared reference (e.g. `Arc<Stream>`).
    /// Idempotent.
    pub async fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shared.alive.store(false, Ordering::SeqCst);
        if let Some(ctl) = &self.control {
            if let Some(mut w) = ctl.lock().await.take() {
                let _ = w.shutdown().await;
            }
        }
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort(); // drops the video socket
        }
        let proc = self.process.lock().unwrap().take();
        if let Some(mut p) = proc {
            if let Some(stop) = p.stop.take() {
                let _ = stop.send(());
            }
            let killed = (&mut p.task).await.unwrap_or(true);
            if killed {
                // The adb client was killed; make sure the device-side process is gone too.
                let pattern = format!("scid={:08x}", self.scid);
                let _ = adb::run(
                    &self.adb,
                    &self.shared.serial,
                    &["shell", "pkill", "-f", &pattern],
                    Duration::from_secs(5),
                )
                .await;
            }
        }
        // The forward was removed right after connecting; remove any leftover for this scid.
        self.remove_leftover_forward().await;
        // Jars of sessions that never started (normally the server deletes its own jar).
        let _ = adb::run(
            &self.adb,
            &self.shared.serial,
            &[
                "shell",
                "find",
                "/data/local/tmp",
                "-maxdepth",
                "1",
                "-name",
                "'phoneloop-server-*.jar'",
                "-mmin",
                "+2",
                "-delete",
            ],
            Duration::from_secs(5),
        )
        .await;
        self.shared.acks.lock().unwrap().clear();
    }

    async fn remove_leftover_forward(&self) {
        let Ok(list) = adb::run(
            &self.adb,
            &self.shared.serial,
            &["forward", "--list"],
            Duration::from_secs(5),
        )
        .await
        else {
            return;
        };
        let name = format!("localabstract:scrcpy_{:08x}", self.scid);
        for line in list.lines() {
            let mut parts = line.split_whitespace();
            let (Some(_serial), Some(local), Some(remote)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if remote == name {
                let _ = adb::run(
                    &self.adb,
                    &self.shared.serial,
                    &["forward", "--remove", local],
                    Duration::from_secs(5),
                )
                .await;
            }
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        // Best effort without async: closing the sockets makes the server exit; the process
        // watcher kills the adb client after a grace period (or kill_on_drop does).
        self.shared.alive.store(false, Ordering::SeqCst);
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        if let Some(ctl) = &self.control {
            if let Ok(mut g) = ctl.try_lock() {
                g.take();
            }
        }
        if let Some(mut p) = self.process.lock().unwrap().take() {
            if let Some(stop) = p.stop.take() {
                let _ = stop.send(());
            }
        }
    }
}

async fn remove_remote_jar(adb: &Path, serial: &str, remote_jar: &str) {
    let _ = adb::run(adb, serial, &["shell", "rm", "-f", remote_jar], Duration::from_secs(5)).await;
}

fn spawn_log_reader<R>(pipe: R, sh: Arc<Shared>, name: &'static str) -> JoinHandle<()>
where
    R: AsyncRead + Send + Unpin + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(pipe).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            log::debug!("[scrcpy {} {name}] {line}", sh.serial);
            sh.push_log(line);
        }
    })
}

fn snapshot(b: &BufState) -> Vec<Packet> {
    let mut out = Vec::new();
    if let Some(gop) = b.ring.latest_gop() {
        if let Some(c) = &b.config {
            out.push(c.clone());
        }
        out.extend(gop.packets.iter().cloned());
    }
    out
}

/// Read and process one header (and packet) from the video socket.
async fn read_packet(d: &mut Demux, sh: &Arc<Shared>) -> Result<()> {
    let mut hdr = [0u8; proto::HEADER_SIZE];
    d.reader.read_exact(&mut hdr).await?;
    match proto::parse_header(&hdr) {
        Header::Session { width, height, .. } => {
            log::info!("[{}] video session {width}x{height}", sh.serial);
            let mut info = sh.info.lock().unwrap();
            info.width = width;
            info.height = height;
            Ok(())
        }
        Header::Media {
            pts_us,
            config,
            keyframe,
            size,
        } => {
            ensure!(size > 0 && size <= MAX_PACKET_SIZE, "invalid packet size {size}");
            let mut data = BytesMut::zeroed(size as usize);
            d.reader.read_exact(&mut data).await?;
            sh.bytes_received
                .fetch_add(size as u64 + proto::HEADER_SIZE as u64, Ordering::Relaxed);
            sh.packets_received.fetch_add(1, Ordering::Relaxed);
            let arrival = Instant::now();
            let host_ms = now_ms();

            if config {
                let data = data.freeze();
                update_params(d, sh, &data)?;
                let pkt = Packet {
                    pts_us: d.last_pts.unwrap_or(0),
                    host_ms,
                    keyframe: false,
                    config: true,
                    data,
                };
                let mut b = sh.buf.lock().unwrap();
                b.config = Some(pkt.clone());
                let _ = sh.tx.send(pkt);
                return Ok(());
            }

            // Normalize PTS: strictly increasing; bridge backwards jumps (encoder restart on
            // some devices) with the host clock.
            let raw = pts_us.unwrap_or(0);
            let mut pts = (raw as i64 + d.pts_adjust).max(0) as u64;
            if let (Some(prev), Some(prev_arrival)) = (d.last_pts, d.last_arrival) {
                if pts <= prev {
                    let gap = arrival.duration_since(prev_arrival).as_micros() as u64;
                    let want = prev + gap.max(1000);
                    d.pts_adjust += want as i64 - pts as i64;
                    log::debug!(
                        "[{}] PTS went back ({} -> {raw}), shifting by {} µs",
                        sh.serial,
                        d.last_raw_pts.unwrap_or(0),
                        d.pts_adjust
                    );
                    pts = want;
                }
            }
            d.last_pts = Some(pts);
            d.last_raw_pts = Some(raw);
            d.last_arrival = Some(arrival);

            let data = if keyframe {
                let frozen = data.freeze();
                if h264::contains_sps(&frozen) {
                    // In-band parameter sets (some encoders): track them.
                    update_params(d, sh, &frozen)?;
                    frozen
                } else if let Some(p) = &d.params {
                    let mut v = BytesMut::with_capacity(p.len() + frozen.len());
                    v.extend_from_slice(p);
                    v.extend_from_slice(&frozen);
                    v.freeze()
                } else {
                    frozen
                }
            } else {
                data.freeze()
            };
            let pkt = Packet {
                pts_us: pts,
                host_ms,
                keyframe,
                config: false,
                data,
            };
            let mut b = sh.buf.lock().unwrap();
            b.ring.push(pkt.clone());
            b.last_media = Some((pts, arrival));
            let _ = sh.tx.send(pkt);
            Ok(())
        }
    }
}

fn update_params(d: &mut Demux, sh: &Arc<Shared>, annexb: &[u8]) -> Result<()> {
    let (sps, pps) = h264::parameter_sets(annexb);
    let Some(first) = sps.first() else {
        log::warn!("[{}] config packet without SPS", sh.serial);
        return Ok(());
    };
    let info = h264::parse_sps(first).context("parsing SPS")?;
    let mut nals = sps.clone();
    if pps.is_empty() {
        // Keep the previous PPS if only an SPS was sent.
        if let Some(p) = &d.params {
            let (_, old_pps) = h264::parameter_sets(p);
            nals.extend(old_pps);
        }
    } else {
        nals.extend(pps);
    }
    let codec_string = info.codec_string();
    log::info!(
        "[{}] video config {} {}x{}",
        sh.serial,
        codec_string,
        info.width,
        info.height
    );
    {
        let mut vi = sh.info.lock().unwrap();
        vi.codec_string = codec_string;
        if vi.width == 0 || vi.height == 0 {
            vi.width = info.width;
            vi.height = info.height;
        }
    }
    d.params = Some(Bytes::from(h264::to_annexb(&nals)));
    Ok(())
}

async fn device_message_loop(mut rd: OwnedReadHalf, sh: Arc<Shared>) {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = vec![0u8; 16 * 1024];
    loop {
        let n = match rd.read(&mut tmp).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
        loop {
            match proto::parse_device_message(&buf) {
                Ok(Some((msg, used))) => {
                    buf.drain(..used);
                    match msg {
                        DeviceMessage::Clipboard(text) => {
                            let _ = sh.dev_tx.send(DeviceEvent::Clipboard(text));
                        }
                        DeviceMessage::AckClipboard(seq) => {
                            if let Some(tx) = sh.acks.lock().unwrap().remove(&seq) {
                                let _ = tx.send(());
                            }
                        }
                        DeviceMessage::UhidOutput { .. } => {}
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    log::warn!("[{}] control socket: {e:#}", sh.serial);
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_args_match_5_0_1_options() {
        let mut cfg = StreamConfig::new("adb", "server.jar", "emulator-5554");
        cfg.max_size = 720;
        cfg.bit_rate = 2_500_000;
        cfg.max_fps = 30;
        let args = server_args(&cfg, 0x1234abcd);
        assert_eq!(args[0], "CLASSPATH=/data/local/tmp/phoneloop-server-1234abcd.jar");
        assert_eq!(&args[1..5], &["app_process", "/", "com.genymobile.scrcpy.Server", "5.0.1"]);
        for want in [
            "scid=1234abcd",
            "audio=false",
            "tunnel_forward=true",
            "max_size=720",
            "video_bit_rate=2500000",
            "max_fps=30",
            "video_codec_options=i-frame-interval=1,frame-rate=30",
            "power_on=false",
        ] {
            assert!(args.iter().any(|a| a == want), "missing {want} in {args:?}");
        }
        assert!(!args.iter().any(|a| a.starts_with("control=")));
        assert!(!args.iter().any(|a| a.starts_with("stay_awake")));
        // Every argument must be key=value without spaces (adb shell joins them with spaces).
        for a in &args[5..] {
            assert!(a.contains('=') && !a.contains(' '), "{a}");
        }
    }

    #[allow(dead_code)]
    fn stream_is_send_sync_and_futures_are_send(s: &Stream, p: &Path) {
        fn send_sync<T: Send + Sync>(_: &T) {}
        fn send<T: Send>(_: T) {}
        send_sync(s);
        send(s.save_last(5, p));
        send(s.control(ControlEvent::BackOrScreenOn));
        send(s.close());
        send(Stream::start(StreamConfig::new("adb", "jar", "x")));
    }

    /// Fake scrcpy video socket: session, config, frames (keyframes without SPS like
    /// MediaCodec), a PTS jump backwards, a rotation. Checks the demuxer, the replay buffer,
    /// the broadcast and the snapshot.
    #[tokio::test]
    async fn demuxes_a_fake_server_stream() {
        use crate::protocol::write_header;
        use crate::test_util::encode_test_video;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let strip_params = |p: &Packet| -> Vec<u8> {
            let mut out = Vec::new();
            for nal in h264::split_annexb(&p.data) {
                if !matches!(h264::nal_type(nal), h264::NAL_SPS | h264::NAL_PPS) {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(nal);
                }
            }
            out
        };
        let mut wire = Vec::new();
        let mut push_stream = |w: u32, h: u32, packets: &[Packet], pts_shift: i64| {
            wire.extend_from_slice(&write_header(&Header::Session {
                width: w,
                height: h,
                client_resized: false,
            }));
            for p in packets {
                let data = if p.config { p.data.to_vec() } else { strip_params(p) };
                let pts = (p.pts_us as i64 + pts_shift) as u64;
                wire.extend_from_slice(&write_header(&Header::Media {
                    pts_us: (!p.config).then_some(pts),
                    config: p.config,
                    keyframe: p.keyframe,
                    size: data.len() as u32,
                }));
                wire.extend_from_slice(&data);
            }
        };
        let a = encode_test_video(320, 240, 45, 15, 0, 10_000_000);
        push_stream(320, 240, &a, 0);
        // Encoder restart with PTS back at 0, then a rotation.
        let b = encode_test_video(240, 320, 30, 15, 1, 0);
        push_stream(240, 320, &b, 0);
        let total_media = 45 + 30;

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            sock.write_all(&wire).await.unwrap();
            sock.shutdown().await.unwrap();
        });
        let client = TcpStream::connect(addr).await.unwrap();
        let sh = Shared::new("fake", 60_000_000, usize::MAX);
        let mut rx = sh.tx.subscribe();
        let mut d = Demux {
            reader: BufReader::new(client),
            params: None,
            last_pts: None,
            last_raw_pts: None,
            pts_adjust: 0,
            last_arrival: None,
        };
        let mut sizes = Vec::new();
        while read_packet(&mut d, &sh).await.is_ok() {
            let i = sh.info.lock().unwrap().clone();
            if sizes.last() != Some(&(i.width, i.height)) {
                sizes.push((i.width, i.height));
            }
        }
        server.await.unwrap();
        assert_eq!(sizes, vec![(320, 240), (240, 320)]);
        assert!(sh.info.lock().unwrap().codec_string.starts_with("avc1.42"));

        // Broadcast: 2 config packets + every frame; PTS strictly increasing across the jump.
        let mut got = Vec::new();
        while let Ok(p) = rx.try_recv() {
            got.push(p);
        }
        assert_eq!(got.iter().filter(|p| p.config).count(), 2);
        let media: Vec<&Packet> = got.iter().filter(|p| !p.config).collect();
        assert_eq!(media.len(), total_media);
        assert!(media.windows(2).all(|w| w[1].pts_us > w[0].pts_us));
        // Keyframes got SPS/PPS prepended: each is decodable alone.
        for k in media.iter().filter(|p| p.keyframe) {
            assert!(h264::contains_sps(&k.data));
        }

        // Snapshot: latest config, then the latest GOP from its keyframe.
        let b = sh.buf.lock().unwrap();
        let snap = snapshot(&b);
        assert!(snap[0].config);
        assert!(snap[1].keyframe);
        assert_eq!(snap.len(), 1 + 15);
        // The whole buffer makes a valid two-entry MP4.
        let all = b.ring.packets_from(0);
        drop(b);
        let path = crate::test_util::scratch_dir("fake_server").join("fake.mp4");
        let sum = mp4::write_mp4(&all, None, None, &path).unwrap();
        assert_eq!(sum.frames, total_media);
        assert_eq!(sum.sample_entries, 2);
        assert_eq!((sum.width, sum.height), (320, 240));
    }

    #[test]
    fn scid_is_31_bit_and_varies() {
        let a = random_scid();
        let b = random_scid();
        assert!(a <= 0x7fff_ffff && b <= 0x7fff_ffff);
        assert_ne!(a, b);
    }
}
