//! scrcpy 5.0.1 wire protocol (verified against the scrcpy sources at tag `v5.0.1`):
//!
//! * `server/.../device/Streamer.java` and `app/src/demuxer.c`: 12-byte headers on the video socket.
//! * `server/.../control/ControlMessageReader.java` and `app/src/control_msg.c`: control messages.
//! * `server/.../control/DeviceMessageWriter.java`: device messages (device -> computer).

use anyhow::{bail, Result};

/// Version string passed as the first server argument; must match the jar exactly.
pub const SCRCPY_VERSION: &str = "5.0.1";

/// Size of the device name field sent on the first socket (`DesktopConnection.sendDeviceMeta`).
pub const DEVICE_NAME_FIELD_LENGTH: usize = 64;

/// Codec id `"h264"` sent as the first 4 bytes of the video stream.
pub const CODEC_ID_H264: u32 = 0x6832_3634;

pub const HEADER_SIZE: usize = 12;

const FLAG_SESSION: u64 = 1 << 63;
const FLAG_CONFIG: u64 = 1 << 62;
const FLAG_KEY_FRAME: u64 = 1 << 61;
const PTS_MASK: u64 = FLAG_KEY_FRAME - 1;

/// A 12-byte header read from the video socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Header {
    /// New capture session (start, rotation, fold): the following packets have this size.
    Session {
        width: u32,
        height: u32,
        client_resized: bool,
    },
    /// A media packet of `size` bytes follows.
    Media {
        /// `None` for config packets (the server sends no PTS for them).
        pts_us: Option<u64>,
        config: bool,
        keyframe: bool,
        size: u32,
    },
}

/// Parse a video socket header.
///
/// ```text
/// session:  1000_0000 ... 0000_000R | width u32 | height u32
/// media:    0CK[PTS: 61 bits]       | packet size u32
/// ```
pub fn parse_header(buf: &[u8; HEADER_SIZE]) -> Header {
    let pts_flags = u64::from_be_bytes(buf[..8].try_into().unwrap());
    if pts_flags & FLAG_SESSION != 0 {
        return Header::Session {
            width: u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]),
            height: u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]),
            client_resized: buf[3] & 1 != 0,
        };
    }
    let config = pts_flags & FLAG_CONFIG != 0;
    Header::Media {
        pts_us: if config { None } else { Some(pts_flags & PTS_MASK) },
        config,
        keyframe: pts_flags & FLAG_KEY_FRAME != 0,
        size: u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]),
    }
}

/// Serialize a header (used by tests and fake servers).
pub fn write_header(h: &Header) -> [u8; HEADER_SIZE] {
    let mut out = [0u8; HEADER_SIZE];
    match *h {
        Header::Session {
            width,
            height,
            client_resized,
        } => {
            out[0] = 0x80;
            out[3] = client_resized as u8;
            out[4..8].copy_from_slice(&width.to_be_bytes());
            out[8..12].copy_from_slice(&height.to_be_bytes());
        }
        Header::Media {
            pts_us,
            config,
            keyframe,
            size,
        } => {
            let mut v = if config {
                FLAG_CONFIG
            } else {
                pts_us.unwrap_or(0) & PTS_MASK
            };
            if keyframe {
                v |= FLAG_KEY_FRAME;
            }
            out[..8].copy_from_slice(&v.to_be_bytes());
            out[8..12].copy_from_slice(&size.to_be_bytes());
        }
    }
    out
}

// Control message types (ControlMessage.java).
pub const TYPE_INJECT_KEYCODE: u8 = 0;
pub const TYPE_INJECT_TEXT: u8 = 1;
pub const TYPE_INJECT_TOUCH_EVENT: u8 = 2;
pub const TYPE_INJECT_SCROLL_EVENT: u8 = 3;
pub const TYPE_BACK_OR_SCREEN_ON: u8 = 4;
pub const TYPE_SET_CLIPBOARD: u8 = 9;
pub const TYPE_ROTATE_DEVICE: u8 = 11;
pub const TYPE_RESET_VIDEO: u8 = 17;

/// `ControlMessageReader.INJECT_TEXT_MAX_LENGTH` (bytes of UTF-8).
pub const INJECT_TEXT_MAX_LENGTH: usize = 300;
/// `ControlMessageReader.CLIPBOARD_TEXT_MAX_LENGTH`.
pub const CLIPBOARD_TEXT_MAX_LENGTH: usize = (1 << 18) - 14;

