//! MCP server (Streamable HTTP, JSON responses): gives AI coding tools the connected phone.
//!
//! Design: tools act like a careful tester. Read the screen as a list of elements (fast, from the
//! companion's accessibility tree), act by element text or id rather than pixels, see results as
//! screenshots, and get whole bug bundles (steps + crash + logs + key frames) in one call.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use base64::Engine;
use phoneloop_stream::{ControlEvent, KeyAction, TouchAction};
use serde_json::{json, Value};

use crate::device::Device;
use crate::manager::Manager;
use crate::model::Source;
use crate::util::{now_ms, truncate};

const PROTOCOL: &str = "2025-06-18";

pub async fn handle(m: &Arc<Manager>, req: Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(json!({}));
    let id = id?; // notifications get no reply
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "phoneloop", "title": "PhoneLoop", "version": env!("CARGO_PKG_VERSION")},
            "instructions": INSTRUCTIONS,
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            m.note_ai_call(describe_call(&name, &args));
            match call(m, &name, &args).await {
                Ok(content) => Ok(json!({"content": content, "isError": false})),
                Err(e) => Ok(json!({"content": [text(format!("{e:#}"))], "isError": true})),
            }
        }
        "resources/list" => Ok(json!({"resources": []})),
        "prompts/list" => Ok(json!({"prompts": []})),
        _ => Err(json!({"code": -32601, "message": format!("unknown method {method}")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

const INSTRUCTIONS: &str = "PhoneLoop connects you to the user's real Android phone (or emulator). \
It always keeps the last minute of the screen plus every tap, typed text, screen change, app log line and crash. \
Typical loop: get_bug (what went wrong, with steps, crash, logs and key frames) → fix the code → install_app → replay_bug or drive the app with read_screen/tap/type_text → check with screenshot, get_logs and wait_for. \
Prefer read_screen + tap by text/id over coordinates. Every action you take is shown to the user in PhoneLoop's activity log as done by AI.";

fn text(s: impl Into<String>) -> Value {
    json!({"type": "text", "text": s.into()})
}

fn image_png(bytes: &[u8]) -> Value {
    json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(bytes), "mimeType": "image/png"})
}

fn image_jpeg(bytes: &[u8]) -> Value {
    json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(bytes), "mimeType": "image/jpeg"})
}

fn describe_call(name: &str, a: &Value) -> String {
    let s = |k: &str| a.get(k).and_then(Value::as_str).map(|v| truncate(v, 30));
    match name {
        "tap" => format!("tap {}", s("text").map(|t| format!("\"{t}\"")).or(s("id")).unwrap_or_else(|| "a point".into())),
        "type_text" => "type text".into(),
        other => other.replace('_', " "),
    }
}

fn tool(name: &str, title: &str, description: &str, props: Value, required: &[&str], read_only: bool) -> Value {
    json!({
        "name": name, "title": title, "description": description,
        "inputSchema": {"type": "object", "properties": props, "required": required},
        "annotations": {"readOnlyHint": read_only, "openWorldHint": false},
    })
}

fn serial_prop() -> Value {
    json!({"type": "string", "description": "Phone serial from list_phones. Omit to use the phone selected in PhoneLoop."})
}

