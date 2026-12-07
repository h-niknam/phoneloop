//! Bug bundles: the last minute of video + every action, log and crash in that minute, in one folder
//! that people and AI can read.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use parking_lot::RwLock;
use serde_json::{json, Value};

use crate::device::Device;
use crate::model::{BugSummary, Event, Source};
use crate::util::{bugs_dir, now_ms, safe_name, stamp, truncate};

pub struct BugStore {
    list: RwLock<Vec<BugSummary>>,
}

impl BugStore {
    pub fn load() -> Self {
        let mut list = Vec::new();
        if let Ok(rd) = std::fs::read_dir(bugs_dir()) {
            for e in rd.flatten() {
                if let Ok(txt) = std::fs::read_to_string(e.path().join("bug.json")) {
                    if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                        if let Ok(b) = serde_json::from_value::<BugSummary>(v["summary"].clone()) {
                            list.push(b);
                        }
                    }
                }
            }
        }
        list.sort_by_key(|b| -b.created);
        Self { list: RwLock::new(list) }
    }

    pub fn list(&self) -> Vec<BugSummary> {
        self.list.read().clone()
    }

    pub fn get(&self, id: &str) -> Option<BugSummary> {
        self.list.read().iter().find(|b| b.id == id).cloned()
    }

    pub fn latest(&self) -> Option<BugSummary> {
        self.list.read().first().cloned()
    }

    pub fn dir(&self, id: &str) -> PathBuf {
        bugs_dir().join(id)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let dir = self.dir(id);
        if dir.exists() {
            trash::delete(&dir).or_else(|_| std::fs::remove_dir_all(&dir).map_err(|e| anyhow!(e)))?;
        }
        self.list.write().retain(|b| b.id != id);
        Ok(())
    }

    /// Saves the last `secs` seconds as a bug bundle.
    pub async fn capture(&self, dev: &Arc<Device>, secs: u32, auto: bool) -> Result<BugSummary> {
        let name = dev.view().name;
        let id = format!("{} {}", stamp(), safe_name(&name));
        let dir = bugs_dir().join(&id);
        std::fs::create_dir_all(dir.join("frames"))?;

        let mut clip = None;
        if let Some(s) = dev.stream() {
            match s.save_last(secs, &dir.join("replay.mp4")).await {
                Ok(c) => clip = Some(c),
                Err(e) => eprintln!("save_last failed: {e:#}"),
            }
        }
        let end = clip.as_ref().map(|c| c.end_host_ms).unwrap_or_else(now_ms);
        let start = clip.as_ref().map(|c| c.start_host_ms).unwrap_or(end - secs as i64 * 1000);
        let events: Vec<Event> = dev.timeline.lock().range(start - 300, end + 300);

        // Logs in the window (phone clock → host clock).
        let crash = events.iter().rev().find(|e| e.source == Source::Crash).cloned();
        let screen = dev.foreground.read().1.clone();
        let pkg = crash
            .as_ref()
            .and_then(|c| c.data.get("pkg").and_then(Value::as_str).map(str::to_string))
            .or_else(|| dev.foreground.read().0.clone());

        // The bug's app only: the log also holds whatever else was on screen in that minute.
        let offset = dev.clock_offset.load(Ordering::Relaxed);
        let logs: Vec<String> = {
            let owners = dev.pid_pkg.lock();
            dev.logs
                .lock()
                .iter()
                .filter(|l| l.t + offset >= start - 2000 && l.t + offset <= end + 1000)
                .filter(|l| match (&pkg, owners.get(&l.pid)) {
                    (Some(want), Some(owner)) => want == owner,
                    _ => true,
                })
                .map(|l| l.format(offset))
                .collect()
        };
        let title = match &crash {
            Some(c) => c.text.clone(),
            None => format!("Bug on {}", screen.clone().unwrap_or_else(|| name.clone())),
        };
        let app_version = match &pkg {
            Some(p) => dev
                .adb
                .shell(&dev.serial, &format!("dumpsys package {p} 2>/dev/null | grep -m1 versionName"))
                .await
                .ok()
                .and_then(|o| o.lines().next().and_then(|l| l.trim().strip_prefix("versionName=")).map(str::to_string)),
            None => None,
        };

        // Frames for people and AI: every 2 s and at every action.
        let mut frames_json = Vec::new();
        if let Some(c) = &clip {
            let dur = (c.end_host_ms - c.start_host_ms).max(0) as u64;
            let mut times: Vec<u64> = (0..dur).step_by(2000).collect();
            for e in &events {
                let rel = (e.t - c.start_host_ms).max(0) as u64;
                match e.kind.as_str() {
                    "tap" | "long_press" | "screen" => times.push((rel + 400).min(dur.saturating_sub(50))),
                    "text" | "paste" => times.push(rel.min(dur.saturating_sub(50))),
                    "crash" | "anr" => times.push((rel + 1200).min(dur.saturating_sub(50))),
                    _ => {}
                }
            }
            times.push(dur.saturating_sub(100));
            times.sort_unstable();
            times.dedup_by(|a, b| a.abs_diff(*b) < 600);
            times.truncate(45);
            let mp4 = dir.join("replay.mp4");
            let t2 = times.clone();
            let imgs = tokio::task::spawn_blocking(move || phoneloop_stream::extract_frames(&mp4, &t2, 540)).await?;
            match imgs {
                Ok(imgs) => {
                    for (t, img) in times.iter().zip(imgs.iter()) {
                        let file = format!("frames/{:06}.jpg", t);
                        if save_jpeg(img, &dir.join(&file)).is_ok() {
                            frames_json.push(json!({"t_ms": t, "file": file}));
                        }
                    }
                }
                Err(e) => eprintln!("extract_frames failed: {e:#}"),
            }
        }

        let info = dev.view();
        let timeline: Vec<Value> = events
            .iter()
            .map(|e| json!({"t_ms": e.t - start, "time": e.t, "source": e.source, "kind": e.kind, "text": e.text, "level": e.level, "data": e.data}))
            .collect();
        let device = json!({
            "name": info.name, "serial": info.serial, "android": info.android, "transport": info.transport,
            "battery": info.battery, "app": pkg, "app_version": app_version, "screen": screen, "toggles": info.toggles,
        });
        let summary = BugSummary { id: id.clone(), title: title.clone(), device: name.clone(), created: now_ms(), dir: dir.to_string_lossy().into(), crash: crash.is_some(), auto };

        std::fs::write(dir.join("timeline.json"), serde_json::to_string_pretty(&timeline)?)?;
        std::fs::write(dir.join("frames.json"), serde_json::to_string_pretty(&frames_json)?)?;
        std::fs::write(dir.join("device.json"), serde_json::to_string_pretty(&device)?)?;
        std::fs::write(dir.join("logs.txt"), logs.join("\n"))?;
        let md = summary_md(&summary, &device, &events, start, clip.is_some(), &logs, crash.as_ref());
        std::fs::write(dir.join("summary.md"), md)?;
        let meta = json!({
            "summary": summary,
            "clip": clip.as_ref().map(|c| json!({"start": c.start_host_ms, "end": c.end_host_ms, "width": c.width, "height": c.height})),
            "start": start, "end": end, "app": pkg,
        });
        std::fs::write(dir.join("bug.json"), serde_json::to_string_pretty(&meta)?)?;

        self.list.write().insert(0, summary.clone());
        Ok(summary)
    }

    /// Everything the bug viewer needs.
    pub fn detail(&self, id: &str) -> Result<Value> {
        let dir = self.dir(id);
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).with_context(|| format!("missing {f}"));
        let meta: Value = serde_json::from_str(&read("bug.json")?)?;
        let timeline: Value = serde_json::from_str(&read("timeline.json")?)?;
        let frames: Value = read("frames.json").ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!([]));
        let device: Value = read("device.json").ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}));
        let logs = read("logs.txt").unwrap_or_default();
        Ok(json!({
            "id": id, "meta": meta, "timeline": timeline, "frames": frames, "device": device,
            "logs": logs.lines().rev().take(400).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n"),
            "video": dir.join("replay.mp4").exists(),
            "dir": dir.to_string_lossy(),
        }))
    }

    pub fn summary_text(&self, id: &str) -> Result<String> {
        Ok(std::fs::read_to_string(self.dir(id).join("summary.md"))?)
    }

    /// Up to `max` frames spread over the clip, preferring frames at actions and the last one.
    /// Key frames for an AI: the moment of the crash (or the end), then the frames right after the
    /// latest actions, then evenly over the part of the minute where things happened.
    pub fn pick_frames(&self, id: &str, max: usize) -> Vec<(u64, PathBuf)> {
        let dir = self.dir(id);
        let frames: Vec<Value> = std::fs::read_to_string(dir.join("frames.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let all: Vec<(u64, PathBuf)> = frames
            .iter()
            .filter_map(|f| Some((f["t_ms"].as_u64()?, dir.join(f["file"].as_str()?))))
            .collect();
        if max == 0 {
            return vec![];
        }
        if all.len() <= max {
            return all;
        }
        let events: Vec<Value> = std::fs::read_to_string(dir.join("timeline.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let acts: Vec<(u64, &str)> = events
            .iter()
            .filter_map(|e| Some((e["t_ms"].as_i64()?.max(0) as u64, e["kind"].as_str()?)))
            .filter(|(_, k)| matches!(*k, "tap" | "long_press" | "text" | "paste" | "screen" | "crash" | "anr" | "key"))
            .collect();
        let end = all.last().map(|f| f.0).unwrap_or(0);
        let mut anchors: Vec<u64> = vec![];
        let crash_t = acts.iter().rev().find(|(_, k)| matches!(*k, "crash" | "anr")).map(|(t, _)| *t);
        match crash_t {
            // The crash, then what led to it (newest first). What happened after it matters less.
            Some(c) => {
                anchors.push(c + 300);
                anchors.extend(acts.iter().rev().filter(|(t, k)| *t < c && *k != "screen").map(|(t, _)| *t + 800));
            }
            None => {
                anchors.push(end);
                anchors.extend(acts.iter().rev().filter(|(_, k)| *k != "screen").map(|(t, _)| *t + 800));
            }
        }
        let first = acts.first().map(|a| a.0).unwrap_or(0);
        let n = max as u64;
        anchors.extend((0..n).map(|i| first + (end.saturating_sub(first)) * i / n.max(1)));
        let mut chosen: Vec<usize> = vec![];
        for a in anchors {
            if chosen.len() >= max {
                break;
            }
            // The first frame at or after the anchor (what the screen showed then), else the last one.
            let i = all.iter().position(|f| f.0 >= a).unwrap_or(all.len() - 1);
            if !chosen.iter().any(|&c| (all[c].0 as i64 - all[i].0 as i64).abs() < 700) {
                chosen.push(i);
            }
        }
        chosen.sort_unstable();
        chosen.into_iter().map(|i| all[i].clone()).collect()
    }
}

fn save_jpeg(img: &image::RgbImage, path: &Path) -> Result<()> {
    let f = std::fs::File::create(path)?;
    let mut w = std::io::BufWriter::new(f);
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, 78);
    img.write_with_encoder(enc)?;
    Ok(())
}

fn mmss(ms: i64) -> String {
    let s = (ms.max(0) / 1000) as i64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn summary_md(b: &BugSummary, device: &Value, events: &[Event], start: i64, has_video: bool, logs: &[String], crash: Option<&Event>) -> String {
    let when = chrono::DateTime::from_timestamp_millis(b.created).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
    let mut s = format!("# {}\n\n", b.title);
    s += &format!(
        "- Phone: {} · Android {} · {}\n- App: {} {}\n- Saved: {} ({})\n- Files: {}timeline.json, logs.txt, frames/ (key frames, file name = ms into the replay)\n\n",
        device["name"].as_str().unwrap_or("?"),
        device["android"].as_str().unwrap_or("?"),
        device["transport"].as_str().unwrap_or("?"),
        device["app"].as_str().unwrap_or("unknown app"),
        device["app_version"].as_str().unwrap_or(""),
        when,
        if b.auto { "saved automatically after a crash" } else { "saved by hand" },
        if has_video { "replay.mp4 (last minute of the screen), " } else { "" },
    );
    s += "## Steps (time into the replay)\n\n";
    let mut n = 0;
    for e in events.iter().filter(|e| matches!(e.source, Source::Phone | Source::Computer | Source::Ai | Source::Crash | Source::Net) || e.kind == "toggle") {
        n += 1;
        let who = match e.source {
            Source::Computer => " (from the computer)",
            Source::Ai => " (by AI)",
            _ => "",
        };
        s += &format!("{n}. {} {}{}\n", mmss(e.t - start), e.text, who);
    }
    if n == 0 {
        s += "No actions recorded in this minute.\n";
    }
    if let Some(c) = crash {
        s += &format!("\n## Crash\n\n{}\n\n```\n{}\n```\n", c.text, c.data.get("stack").and_then(Value::as_str).or(c.data.get("detail").and_then(Value::as_str)).unwrap_or(""));
    }
    let calls: Vec<&Event> = events.iter().filter(|e| e.source == Source::Net).collect();
    if !calls.is_empty() {
        s += "\n## Network calls (from the app's HTTP log)\n\n";
        for e in calls.iter().rev().take(40).rev() {
            let url = e.data.get("url").and_then(Value::as_str).unwrap_or("");
            let mark = if e.data.get("ok").and_then(Value::as_bool).unwrap_or(false) { "" } else { " ← failed" };
            s += &format!("- {} {} {}{}\n", mmss(e.t - start), e.text, url, mark);
        }
    }
    let errors: Vec<&Event> = events.iter().filter(|e| e.source == Source::Log).collect();
    if !errors.is_empty() {
        s += "\n## Errors in the app log\n\n";
        for e in errors.iter().rev().take(20).rev() {
            s += &format!("- {} {}\n", mmss(e.t - start), truncate(&e.text, 200));
        }
    }
    if !logs.is_empty() {
        s += &format!("\n## Last app log lines ({} in logs.txt)\n\n```\n", logs.len());
        // "12:00:01.234 4321 I Tag: message": skip the UI framework's chatter (logs.txt keeps it).
        let tag = |l: &str| l.split_whitespace().nth(3).map(|t| t.split(':').next().unwrap_or(t).to_string()).unwrap_or_default();
        let useful: Vec<&String> = logs.iter().filter(|l| !crate::device::is_framework_noise(&tag(l))).collect();
        for l in useful.iter().rev().take(30).rev() {
            s += &format!("{}\n", truncate(l, 240));
        }
        s += "```\n";
    }
    s
}