/// `SC_POINTER_ID_GENERIC_FINGER` (u64 -2): a finger touch, not a mouse.
pub const POINTER_ID_GENERIC_FINGER: u64 = (-2i64) as u64;

// android.view.MotionEvent / KeyEvent actions.
pub const MOTION_ACTION_DOWN: u8 = 0;
pub const MOTION_ACTION_UP: u8 = 1;
pub const MOTION_ACTION_MOVE: u8 = 2;
pub const KEY_ACTION_DOWN: u8 = 0;
pub const KEY_ACTION_UP: u8 = 1;

/// Float in [0, 1] to unsigned 16-bit fixed point (`sc_float_to_u16fp`).
pub fn float_to_u16fp(f: f32) -> u16 {
    let f = f.clamp(0.0, 1.0);
    let u = (f * 65536.0) as u32;
    u.min(0xffff) as u16
}

/// Float in [-1, 1] to signed 16-bit fixed point (`sc_float_to_i16fp`).
pub fn float_to_i16fp(f: f32) -> i16 {
    let f = f.clamp(-1.0, 1.0);
    let i = (f * 32768.0) as i32;
    i.clamp(-0x8000, 0x7fff) as i16
}

/// Largest prefix of `s` that is at most `max` bytes and ends on a char boundary.
pub fn utf8_truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Split text into pieces of at most `max` UTF-8 bytes, on char boundaries.
pub fn utf8_chunks(s: &str, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let piece = utf8_truncate(rest, max);
        if piece.is_empty() {
            break; // max smaller than one char; cannot happen with max >= 4
        }
        out.push(piece);
        rest = &rest[piece.len()..];
    }
    out
}

fn push_string(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_be_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn push_position(buf: &mut Vec<u8>, x: i32, y: i32, w: u16, h: u16) {
    buf.extend_from_slice(&x.to_be_bytes());
    buf.extend_from_slice(&y.to_be_bytes());
    buf.extend_from_slice(&w.to_be_bytes());
    buf.extend_from_slice(&h.to_be_bytes());
}

pub fn msg_inject_keycode(action: u8, keycode: u32, repeat: u32, metastate: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(14);
    b.push(TYPE_INJECT_KEYCODE);
    b.push(action);
    b.extend_from_slice(&keycode.to_be_bytes());
    b.extend_from_slice(&repeat.to_be_bytes());
    b.extend_from_slice(&metastate.to_be_bytes());
    b
}

/// Text is truncated to [`INJECT_TEXT_MAX_LENGTH`] bytes (split longer text first).
pub fn msg_inject_text(text: &str) -> Vec<u8> {
    let text = utf8_truncate(text, INJECT_TEXT_MAX_LENGTH);
    let mut b = Vec::with_capacity(5 + text.len());
    b.push(TYPE_INJECT_TEXT);
    push_string(&mut b, text);
    b
}

#[allow(clippy::too_many_arguments)]
pub fn msg_inject_touch(
    action: u8,
    pointer_id: u64,
    x: i32,
    y: i32,
    screen_w: u16,
    screen_h: u16,
    pressure: f32,
    action_button: u32,
    buttons: u32,
) -> Vec<u8> {
    let mut b = Vec::with_capacity(32);
    b.push(TYPE_INJECT_TOUCH_EVENT);
    b.push(action);
    b.extend_from_slice(&pointer_id.to_be_bytes());
    push_position(&mut b, x, y, screen_w, screen_h);
    b.extend_from_slice(&float_to_u16fp(pressure).to_be_bytes());
    b.extend_from_slice(&action_button.to_be_bytes());
    b.extend_from_slice(&buttons.to_be_bytes());
    b
}

/// `hscroll`/`vscroll` are in [-16, 16] (as in scrcpy).
pub fn msg_inject_scroll(
    x: i32,
    y: i32,
    screen_w: u16,
    screen_h: u16,
    hscroll: f32,
    vscroll: f32,
    buttons: u32,
) -> Vec<u8> {
    let mut b = Vec::with_capacity(21);
    b.push(TYPE_INJECT_SCROLL_EVENT);
    push_position(&mut b, x, y, screen_w, screen_h);
    b.extend_from_slice(&float_to_i16fp(hscroll / 16.0).to_be_bytes());
    b.extend_from_slice(&float_to_i16fp(vscroll / 16.0).to_be_bytes());
    b.extend_from_slice(&buttons.to_be_bytes());
    b
}

pub fn msg_back_or_screen_on(action: u8) -> Vec<u8> {
    vec![TYPE_BACK_OR_SCREEN_ON, action]
}

/// `sequence` != 0 asks the device for an `AckClipboard` device message.
pub fn msg_set_clipboard(sequence: u64, paste: bool, text: &str) -> Vec<u8> {
    let text = utf8_truncate(text, CLIPBOARD_TEXT_MAX_LENGTH);
    let mut b = Vec::with_capacity(14 + text.len());
    b.push(TYPE_SET_CLIPBOARD);
    b.extend_from_slice(&sequence.to_be_bytes());
    b.push(paste as u8);
    push_string(&mut b, text);
    b
}

pub fn msg_empty(msg_type: u8) -> Vec<u8> {
    vec![msg_type]
}

/// Messages sent by the device on the control socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceMessage {
    /// The device clipboard changed (clipboard autosync).
    Clipboard(String),
    /// Acknowledgement of a `SetClipboard` with a non-zero sequence.
    AckClipboard(u64),
    /// UHID output (unused by PhoneLoop, parsed to keep the stream in sync).
    UhidOutput { id: u16, data: Vec<u8> },
}