pub fn tools() -> Vec<Value> {
    let p = serial_prop;
    vec![
        tool("list_phones", "List phones", "Connected phones: name, Android version, connection, battery, the app on screen, whether the 1-minute replay is running.", json!({}), &[], true),
        tool("get_bug", "Get a bug", "A saved bug: title, steps with times, crash stack, app log errors, device and app version, plus key frames from the replay video. Without `id` returns the newest bug. Bugs are saved by the user (⌘⇧B / Ctrl+Shift+B), automatically on every crash, or by capture_bug.",
            json!({"id": {"type": "string", "description": "Bug id from list_bugs; omit for the newest."}, "frames": {"type": "integer", "description": "How many key frames to include (0-12, default 6)."}}), &[], true),
        tool("list_bugs", "List bugs", "Saved bugs, newest first: id, title, phone, time, crash or not.", json!({"limit": {"type": "integer"}}), &[], true),
        tool("capture_bug", "Save the last minute", "Saves the last minute right now as a bug (video, steps, logs, crash) and returns it like get_bug.", json!({"serial": p(), "frames": {"type": "integer"}}), &[], false),
        tool("screenshot", "Screenshot", "Current screen of the phone as an image.", json!({"serial": p()}), &[], true),
        tool("read_screen", "Read the screen", "The elements on screen as a compact list: index, type, text, id, center point, and flags (clickable, editable, focused, password, scrollable). Use the text or id with tap/type_text.", json!({"serial": p(), "all": {"type": "boolean", "description": "Include non-interactive text too (default true)."}}), &[], true),
        tool("tap", "Tap", "Taps an element by visible `text` (exact or contained, case-insensitive) or by `id`, or a point `x`,`y` in screen pixels. Waits up to `wait_s` seconds for the element to appear.",
            json!({"serial": p(), "text": {"type": "string"}, "id": {"type": "string"}, "x": {"type": "integer"}, "y": {"type": "integer"}, "long": {"type": "boolean"}, "wait_s": {"type": "number"}}), &[], false),
        tool("type_text", "Type text", "Types text into the focused field, or first taps the field given by `field` (its hint, text or id). `clear` empties it first. `submit` presses Enter after.",
            json!({"serial": p(), "text": {"type": "string"}, "field": {"type": "string"}, "clear": {"type": "boolean"}, "submit": {"type": "boolean"}}), &["text"], false),
        tool("swipe", "Swipe or scroll", "Scrolls the screen: direction up | down | left | right (content moves the other way, like a finger). Or explicit x1,y1,x2,y2.",
            json!({"serial": p(), "direction": {"type": "string", "enum": ["up", "down", "left", "right"]}, "x1": {"type": "integer"}, "y1": {"type": "integer"}, "x2": {"type": "integer"}, "y2": {"type": "integer"}}), &[], false),
        tool("press_key", "Press a key", "back | home | recents | enter | delete | tab | escape | volume_up | volume_down | power", json!({"serial": p(), "key": {"type": "string"}}), &["key"], false),
        tool("get_logs", "App logs", "App log lines (logcat of the app on screen, or of `package`) from the last `seconds` (default 60), filtered by `level` (V/D/I/W/E, default I) and optional `grep` text. Crashes are included.",
            json!({"serial": p(), "seconds": {"type": "integer"}, "level": {"type": "string"}, "grep": {"type": "string"}, "package": {"type": "string"}}), &[], true),
        tool("get_timeline", "Activity log", "Everything that happened in the last `seconds` (default 60): screens, taps, typed text (passwords hidden), toggles, AI actions, errors and crashes, with times and who did it (phone, computer, AI).",
            json!({"serial": p(), "seconds": {"type": "integer"}}), &[], true),
        tool("install_app", "Install app", "Installs an APK file from this computer (keeps data) and optionally launches it. Use after building a fix (e.g. app/build/outputs/apk/debug/app-debug.apk).",
            json!({"serial": p(), "apk": {"type": "string", "description": "Absolute path to the .apk"}, "launch": {"type": "boolean", "description": "Launch after install (default true)"}}), &["apk"], false),
        tool("launch_app", "Launch app", "Starts an app by package. `restart` force-stops it first; `clear_data` wipes its data first (fresh install state).",
            json!({"serial": p(), "package": {"type": "string"}, "restart": {"type": "boolean"}, "clear_data": {"type": "boolean"}}), &["package"], false),
        tool("replay_bug", "Replay a bug", "Repeats a saved bug's steps on the phone (taps by element, typed text), then reports each step and whether the app crashed again, with a final screenshot. Use to check a fix. Password steps need `inputs` {\"Password\": \"…\"}.",
            json!({"serial": p(), "id": {"type": "string", "description": "Bug id; omit for the newest."}, "restart_app": {"type": "boolean", "description": "Restart the app first (default true)"}, "inputs": {"type": "object", "description": "Values for fields whose text was hidden, by field name."}}), &[], false),
        tool("wait_for", "Wait for", "Waits until `text` is on screen, or until an event happens (`event`: crash | screen | log_error | network (a call the app logged) | any), up to `timeout_s` (default 10). Returns what happened.",
            json!({"serial": p(), "text": {"type": "string"}, "event": {"type": "string", "enum": ["crash", "screen", "log_error", "network", "any"]}, "timeout_s": {"type": "number"}}), &[], true),
        tool("set_condition", "Set a test condition", "Phone settings for testing: dark (dark mode), font (big font), taps (show touches), awake (keep screen on), no_anim (animations off), bounds (layout bounds). `on` true/false.",
            json!({"serial": p(), "name": {"type": "string", "enum": ["dark", "font", "taps", "awake", "no_anim", "bounds"]}, "on": {"type": "boolean"}}), &["name", "on"], false),
        tool("check_screen", "Check this screen", "Screenshots the current screen in several conditions (normal, dark mode, big font) and restores the phone after. Use for visual QA.",
            json!({"serial": p()}), &[], false),
        tool("open_link", "Open link", "Opens a deep link or URL on the phone (am start -a VIEW).", json!({"serial": p(), "url": {"type": "string"}}), &["url"], false),
        tool("forward_port", "Phone localhost → computer", "Makes the phone's localhost:<port> reach this computer's localhost:<port> (adb reverse), e.g. 8081 for Metro/Expo, 5173 for Vite, 3000 for a local API.",
            json!({"serial": p(), "port": {"type": "integer"}, "on": {"type": "boolean"}}), &["port"], false),
    ]
}

