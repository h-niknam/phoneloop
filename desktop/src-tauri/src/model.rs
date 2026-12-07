//! Shared data shapes: timeline events, device and bug views, the state the UI renders.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where an action came from. "Mac" means "from the computer" (also on Windows; the UI says "Computer").
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Computer,
    Phone,
    Ai,
    Log,
    /// A network call the app logged (see http_log).
    Net,
    Crash,
    System,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub id: u64,
    /// Host wall clock, ms since epoch.
    pub t: i64,
    pub source: Source,
    /// screen | tap | long_press | text | scroll | key | paste | type | toggle | log | crash | anr | install | note
    pub kind: String,
    /// One human line: `Tapped "Sign in"`.
    pub text: String,
    /// Raw details (element id, bounds, field, value, stack…).
    #[serde(default)]
    pub data: Value,
    /// "error" | "warn" | null
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct Toggles {
    pub dark: bool,
    pub font: bool,
    pub taps: bool,
    pub awake: bool,
    pub no_anim: bool,
    pub bounds: bool,
    pub reverse: Vec<u16>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeviceView {
    pub serial: String,
    pub name: String,
    pub android: String,
    pub battery: Option<u8>,
    /// wifi | usb | emulator
    pub transport: String,
    pub ip: Option<String>,
    /// online | offline | unauthorized
    pub status: String,
    /// ready | missing | needs_setup | setting_up
    pub companion: String,
    /// The replay buffer is running.
    pub recording: bool,
    /// Seconds currently held in the replay buffer (0..=60).
    pub buffered: u32,
    pub foreground: Option<String>,
    pub screen: Option<String>,
    pub toggles: Toggles,
    pub mirror_open: bool,
    /// When the screen recording started (ms since epoch), while one runs.
    pub clip_since: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BugSummary {
    pub id: String,
    pub title: String,
    pub device: String,
    pub created: i64,
    pub dir: String,
    pub crash: bool,
    pub auto: bool,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct AiView {
    pub url: String,
    pub claude: bool,
    pub cursor: bool,
    pub codex: bool,
    /// Last tool an AI called, e.g. `tap "Apply"`, with its time.
    pub last_call: Option<String>,
    pub last_call_t: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct PairingView {
    /// waiting | pairing | connecting | done | failed
    pub stage: String,
    pub qr_svg: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct StateView {
    pub devices: Vec<DeviceView>,
    pub active: Option<String>,
    pub recent: Vec<Event>,
    pub bugs: Vec<BugSummary>,
    pub ai: AiView,
    pub pairing: Option<PairingView>,
    pub buffer_secs: u32,
    pub busy: Option<String>,
}
