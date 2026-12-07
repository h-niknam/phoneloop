# crates/stream: the video engine (Rust)

One scrcpy-server session per phone gives us **one H.264 stream** that feeds three things:
the mirror window (decoded in the web view with WebCodecs), the always-on **1-minute replay buffer**, and
saved clips. The same session's control socket injects touches, keys, text and paste from the computer.

Crate name: `phoneloop-stream` (path `crates/stream`), async with tokio. Used by the Tauri app in
`desktop/src-tauri`. Must build and work on macOS and Windows (no Unix-only APIs, no shelling out to
ffmpeg or scrcpy; only `adb`).

## Server

- Use the scrcpy-server jar that matches **scrcpy 5.0.1** (copy of `/opt/homebrew/share/scrcpy/scrcpy-server`,
  shipped as an app resource; the path is passed in config). Follow the protocol of that exact version
  (scrcpy repo, tag `v5.0.1`, `doc/develop.md` and the server/client sources). Do not guess from older versions.
- Push to `/data/local/tmp/phoneloop-server.jar`, start with `app_process`, forward tunnel, random `scid`,
  `audio=false`, `control=true` (configurable), video codec h264, `max_size`, `video_bit_rate`, `max_fps`,
  `send_frame_meta=true`, and keep the device awake as scrcpy does by default only if asked.
- Several sessions on different phones at once must work. Clean up (kill server, remove forward) on stop/drop.

## Public API (target shape; adjust names if needed, keep the meaning)

```rust
pub struct StreamConfig {
    pub adb: PathBuf,          // adb executable
    pub server_jar: PathBuf,   // scrcpy-server 5.0.1
    pub serial: String,
    pub max_size: u32,         // 720 = "mid quality" replay (long side)
    pub bit_rate: u32,         // ~2_500_000
    pub max_fps: u32,          // 30
    pub buffer_secs: u32,      // 60
    pub control: bool,
}

pub struct Packet {            // one encoded access unit, Annex-B
    pub pts_us: u64,
    pub host_ms: i64,          // host wall clock (ms since epoch) when it arrived
    pub keyframe: bool,
    pub config: bool,          // SPS/PPS config packet
    pub data: bytes::Bytes,
}

pub struct VideoInfo { pub width: u32, pub height: u32, pub codec_string: String /* "avc1.42c01f" for WebCodecs */ , pub device_name: String }

impl Stream {
    pub async fn start(cfg: StreamConfig) -> anyhow::Result<Stream>;
    pub fn info(&self) -> VideoInfo;                       // updated when the phone rotates
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<Packet>;
    /// Config + latest keyframe and the packets after it, so a new viewer can start decoding at once.
    pub fn snapshot_for_new_viewer(&self) -> Vec<Packet>;
    /// Save the last `secs` seconds (starting at a keyframe) as MP4 (H.264 in MP4, real timestamps).
    pub async fn save_last(&self, secs: u32, path: &Path) -> anyhow::Result<SavedClip>;
    pub async fn control(&self, ev: ControlEvent) -> anyhow::Result<()>;
    pub async fn stop(self);
    pub fn is_alive(&self) -> bool;                       // false after the phone disconnects
}

pub struct SavedClip { pub path: PathBuf, pub start_host_ms: i64, pub end_host_ms: i64, pub width: u32, pub height: u32 }

pub enum ControlEvent {
    Touch { action: TouchAction /* Down|Up|Move */, x: u32, y: u32, frame_w: u32, frame_h: u32 },
    Scroll { x: u32, y: u32, frame_w: u32, frame_h: u32, h: f32, v: f32 },
    Key { keycode: u32, action: KeyAction /* Down|Up */, repeat: u32, meta: u32 },
    Text(String),
    SetClipboard { text: String, paste: bool },   // paste=true → the phone pastes into the focused field
    BackOrScreenOn,
    RotateDevice,
}

/// Frames for AI and GIFs, decoded on the CPU (openh264 crate, no ffmpeg):
pub fn extract_frames(mp4: &Path, at_ms: &[u64], max_side: u32) -> anyhow::Result<Vec<image::RgbImage>>;
pub fn write_gif(frames: &[image::RgbImage], frame_delay_ms: u16, path: &Path) -> anyhow::Result<()>;
```

Replay buffer: keep packets of the last `buffer_secs` plus everything back to the keyframe before that
window, in memory (~20–30 MB at 720p / 2.5 Mbps). The oldest keyframe group is dropped when the next one is
fully inside the window. If keyframes are too far apart for a clean cut, ask the server for a shorter
I-frame interval (scrcpy option `video_codec_options=i-frame-interval=…`, check 5.0.1 syntax) so a save
never needs more than ~2 s of extra lead.

## Tests

- Unit tests: packet header parsing, Annex-B → AVCC, ring buffer eviction, codec string from SPS, MP4 writer
  (ffprobe may be used **in tests only** to validate output: it exists on this Mac).
- Integration test (ignored by default, run with `--ignored`) against the running emulator `emulator-5554`:
  start, receive ≥ 5 s of video, `save_last(5)` → valid MP4 with duration ≈ 5 s, inject a tap and text,
  `extract_frames` gives non-empty images, `write_gif` makes a valid GIF.