async fn call(m: &Arc<Manager>, name: &str, a: &Value) -> Result<Vec<Value>> {
    let serial = a.get("serial").and_then(Value::as_str);
    match name {
        "list_phones" => {
            let s = m.state();
            if s.devices.is_empty() {
                return Ok(vec![text("No phone is connected. Ask the user to open PhoneLoop and connect one.")]);
            }
            let lines: Vec<String> = s
                .devices
                .iter()
                .map(|d| {
                    format!(
                        "{}{} — serial {} · Android {} · {} · battery {} · on screen: {} · replay {} · phone app {}",
                        d.name,
                        if s.active.as_deref() == Some(&d.serial) { " (selected)" } else { "" },
                        d.serial,
                        d.android,
                        d.transport,
                        d.battery.map(|b| format!("{b}%")).unwrap_or("?".into()),
                        d.foreground.clone().unwrap_or("?".into()),
                        if d.recording { format!("running ({} s held)", d.buffered) } else { "starting".into() },
                        d.companion,
                    )
                })
                .collect();
            Ok(vec![text(lines.join("\n"))])
        }
        "list_bugs" => {
            let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(15) as usize;
            let bugs = m.bugs.list();
            if bugs.is_empty() {
                return Ok(vec![text("No bugs saved yet. The user saves one with ⌘⇧B / Ctrl+Shift+B; crashes are saved automatically.")]);
            }
            let lines: Vec<String> = bugs
                .iter()
                .take(limit)
                .map(|b| format!("{} — {} · {} · {}{}", b.id, b.title, b.device, ago(b.created), if b.auto { " · auto" } else { "" }))
                .collect();
            Ok(vec![text(lines.join("\n"))])
        }
        "get_bug" => {
            let id = match a.get("id").and_then(Value::as_str) {
                Some(id) => id.to_string(),
                None => m.bugs.latest().ok_or_else(|| anyhow!("No bugs saved yet."))?.id,
            };
            bug_content(m, &id, a.get("frames").and_then(Value::as_u64).unwrap_or(6) as usize)
        }
        "capture_bug" => {
            let b = m.capture_bug(serial, false).await?;
            bug_content(m, &b.id, a.get("frames").and_then(Value::as_u64).unwrap_or(4) as usize)
        }
        "screenshot" => {
            let dev = m.device(serial)?;
            let png = m.adb.screencap_png(&dev.serial).await?;
            Ok(vec![image_png(&downscale_png(&png, 1000)?)])
        }
        "read_screen" => {
            let dev = m.device(serial)?;
            let (lines, _) = read_screen(m, &dev, a.get("all").and_then(Value::as_bool).unwrap_or(true)).await?;
            Ok(vec![text(lines)])
        }
        "tap" => {
            let dev = m.device(serial)?;
            let long = a.get("long").and_then(Value::as_bool).unwrap_or(false);
            let (x, y, label) = if let (Some(x), Some(y)) = (a.get("x").and_then(Value::as_u64), a.get("y").and_then(Value::as_u64)) {
                (x as u32, y as u32, format!("({x}, {y})"))
            } else {
                let want_text = a.get("text").and_then(Value::as_str);
                let want_id = a.get("id").and_then(Value::as_str);
                if want_text.is_none() && want_id.is_none() {
                    bail!("give text, id, or x and y");
                }
                let wait = a.get("wait_s").and_then(Value::as_f64).unwrap_or(3.0);
                let node = find_node(m, &dev, want_text, want_id, false, wait).await?;
                let (cx, cy) = center(&node);
                (cx, cy, node_label(&node))
            };
            tap_point(m, &dev, x, y, long).await?;
            tokio::time::sleep(Duration::from_millis(500)).await;
            Ok(vec![text(format!("Tapped {label}."))])
        }
        "type_text" => {
            let dev = m.device(serial)?;
            let value = a.get("text").and_then(Value::as_str).unwrap_or("");
            if let Some(field) = a.get("field").and_then(Value::as_str) {
                let node = find_node(m, &dev, Some(field), Some(field), true, 3.0).await?;
                let (cx, cy) = center(&node);
                tap_point(m, &dev, cx, cy, false).await?;
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            if a.get("clear").and_then(Value::as_bool).unwrap_or(false) {
                // Select all + delete.
                key(m, &dev, 29, 4096).await?; // KEYCODE_A with META_CTRL_ON
                key(m, &dev, 67, 0).await?;
            }
            // The phone's key map only covers ASCII/Latin; paste anything else (emoji, CJK, Persian…).
            if value.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
                dev.input(ControlEvent::Text(value.to_string()), Source::Ai).await?;
            } else {
                dev.input(ControlEvent::SetClipboard { text: value.to_string(), paste: true }, Source::Ai).await?;
            }
            if a.get("submit").and_then(Value::as_bool).unwrap_or(false) {
                key(m, &dev, 66, 0).await?;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            Ok(vec![text(format!("Typed {} characters.", value.chars().count()))])
        }
        "swipe" => {
            let dev = m.device(serial)?;
            let (w, h) = screen_size(m, &dev).await;
            let (x1, y1, x2, y2) = match a.get("direction").and_then(Value::as_str) {
                Some("up") => (w / 2, h * 3 / 4, w / 2, h / 4),
                Some("down") => (w / 2, h / 4, w / 2, h * 3 / 4),
                Some("left") => (w * 4 / 5, h / 2, w / 5, h / 2),
                Some("right") => (w / 5, h / 2, w * 4 / 5, h / 2),
                _ => (
                    a["x1"].as_u64().unwrap_or(0) as u32,
                    a["y1"].as_u64().unwrap_or(0) as u32,
                    a["x2"].as_u64().unwrap_or(0) as u32,
                    a["y2"].as_u64().unwrap_or(0) as u32,
                ),
            };
            m.adb.shell(&dev.serial, &format!("input swipe {x1} {y1} {x2} {y2} 300")).await?;
            dev.push(Source::Ai, "scroll", "AI swiped".into(), json!({"from": [x1, y1], "to": [x2, y2]}), None);
            tokio::time::sleep(Duration::from_millis(400)).await;
            Ok(vec![text("Swiped.")])
        }
        "press_key" => {
            let dev = m.device(serial)?;
            let k = a.get("key").and_then(Value::as_str).unwrap_or("").to_lowercase();
            let code = match k.as_str() {
                "back" => 4,
                "home" => 3,
                "recents" | "app_switch" => 187,
                "enter" => 66,
                "delete" | "backspace" => 67,
                "tab" => 61,
                "escape" => 111,
                "volume_up" => 24,
                "volume_down" => 25,
                "power" => 26,
                other => bail!("unknown key {other}"),
            };
            key(m, &dev, code, 0).await?;
            dev.push(Source::Ai, "key", format!("AI pressed {k}"), json!({"key": k}), None);
            Ok(vec![text(format!("Pressed {k}."))])
        }
        "get_logs" => {
            let dev = m.device(serial)?;
            let secs = a.get("seconds").and_then(Value::as_i64).unwrap_or(60);
            let min_level = a.get("level").and_then(Value::as_str).and_then(|s| s.chars().next()).unwrap_or('I').to_ascii_uppercase();
            let grep = a.get("grep").and_then(Value::as_str).map(str::to_lowercase);
            let rank = |c: char| "VDIWEF".find(c).unwrap_or(0);
            let offset = dev.clock_offset.load(std::sync::atomic::Ordering::Relaxed);
            let lines: Vec<String> = if let Some(pkg) = a.get("package").and_then(Value::as_str) {
                let out = m.adb.shell_t(&dev.serial, &format!("logcat -d -v epoch -t 3000 --pid=$(pidof {pkg} | cut -d' ' -f1)"), 15).await.unwrap_or_default();
                out.lines().filter_map(crate::logcat::parse).filter(|l| l.t + offset >= now_ms() - secs * 1000).filter(|l| rank(l.level) >= rank(min_level)).map(|l| l.format(offset)).collect()
            } else {
                dev.logs.lock().iter().filter(|l| l.t + offset >= now_ms() - secs * 1000 && rank(l.level) >= rank(min_level)).map(|l| l.format(offset)).collect()
            };
            let lines: Vec<String> = lines.into_iter().filter(|l| grep.as_ref().map(|g| l.to_lowercase().contains(g)).unwrap_or(true)).collect();
            let crashes: Vec<String> = dev
                .timeline
                .lock()
                .since(now_ms() - secs * 1000)
                .into_iter()
                .filter(|e| e.source == Source::Crash)
                .map(|e| format!("{}\n{}", e.text, e.data.get("stack").and_then(Value::as_str).unwrap_or("")))
                .collect();
            let mut out = String::new();
            if !crashes.is_empty() {
                out += &format!("CRASHES:\n{}\n\n", crashes.join("\n\n"));
            }
            let n = lines.len();
            let shown: Vec<&String> = lines.iter().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect();
            out += &format!("{n} log lines (showing last {}):\n", shown.len());
            for l in shown {
                out += &truncate(l, 400);
                out.push('\n');
            }
            if n == 0 && crashes.is_empty() {
                out = format!("No app log lines at level {min_level}+ in the last {secs} s. (Logs are kept for the app on screen.)");
            }
            Ok(vec![text(out)])
        }
        "get_timeline" => {
            let dev = m.device(serial)?;
            let secs = a.get("seconds").and_then(Value::as_i64).unwrap_or(60);
            let evs = dev.timeline.lock().since(now_ms() - secs * 1000);
            if evs.is_empty() {
                return Ok(vec![text(format!("Nothing happened in the last {secs} s."))]);
            }
            let now = now_ms();
            let lines: Vec<String> = evs.iter().map(|e| format!("-{:.1}s [{}] {}", (now - e.t) as f64 / 1000.0, src(e.source), e.text)).collect();
            Ok(vec![text(lines.join("\n"))])
        }
        "install_app" => {
            let dev = m.device(serial)?;
            let apk = a.get("apk").and_then(Value::as_str).ok_or_else(|| anyhow!("apk path needed"))?;
            let path = std::path::PathBuf::from(apk);
            if !path.exists() {
                bail!("no file at {apk}");
            }
            m.adb.install(&dev.serial, &path).await?;
            let pkg = apk_package(m, &dev, &path).await;
            dev.push(Source::Ai, "install", format!("AI installed {}", pkg.clone().unwrap_or_else(|| path.file_name().unwrap_or_default().to_string_lossy().into())), json!({"apk": apk, "pkg": pkg}), None);
            if a.get("launch").and_then(Value::as_bool).unwrap_or(true) {
                if let Some(p) = &pkg {
                    launch(m, &dev, p, true, false).await?;
                    return Ok(vec![text(format!("Installed and launched {p}."))]);
                }
            }
            Ok(vec![text(format!("Installed {}.", pkg.unwrap_or_else(|| apk.to_string())))])
        }
        "launch_app" => {
            let dev = m.device(serial)?;
            let pkg = a.get("package").and_then(Value::as_str).ok_or_else(|| anyhow!("package needed"))?;
            launch(m, &dev, pkg, a.get("restart").and_then(Value::as_bool).unwrap_or(false), a.get("clear_data").and_then(Value::as_bool).unwrap_or(false)).await?;
            Ok(vec![text(format!("Launched {pkg}."))])
        }
        "replay_bug" => replay_bug(m, serial, a).await,
        "wait_for" => {
            let dev = m.device(serial)?;
            let timeout = a.get("timeout_s").and_then(Value::as_f64).unwrap_or(10.0).min(120.0);
            let deadline = std::time::Instant::now() + Duration::from_secs_f64(timeout);
            if let Some(t) = a.get("text").and_then(Value::as_str) {
                while std::time::Instant::now() < deadline {
                    if let Ok((_, nodes)) = read_screen(m, &dev, true).await {
                        if let Some(n) = nodes.iter().find(|n| matches_text(n, t)) {
                            return Ok(vec![text(format!("Found {} on screen.", node_label(n)))]);
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                return Ok(vec![text(format!("\"{t}\" did not appear within {timeout} s."))]);
            }
            let want = a.get("event").and_then(Value::as_str).unwrap_or("any").to_string();
            let mut rx = dev.events.subscribe();
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                match tokio::time::timeout(left, rx.recv()).await {
                    Ok(Ok(e)) => {
                        let hit = match want.as_str() {
                            "crash" => e.source == Source::Crash,
                            "screen" => e.kind == "screen",
                            "log_error" => e.source == Source::Log,
                            "network" => e.source == Source::Net,
                            _ => e.source != Source::Ai,
                        };
                        if hit {
                            let extra = e.data.get("stack").and_then(Value::as_str).map(|s| format!("\n{}", truncate(s, 3000))).unwrap_or_default();
                            return Ok(vec![text(format!("[{}] {}{}", src(e.source), e.text, extra))]);
                        }
                    }
                    Ok(Err(_)) => continue,
                    Err(_) => return Ok(vec![text(format!("No {want} event within {timeout} s."))]),
                }
            }
        }
        "set_condition" => {
            let name = a.get("name").and_then(Value::as_str).ok_or_else(|| anyhow!("name needed"))?;
            let on = a.get("on").and_then(Value::as_bool).unwrap_or(true);
            let msg = m.toggle(serial, name, on).await?;
            Ok(vec![text(format!("{msg}."))])
        }
        "check_screen" => {
            let dev = m.device(serial)?;
            let before = dev.toggles.read().clone();
            let mut out = vec![];
            let shots: [(&str, Option<(&str, bool)>); 3] = [("Normal", None), ("Dark mode", Some(("dark", !before.dark))), ("Big font", Some(("font", !before.font)))];
            for (label, change) in shots {
                if let Some((n, on)) = change {
                    m.toggle(Some(&dev.serial), n, on).await?;
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                }
                let png = m.adb.screencap_png(&dev.serial).await?;
                out.push(text(label));
                out.push(image_png(&downscale_png(&png, 640)?));
                if let Some((n, on)) = change {
                    m.toggle(Some(&dev.serial), n, !on).await?;
                    tokio::time::sleep(Duration::from_millis(800)).await;
                }
            }
            Ok(out)
        }
        "open_link" => {
            let dev = m.device(serial)?;
            let url = a.get("url").and_then(Value::as_str).ok_or_else(|| anyhow!("url needed"))?;
            let out = m.adb.shell(&dev.serial, &format!("am start -a android.intent.action.VIEW -d '{}'", url.replace('\'', "'\\''"))).await?;
            dev.push(Source::Ai, "link", format!("AI opened {}", truncate(url, 60)), json!({"url": url}), None);
            if out.contains("Error") {
                bail!(out);
            }
            Ok(vec![text(format!("Opened {url}."))])
        }
        "forward_port" => {
            let port = a.get("port").and_then(Value::as_u64).ok_or_else(|| anyhow!("port needed"))? as u16;
            let msg = m.reverse(serial, port, a.get("on").and_then(Value::as_bool).unwrap_or(true)).await?;
            Ok(vec![text(format!("{msg}."))])
        }
        other => bail!("unknown tool {other}"),
    }
}

fn src(s: Source) -> &'static str {
    match s {
        Source::Computer => "computer",
        Source::Phone => "phone",
        Source::Ai => "AI",
        Source::Log => "log",
        Source::Net => "network",
        Source::Crash => "CRASH",
        Source::System => "system",
    }
}

fn ago(t: i64) -> String {
    let s = (now_ms() - t) / 1000;
    if s < 60 {
        format!("{s} s ago")
    } else if s < 3600 {
        format!("{} min ago", s / 60)
    } else if s < 86400 {
        format!("{} h ago", s / 3600)
    } else {
        format!("{} days ago", s / 86400)
    }
}

fn bug_content(m: &Arc<Manager>, id: &str, frames: usize) -> Result<Vec<Value>> {
    let b = m.bugs.get(id).ok_or_else(|| anyhow!("no bug {id}"))?;
    let md = m.bugs.summary_text(id)?;
    let mut out = vec![text(format!("Bug id: {}\nFolder: {}\n\n{}", b.id, b.dir, md))];
    for (t, path) in m.bugs.pick_frames(id, frames.min(12)) {
        if let Ok(bytes) = std::fs::read(&path) {
            out.push(text(format!("Frame at {:.1} s into the replay:", t as f64 / 1000.0)));
            out.push(image_jpeg(&bytes));
        }
    }
    Ok(out)
}

fn downscale_png(png: &[u8], max_side: u32) -> Result<Vec<u8>> {
    let img = image::load_from_memory(png)?;
    let img = if img.width().max(img.height()) > max_side { img.resize(max_side, max_side, image::imageops::FilterType::Triangle) } else { img };
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)?;
    Ok(out)
}

async fn screen_size(m: &Arc<Manager>, dev: &Arc<Device>) -> (u32, u32) {
    let out = m.adb.shell(&dev.serial, "wm size").await.unwrap_or_default();
    let last = out.lines().last().unwrap_or("").rsplit(' ').next().unwrap_or("");
    let (w, h) = last.split_once('x').unwrap_or(("1080", "2400"));
    (w.trim().parse().unwrap_or(1080), h.trim().parse().unwrap_or(2400))
}

/// Taps through the video session when it runs (so the action is attributed), else adb input.
async fn tap_point(m: &Arc<Manager>, dev: &Arc<Device>, x: u32, y: u32, long: bool) -> Result<()> {
    let (w, h) = screen_size(m, dev).await;
    if dev.stream().is_some() {
        let down = ControlEvent::Touch { action: TouchAction::Down, x, y, frame_w: w, frame_h: h };
        dev.input(down, Source::Ai).await?;
        tokio::time::sleep(Duration::from_millis(if long { 800 } else { 60 })).await;
        dev.input(ControlEvent::Touch { action: TouchAction::Up, x, y, frame_w: w, frame_h: h }, Source::Ai).await?;
    } else {
        dev.timeline.lock().expect(Source::Ai, crate::timeline::PendingKind::Tap, 1500);
        let cmd = if long { format!("input swipe {x} {y} {x} {y} 800") } else { format!("input tap {x} {y}") };
        m.adb.shell(&dev.serial, &cmd).await?;
    }
    Ok(())
}

async fn key(m: &Arc<Manager>, dev: &Arc<Device>, code: u32, meta: u32) -> Result<()> {
    if dev.stream().is_some() {
        dev.input(ControlEvent::Key { keycode: code, action: KeyAction::Down, repeat: 0, meta }, Source::Ai).await?;
        dev.input(ControlEvent::Key { keycode: code, action: KeyAction::Up, repeat: 0, meta }, Source::Ai).await?;
    } else {
        m.adb.shell(&dev.serial, &format!("input keyevent {code}")).await?;
    }
    Ok(())
}

/// Screen elements, from the companion's accessibility tree (fast) or uiautomator (fallback).
async fn read_screen(m: &Arc<Manager>, dev: &Arc<Device>, all: bool) -> Result<(String, Vec<Value>)> {
    let nodes = match dev.companion.tree().await {
        Ok(t) => t.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default(),
        Err(_) => uiautomator_nodes(m, dev).await?,
    };
    let nodes: Vec<Value> = nodes
        .into_iter()
        .filter(|n| all || n["click"].as_bool().unwrap_or(false) || n["edit"].as_bool().unwrap_or(false) || n["scroll"].as_bool().unwrap_or(false))
        .collect();
    let (fg, screen) = dev.foreground.read().clone();
    let mut s = format!("App: {} · Screen: {}\n", fg.unwrap_or("?".into()), screen.unwrap_or("?".into()));
    for (i, n) in nodes.iter().enumerate() {
        let (cx, cy) = center(n);
        let cls = n["cls"].as_str().unwrap_or("View").rsplit('.').next().unwrap_or("View");
        let mut flags = vec![];
        for (k, f) in [("click", "clickable"), ("edit", "editable"), ("focused", "focused"), ("password", "password"), ("scroll", "scrollable")] {
            if n[k].as_bool().unwrap_or(false) {
                flags.push(f);
            }
        }
        if n["enabled"].as_bool() == Some(false) {
            flags.push("disabled");
        }
        let label = n["text"].as_str().filter(|t| !t.is_empty()).map(|t| format!(" \"{}\"", truncate(t, 60))).unwrap_or_default();
        let desc = n["desc"].as_str().filter(|t| !t.is_empty()).map(|t| format!(" desc=\"{}\"", truncate(t, 40))).unwrap_or_default();
        let id = n["id"].as_str().filter(|t| !t.is_empty()).map(|t| format!(" id={t}")).unwrap_or_default();
        s += &format!("[{i}] {cls}{label}{desc}{id} at ({cx},{cy}){}\n", if flags.is_empty() { String::new() } else { format!(" {}", flags.join(" ")) });
    }
    Ok((s, nodes))
}

async fn uiautomator_nodes(m: &Arc<Manager>, dev: &Arc<Device>) -> Result<Vec<Value>> {
    let xml = m.adb.shell_t(&dev.serial, "uiautomator dump /sdcard/phoneloop-ui.xml >/dev/null 2>&1; cat /sdcard/phoneloop-ui.xml", 20).await?;
    let start = xml.find("<?xml").or_else(|| xml.find("<hierarchy")).ok_or_else(|| anyhow!("could not read the screen"))?;
    let doc = roxmltree::Document::parse(&xml[start..])?;
    let mut out = vec![];
    for n in doc.descendants().filter(|n| n.has_tag_name("node")) {
        let g = |k: &str| n.attribute(k).unwrap_or("");
        let text = g("text");
        let desc = g("content-desc");
        let id = g("resource-id").rsplit('/').next().unwrap_or("").to_string();
        let click = g("clickable") == "true";
        let edit = g("class").contains("EditText");
        let scroll = g("scrollable") == "true";
        if text.is_empty() && desc.is_empty() && id.is_empty() && !click && !edit && !scroll {
            continue;
        }
        let b: Vec<i64> = g("bounds").replace("][", ",").trim_matches(|c| c == '[' || c == ']').split(',').filter_map(|v| v.parse().ok()).collect();
        if b.len() != 4 {
            continue;
        }
        out.push(json!({
            "cls": g("class"), "text": text, "desc": desc, "id": id, "bounds": b,
            "click": click, "edit": edit, "focused": g("focused") == "true", "password": g("password") == "true",
            "scroll": scroll, "enabled": g("enabled") != "false",
        }));
    }
    Ok(out)
}

fn center(n: &Value) -> (u32, u32) {
    let b: Vec<i64> = n["bounds"].as_array().map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
    if b.len() == 4 {
        (((b[0] + b[2]) / 2).max(0) as u32, ((b[1] + b[3]) / 2).max(0) as u32)
    } else {
        (0, 0)
    }
}

fn node_label(n: &Value) -> String {
    n["text"].as_str().filter(|t| !t.is_empty()).map(|t| format!("\"{}\"", truncate(t, 40)))
        .or_else(|| n["desc"].as_str().filter(|t| !t.is_empty()).map(|t| format!("\"{}\"", truncate(t, 40))))
        .or_else(|| n["id"].as_str().filter(|t| !t.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "element".into())
}

fn matches_text(n: &Value, want: &str) -> bool {
    let w = want.to_lowercase();
    ["text", "desc"].iter().any(|k| n[*k].as_str().map(|t| t.to_lowercase().contains(&w)).unwrap_or(false))
}

/// Finds an element by text (exact first, then contained) or id; for fields also by hint/id.
async fn find_node(m: &Arc<Manager>, dev: &Arc<Device>, text: Option<&str>, id: Option<&str>, editable: bool, wait_s: f64) -> Result<Value> {
    let deadline = std::time::Instant::now() + Duration::from_secs_f64(wait_s.clamp(0.0, 30.0));
    loop {
        let (_, nodes) = read_screen(m, dev, true).await?;
        let mut cand: Vec<&Value> = nodes.iter().filter(|n| !editable || n["edit"].as_bool().unwrap_or(false)).collect();
        // A title and a button often share a label ("Sign in"): try what can be tapped first.
        cand.sort_by_key(|n| !(n["click"].as_bool().unwrap_or(false) || n["edit"].as_bool().unwrap_or(false)));
        let exact = |n: &&Value, t: &str| n["text"].as_str().map(|x| x.eq_ignore_ascii_case(t)).unwrap_or(false) || n["desc"].as_str().map(|x| x.eq_ignore_ascii_case(t)).unwrap_or(false);
        let pick = id.and_then(|i| cand.iter().find(|n| n["id"].as_str() == Some(i)).copied())
            .or_else(|| text.and_then(|t| cand.iter().find(|n| exact(n, t)).copied()))
            .or_else(|| text.and_then(|t| cand.iter().find(|n| matches_text(n, t)).copied()));
        if let Some(n) = pick {
            return Ok(n.clone());
        }
        if std::time::Instant::now() >= deadline {
            let what = text.or(id).unwrap_or("?");
            bail!("No {}\"{what}\" on screen. Use read_screen to see what is there.", if editable { "field " } else { "" });
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

async fn apk_package(_m: &Arc<Manager>, _dev: &Arc<Device>, apk: &std::path::Path) -> Option<String> {
    let apk = apk.to_path_buf();
    tokio::task::spawn_blocking(move || crate::apk::package_name(&apk).ok()).await.ok().flatten()
}

async fn launch(m: &Arc<Manager>, dev: &Arc<Device>, pkg: &str, restart: bool, clear: bool) -> Result<()> {
    if clear {
        m.adb.shell(&dev.serial, &format!("pm clear {pkg}")).await?;
    } else if restart {
        m.adb.shell(&dev.serial, &format!("am force-stop {pkg}")).await?;
    }
    // `monkey` silently does nothing on some Android 14+ images, so start the launcher activity by name.
    let comp = m.adb.shell(&dev.serial, &format!("cmd package resolve-activity --brief -c android.intent.category.LAUNCHER {pkg}")).await.unwrap_or_default();
    let comp = comp.lines().map(str::trim).filter(|l| l.contains('/')).last().map(str::to_string);
    match comp {
        Some(c) => {
            let out = m.adb.shell(&dev.serial, &format!("am start -n {c}")).await?;
            if out.contains("Error") {
                bail!("could not start {pkg}: {}", out.trim());
            }
        }
        None => {
            let out = m.adb.shell(&dev.serial, &format!("monkey -p {pkg} -c android.intent.category.LAUNCHER 1")).await?;
            if out.contains("No activities found") || out.contains("not found") {
                bail!("{pkg} is not installed or has no launcher screen");
            }
        }
    }
    dev.push(Source::Ai, "launch", format!("AI {} {pkg}", if clear { "cleared and launched" } else if restart { "restarted" } else { "launched" }), json!({"pkg": pkg}), None);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    Ok(())
}

async fn replay_bug(m: &Arc<Manager>, serial: Option<&str>, a: &Value) -> Result<Vec<Value>> {
    let dev = m.device(serial)?;
    let id = match a.get("id").and_then(Value::as_str) {
        Some(i) => i.to_string(),
        None => m.bugs.latest().ok_or_else(|| anyhow!("No bugs saved yet."))?.id,
    };
    let detail = m.bugs.detail(&id)?;
    let app = detail["meta"]["app"].as_str().map(str::to_string);
    // Only steps inside the app: a tap on its launcher icon is replaced by the restart below.
    let in_app = |e: &Value| match (e["data"]["pkg"].as_str(), app.as_deref()) {
        (Some(p), Some(a)) => p == a,
        _ => true,
    };
    let steps: Vec<Value> = detail["timeline"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| matches!(e["kind"].as_str(), Some("tap" | "long_press" | "text" | "paste")) && e["source"].as_str() != Some("log") && in_app(e))
        .collect();
    // Typing that was logged in pieces ("S", then "SAVE10") is one step: the last value wins.
    let same_field = |a: &Value, b: &Value| {
        let (a, b) = (&a["data"], &b["data"]);
        match (a["id"].as_str(), b["id"].as_str()) {
            (Some(x), Some(y)) => x == y,
            _ => a["field"] == b["field"],
        }
    };
    let steps: Vec<Value> = steps
        .iter()
        .enumerate()
        .filter(|(i, e)| {
            let next = steps.get(i + 1);
            !(e["kind"] == "text" && next.is_some_and(|n| n["kind"] == "text" && same_field(e, n)))
        })
        .map(|(_, e)| e.clone())
        .collect();
    if steps.is_empty() {
        bail!("This bug has no taps or typed text to replay.");
    }
    let inputs = a.get("inputs").cloned().unwrap_or(json!({}));
    let mut report = vec![format!("Replaying {} steps of \"{}\"", steps.len(), detail["meta"]["summary"]["title"].as_str().unwrap_or(&id))];
    let started = now_ms();
    if a.get("restart_app").and_then(Value::as_bool).unwrap_or(true) {
        if let Some(p) = &app {
            launch(m, &dev, p, true, false).await?;
            report.push(format!("Restarted {p}"));
        }
    }
    for (i, e) in steps.iter().enumerate() {
        let data = &e["data"];
        let kind = e["kind"].as_str().unwrap_or("");
        let r: Result<String> = async {
            match kind {
                "tap" | "long_press" => {
                    let t = data["text"].as_str().filter(|s| !s.is_empty());
                    let idv = data["id"].as_str().filter(|s| !s.is_empty());
                    let node = find_node(m, &dev, t, idv, false, 6.0).await?;
                    let (x, y) = center(&node);
                    tap_point(m, &dev, x, y, kind == "long_press").await?;
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    Ok(format!("tapped {}", node_label(&node)))
                }
                _ => {
                    let field = data["field"].as_str().unwrap_or("");
                    let idv = data["id"].as_str().filter(|s| !s.is_empty());
                    let password = data["password"].as_bool().unwrap_or(false);
                    let value = if password {
                        inputs.get(field).and_then(Value::as_str).map(str::to_string).ok_or_else(|| anyhow!("skipped: {field} was a password; pass inputs {{\"{field}\": \"…\"}}"))?
                    } else {
                        data["value"].as_str().unwrap_or("").to_string()
                    };
                    // A screen that is still sliding in can drop the text: check it landed, and try once more.
                    for attempt in 0..2 {
                        let node = match find_node(m, &dev, Some(field), idv.or(Some(field)), true, if attempt == 0 { 6.0 } else { 2.0 }).await {
                            Ok(n) => n,
                            Err(e) if attempt == 0 => return Err(e),
                            Err(_) => break,
                        };
                        let (x, y) = center(&node);
                        tap_point(m, &dev, x, y, false).await?;
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        key(m, &dev, 29, 4096).await?;
                        key(m, &dev, 67, 0).await?;
                        dev.input(ControlEvent::Text(value.clone()), Source::Ai).await?;
                        tokio::time::sleep(Duration::from_millis(900)).await;
                        if password || value.is_empty() {
                            break;
                        }
                        let landed = find_node(m, &dev, Some(&value), idv, true, 0.0).await.is_ok_and(|n| n["text"].as_str() == Some(value.as_str()));
                        if landed {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(700)).await;
                    }
                    Ok(format!("typed into {field}"))
                }
            }
        }
        .await;
        match r {
            Ok(s) => report.push(format!("{}. ✓ {s}", i + 1)),
            Err(err) => report.push(format!("{}. ✗ {} — {err}", i + 1, e["text"].as_str().unwrap_or(kind))),
        }
        if dev.timeline.lock().since(started).iter().any(|e| e.source == Source::Crash) {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let crashes: Vec<String> = dev.timeline.lock().since(started).into_iter().filter(|e| e.source == Source::Crash).map(|e| e.text).collect();
    report.push(String::new());
    if crashes.is_empty() {
        report.push("Result: no crash during the replay.".into());
    } else {
        report.push(format!("Result: CRASHED AGAIN — {}", crashes.join("; ")));
    }
    let mut out = vec![text(report.join("\n"))];
    if let Ok(png) = m.adb.screencap_png(&dev.serial).await {
        out.push(text("Screen after the replay:"));
        out.push(image_png(&downscale_png(&png, 800)?));
    }
    Ok(out)
}
