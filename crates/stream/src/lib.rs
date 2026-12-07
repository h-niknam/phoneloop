//! # phoneloop-stream
//!
//! The PhoneLoop video engine. One scrcpy-server **5.0.1** session per phone (over `adb`, no
//! other tools) gives one H.264 stream that feeds:
//!
//! * live viewers ([`Stream::subscribe`], [`Stream::subscribe_with_snapshot`]): Annex-B access
//!   units for WebCodecs (`VideoDecoder` with `codec: info().codec_string`, no `description`);
//! * the always-on replay buffer ([`Stream::save_last`] writes an MP4 in pure Rust);
//! * frames for AI and GIFs ([`extract_frames`], [`write_gif`], decoded with OpenH264).
//!
//! The same session's control socket injects touches, scrolls, keys, text and paste
//! ([`Stream::control`]).
//!
//! ## Packets for viewers
//!
//! * `config == true`: SPS/PPS only (sent at start and after every rotation). [`Stream::info`]
//!   is already updated (new size and codec string) when it is broadcast: reconfigure the
//!   decoder then. Do not feed it to WebCodecs as a chunk.
//! * `keyframe == true`: SPS + PPS + IDR in one buffer (the engine prepends the parameter sets),
//!   so every keyframe is decodable on its own: feed it as an `EncodedVideoChunk` of type `key`.
//! * other packets: type `delta`.
//! * `pts_us` is strictly increasing within a session (device clock, µs); use it as the
//!   chunk timestamp.

mod adb;
pub mod frames;
pub mod h264;
pub mod mp4;
pub mod protocol;
mod ring;
mod stream;

#[cfg(test)]
pub(crate) mod test_util;

use std::path::PathBuf;

pub use bytes;
pub use image;

pub use frames::{extract_frames, probe_mp4, write_gif};
pub use mp4::{write_mp4, Mp4Summary};
pub use ring::BufferStats;
pub use stream::{device_server_path, Stream, StreamStats};

/// Settings for one phone session.
#[derive(Debug, Clone)]
pub struct StreamConfig {
    /// The `adb` executable.
    pub adb: PathBuf,
    /// scrcpy-server 5.0.1 jar (must be exactly that version).
    pub server_jar: PathBuf,
    /// adb serial, e.g. `emulator-5554` or `192.168.1.20:5555`.
    pub serial: String,
    /// Longest side of the video in pixels (720 = "mid quality" replay). 0 = full size.
    pub max_size: u32,
    /// Video bit rate in bits per second (~2_500_000).
    pub bit_rate: u32,
    /// Frame rate cap (30). 0 = no cap.
    pub max_fps: u32,
    /// Seconds kept in the replay buffer (60).
    pub buffer_secs: u32,
    /// Open the control socket (touch, keys, text, clipboard).
    pub control: bool,
    /// Requested keyframe interval (1). 0 = server default (10 s).
    pub keyframe_interval_secs: u32,
    /// Keep the device awake while the session runs (scrcpy `--stay-awake`).
    pub stay_awake: bool,
    /// Turn the screen on when the session starts (scrcpy default; off by default here so
    /// an always-on session does not wake the phone).
    pub power_on: bool,
    /// Force a specific encoder (e.g. `c2.android.avc.encoder`); `None` = device default.
    pub video_encoder: Option<String>,
    /// Hard memory cap for the replay buffer in bytes; 0 = automatic (2x the expected size).
    pub max_buffer_bytes: usize,
    /// Extra raw `key=value` server options (scrcpy 5.0.1 names), e.g. `display_id=1`.
    pub extra_server_args: Vec<String>,
}

impl StreamConfig {
    /// Defaults: 720p, 2.5 Mbps, 30 fps, 60 s buffer, control on, keyframe every second.
    pub fn new(adb: impl Into<PathBuf>, server_jar: impl Into<PathBuf>, serial: impl Into<String>) -> Self {
        Self {
            adb: adb.into(),
            server_jar: server_jar.into(),
            serial: serial.into(),
            max_size: 720,
            bit_rate: 2_500_000,
            max_fps: 30,
            buffer_secs: 60,
            control: true,
            keyframe_interval_secs: 1,
            stay_awake: false,
            power_on: false,
            video_encoder: None,
            max_buffer_bytes: 0,
            extra_server_args: Vec::new(),
        }
    }
}

/// One encoded access unit, Annex-B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// Presentation time in µs (device clock; strictly increasing for media packets). Config
    /// packets carry the PTS of the previous frame.
    pub pts_us: u64,
    /// Host wall clock (ms since the Unix epoch) when the packet arrived.
    pub host_ms: i64,
    pub keyframe: bool,
    /// SPS/PPS config packet.
    pub config: bool,
    pub data: bytes::Bytes,
}

/// Current stream properties.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    /// WebCodecs codec string from the SPS, e.g. `avc1.42c01f`.
    pub codec_string: String,
    pub device_name: String,
}

/// A clip written by [`Stream::save_last`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedClip {
    pub path: PathBuf,
    /// Host wall clock of the first frame (arrival time, ms since epoch).
    pub start_host_ms: i64,
    pub end_host_ms: i64,
    /// Size of the first frame (if the phone rotated during the clip, later frames differ).
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    pub frames: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchAction {
    Down,
    Up,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Down,
    Up,
}

/// Input and commands sent to the phone.
///
/// Positions are given in a `frame_w` x `frame_h` coordinate space (for example the size the
/// web view draws the video at); the engine scales them to the current video size. An error is
/// returned if the frame's orientation does not match the video (the phone rotated).
#[derive(Debug, Clone, PartialEq)]
pub enum ControlEvent {
    /// One finger (pointer id "generic finger").
    Touch {
        action: TouchAction,
        x: u32,
        y: u32,
        frame_w: u32,
        frame_h: u32,
    },
    /// Mouse wheel; `h` and `v` in [-16, 16] (1.0 = one notch).
    Scroll {
        x: u32,
        y: u32,
        frame_w: u32,
        frame_h: u32,
        h: f32,
        v: f32,
    },
    /// Android key event (`KeyEvent.KEYCODE_*`, `META_*`).
    Key {
        keycode: u32,
        action: KeyAction,
        repeat: u32,
        meta: u32,
    },
    /// Type text with key events (split in 300-byte pieces). Only characters the virtual
    /// keyboard map knows (ASCII, accented Latin) can be typed: use `SetClipboard { paste: true }`
    /// for anything else (emoji, CJK).
    Text(String),
    /// Set the phone clipboard; with `paste` the phone also presses PASTE in the focused field.
    /// Waits (up to 3 s) for the device to confirm.
    SetClipboard { text: String, paste: bool },
    /// BACK, or power the screen on if it is off (down + up).
    BackOrScreenOn,
    RotateDevice,
    /// Restart the encoder: forces a new config + keyframe right away.
    ResetVideo,
}

/// Messages from the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceEvent {
    /// The phone clipboard changed (text).
    Clipboard(String),
}