/// Try to parse one device message from the start of `buf`.
/// Returns `Ok(None)` if more bytes are needed, else the message and the bytes consumed.
pub fn parse_device_message(buf: &[u8]) -> Result<Option<(DeviceMessage, usize)>> {
    let Some(&ty) = buf.first() else {
        return Ok(None);
    };
    match ty {
        0 => {
            if buf.len() < 5 {
                return Ok(None);
            }
            let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
            if len > CLIPBOARD_TEXT_MAX_LENGTH {
                bail!("clipboard message too large: {len}");
            }
            if buf.len() < 5 + len {
                return Ok(None);
            }
            let text = String::from_utf8_lossy(&buf[5..5 + len]).into_owned();
            Ok(Some((DeviceMessage::Clipboard(text), 5 + len)))
        }
        1 => {
            if buf.len() < 9 {
                return Ok(None);
            }
            let seq = u64::from_be_bytes(buf[1..9].try_into().unwrap());
            Ok(Some((DeviceMessage::AckClipboard(seq), 9)))
        }
        2 => {
            if buf.len() < 5 {
                return Ok(None);
            }
            let id = u16::from_be_bytes([buf[1], buf[2]]);
            let len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
            if buf.len() < 5 + len {
                return Ok(None);
            }
            let data = buf[5..5 + len].to_vec();
            Ok(Some((DeviceMessage::UhidOutput { id, data }, 5 + len)))
        }
        other => bail!("unknown device message type {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_session_header() {
        let buf = [0x80, 0, 0, 0, 0, 0, 0x02, 0xd0, 0, 0, 0x06, 0x40];
        assert_eq!(
            parse_header(&buf),
            Header::Session {
                width: 720,
                height: 1600,
                client_resized: false
            }
        );
        let buf = [0x80, 0, 0, 1, 0, 0, 0x02, 0xd0, 0, 0, 0x06, 0x40];
        assert!(matches!(
            parse_header(&buf),
            Header::Session {
                client_resized: true,
                ..
            }
        ));
    }

    #[test]
    fn parse_media_headers() {
        // config packet: only the config flag, no PTS
        let buf = [0x40, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 27];
        assert_eq!(
            parse_header(&buf),
            Header::Media {
                pts_us: None,
                config: true,
                keyframe: false,
                size: 27
            }
        );
        // key frame with PTS 0x0000_0123_4567_89ab
        let buf = [0x20, 0, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0, 0x01, 0, 0];
        assert_eq!(
            parse_header(&buf),
            Header::Media {
                pts_us: Some(0x0123_4567_89ab),
                config: false,
                keyframe: true,
                size: 65536
            }
        );
        // P frame with the largest PTS
        let buf = [0x1f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0x10, 0];
        assert_eq!(
            parse_header(&buf),
            Header::Media {
                pts_us: Some((1 << 61) - 1),
                config: false,
                keyframe: false,
                size: 4096
            }
        );
    }

    #[test]
    fn header_roundtrip() {
        for h in [
            Header::Session {
                width: 1080,
                height: 2400,
                client_resized: false,
            },
            Header::Media {
                pts_us: None,
                config: true,
                keyframe: false,
                size: 30,
            },
            Header::Media {
                pts_us: Some(123_456_789),
                config: false,
                keyframe: true,
                size: 9000,
            },
        ] {
            assert_eq!(parse_header(&write_header(&h)), h);
        }
    }

    // Expected bytes copied from scrcpy v5.0.1 app/tests/test_control_msg_serialize.c
    #[test]
    fn serialize_inject_keycode() {
        // AKEY_EVENT_ACTION_UP, AKEYCODE_ENTER, repeat 5, AMETA_SHIFT_ON | AMETA_SHIFT_LEFT_ON
        assert_eq!(
            msg_inject_keycode(1, 0x42, 5, 0x41),
            vec![0, 1, 0, 0, 0, 0x42, 0, 0, 0, 5, 0, 0, 0, 0x41]
        );
    }

    #[test]
    fn serialize_inject_text() {
        let mut expected = vec![1, 0, 0, 0, 0x0d];
        expected.extend_from_slice(b"hello, world!");
        assert_eq!(msg_inject_text("hello, world!"), expected);
        let long = "a".repeat(400);
        let msg = msg_inject_text(&long);
        assert_eq!(msg.len(), 5 + 300);
        assert_eq!(&msg[1..5], &[0, 0, 0x01, 0x2c]);
    }

    #[test]
    fn serialize_inject_touch() {
        let msg = msg_inject_touch(0, 0x1234567887654321, 100, 200, 1080, 1920, 1.0, 1, 1);
        assert_eq!(
            msg,
            vec![
                2, 0x00, 0x12, 0x34, 0x56, 0x78, 0x87, 0x65, 0x43, 0x21, 0x00, 0x00, 0x00, 0x64,
                0x00, 0x00, 0x00, 0xc8, 0x04, 0x38, 0x07, 0x80, 0xff, 0xff, 0x00, 0x00, 0x00,
                0x01, 0x00, 0x00, 0x00, 0x01,
            ]
        );
    }

    #[test]
    fn serialize_inject_scroll() {
        let msg = msg_inject_scroll(260, 1026, 1080, 1920, 16.0, -16.0, 1);
        assert_eq!(
            msg,
            vec![
                3, 0x00, 0x00, 0x01, 0x04, 0x00, 0x00, 0x04, 0x02, 0x04, 0x38, 0x07, 0x80, 0x7f,
                0xff, 0x80, 0x00, 0x00, 0x00, 0x00, 0x01,
            ]
        );
    }

    #[test]
    fn serialize_back_rotate_clipboard() {
        assert_eq!(msg_back_or_screen_on(1), vec![4, 1]);
        assert_eq!(msg_empty(TYPE_ROTATE_DEVICE), vec![11]);
        let mut expected = vec![9, 1, 2, 3, 4, 5, 6, 7, 8, 1, 0, 0, 0, 0x0d];
        expected.extend_from_slice(b"hello, world!");
        assert_eq!(
            msg_set_clipboard(0x0102030405060708, true, "hello, world!"),
            expected
        );
    }

    #[test]
    fn fixed_point() {
        assert_eq!(float_to_u16fp(1.0), 0xffff);
        assert_eq!(float_to_u16fp(0.0), 0);
        assert_eq!(float_to_u16fp(0.5), 0x8000);
        assert_eq!(float_to_i16fp(1.0), 0x7fff);
        assert_eq!(float_to_i16fp(-1.0), -0x8000);
        assert_eq!(float_to_i16fp(0.0), 0);
    }

    #[test]
    fn utf8_chunking() {
        let s = "héllo wörld";
        for max in 4..s.len() + 2 {
            let chunks = utf8_chunks(s, max);
            assert!(chunks.iter().all(|c| c.len() <= max));
            assert_eq!(chunks.concat(), s);
        }
    }

    #[test]
    fn device_messages() {
        let mut buf = vec![0, 0, 0, 0, 3, b'a', b'b', b'c', 1, 0, 0, 0, 0, 0, 0, 0, 7];
        let (m, n) = parse_device_message(&buf).unwrap().unwrap();
        assert_eq!(m, DeviceMessage::Clipboard("abc".into()));
        buf.drain(..n);
        let (m, n) = parse_device_message(&buf).unwrap().unwrap();
        assert_eq!(m, DeviceMessage::AckClipboard(7));
        assert_eq!(n, 9);
        assert_eq!(parse_device_message(&[0, 0, 0]).unwrap(), None);
        assert!(parse_device_message(&[42]).is_err());
    }
}
