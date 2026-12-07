//! Per-phone action log: everything from the computer, the phone, the AI, logs and crashes on one
//! time axis (host wall clock).

use std::collections::VecDeque;

use serde_json::Value;

use crate::model::{Event, Source};
use crate::util::now_ms;

const KEEP_MS: i64 = 20 * 60 * 1000;
const KEEP_MAX: usize = 6000;

/// Input we just sent to the phone ourselves (from the mirror or an AI tool). The phone reports the
/// same action a moment later through the companion; we use this to label it "from the computer".
#[derive(Clone, Debug)]
pub struct PendingInput {
    pub source: Source,
    pub kind: PendingKind,
    pub until: i64,
}

#[derive(Clone, Debug)]
pub enum PendingKind {
    Tap,
    Type,
    Paste(String),
}

#[derive(Default)]
pub struct Timeline {
    events: VecDeque<Event>,
    next_id: u64,
    pub pending: Vec<PendingInput>,
    last_scroll: Option<(i64, u64)>,
    /// The latest typing step: (time, event id, field).
    last_text: Option<(i64, u64, String)>,
}

impl Timeline {
    pub fn push(&mut self, source: Source, kind: &str, text: String, data: Value, level: Option<&str>) -> Event {
        self.push_at(now_ms(), source, kind, text, data, level)
    }

    pub fn push_at(&mut self, t: i64, source: Source, kind: &str, text: String, data: Value, level: Option<&str>) -> Event {
        self.next_id += 1;
        let ev = Event { id: self.next_id, t, source, kind: kind.to_string(), text, data, level: level.map(str::to_string) };
        // Keep the deque ordered by time even if a phone event arrives slightly late.
        let pos = self.events.iter().rposition(|e| e.t <= t).map(|p| p + 1).unwrap_or(0);
        self.events.insert(pos, ev.clone());
        let cutoff = now_ms() - KEEP_MS;
        while self.events.len() > KEEP_MAX || self.events.front().map(|e| e.t < cutoff).unwrap_or(false) {
            self.events.pop_front();
        }
        ev
    }

    /// Collapses a burst of scroll events into one line. Returns true when the event was merged.
    pub fn merge_scroll(&mut self, t: i64) -> bool {
        if let Some((last_t, id)) = self.last_scroll {
            if t - last_t < 1500 {
                if let Some(e) = self.events.iter_mut().rev().find(|e| e.id == id) {
                    e.t = e.t.min(t);
                }
                self.last_scroll = Some((t, id));
                return true;
            }
        }
        false
    }

    pub fn note_scroll(&mut self, t: i64, id: u64) {
        self.last_scroll = Some((t, id));
    }

    pub fn expect(&mut self, source: Source, kind: PendingKind, window_ms: i64) {
        let until = now_ms() + window_ms;
        self.pending.retain(|p| p.until > now_ms());
        // A new paste replaces typing that was pending, and the other way round.
        self.pending.retain(|p| !matches!((&p.kind, &kind), (PendingKind::Type, PendingKind::Paste(_)) | (PendingKind::Paste(_), PendingKind::Type)));
        if let Some(p) = self.pending.iter_mut().find(|p| std::mem::discriminant(&p.kind) == std::mem::discriminant(&kind)) {
            p.until = until;
            p.source = source;
            p.kind = kind;
        } else {
            self.pending.push(PendingInput { source, kind, until });
        }
    }

    /// Who caused a phone-reported tap (`want_tap`) or text change. A tap or paste is one report;
    /// typing can come in as several ("S", then "SAVE10"), so it stays claimed until its window ends.
    pub fn take_attribution(&mut self, t: i64, want_tap: bool) -> Option<PendingInput> {
        self.pending.retain(|p| p.until + 1500 > t);
        let idx = self.pending.iter().position(|p| match p.kind {
            PendingKind::Tap => want_tap,
            PendingKind::Type | PendingKind::Paste(_) => !want_tap,
        })?;
        if matches!(self.pending[idx].kind, PendingKind::Type) {
            return Some(self.pending[idx].clone());
        }
        Some(self.pending.remove(idx))
    }

    /// Folds a text change into the previous typing step when it is the same field, by the same
    /// hand, moments later, with no other action in between. Returns the updated step.
    pub fn merge_text(&mut self, t: i64, field: &str, source: Source, text: &str, data: &Value) -> Option<Event> {
        let (last_t, id, last_field) = self.last_text.clone()?;
        if last_field != field || t - last_t > 4000 {
            return None;
        }
        let pos = self.events.iter().rposition(|e| e.id == id)?;
        let acted_since = self.events.iter().skip(pos + 1).any(|e| matches!(e.kind.as_str(), "tap" | "long_press" | "text" | "paste" | "screen" | "key"));
        let e = &mut self.events[pos];
        if acted_since || e.source != source || e.kind != "text" {
            return None;
        }
        e.text = text.to_string();
        e.data = data.clone();
        self.last_text = Some((t, id, field.to_string()));
        Some(e.clone())
    }

    pub fn note_text(&mut self, t: i64, id: u64, field: &str) {
        self.last_text = Some((t, id, field.to_string()));
    }

    pub fn since(&self, t: i64) -> Vec<Event> {
        self.events.iter().filter(|e| e.t >= t).cloned().collect()
    }

    pub fn range(&self, a: i64, b: i64) -> Vec<Event> {
        self.events.iter().filter(|e| e.t >= a && e.t <= b).cloned().collect()
    }

    pub fn last(&self, n: usize) -> Vec<Event> {
        let len = self.events.len();
        self.events.iter().skip(len.saturating_sub(n)).cloned().collect()
    }
}

/// A readable screen name: "Home screen" for launchers, no "1 of 1" pager suffix, and
/// "CheckoutActivity" → "Checkout".
pub fn friendly_screen(pkg: &str, name: &str) -> String {
    if pkg.contains("launcher") || name.starts_with("Home screen") {
        return "Home screen".into();
    }
    let mut n = name.trim().to_string();
    // "… 2 of 5"
    let parts: Vec<&str> = n.rsplitn(4, ' ').collect();
    if parts.len() == 4 && parts[1] == "of" && parts[0].parse::<u32>().is_ok() && parts[2].parse::<u32>().is_ok() {
        n = parts[3].to_string();
    }
    if !n.contains(' ') {
        for suffix in ["Activity", "Fragment"] {
            if n.len() > suffix.len() && n.ends_with(suffix) {
                n.truncate(n.len() - suffix.len());
            }
        }
        // CamelCase → "Camel Case"
        let mut out = String::new();
        for (i, c) in n.chars().enumerate() {
            if i > 0 && c.is_uppercase() && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push(c);
        }
        n = out;
    }
    n
}

/// Turns a companion event (PROTOCOL.md) into a timeline line. Returns (kind, text, data) or None to skip.
pub fn describe_phone(v: &Value, attributed: Option<&PendingInput>) -> Option<(Source, String, String)> {
    let ty = v.get("type")?.as_str()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty());
    let label = || {
        s("text").map(|t| format!("\"{}\"", crate::util::truncate(t, 40)))
            .or_else(|| s("id").map(str::to_string))
            .or_else(|| s("cls").map(str::to_string))
            .unwrap_or_else(|| "the screen".into())
    };
    let who = attributed.map(|p| p.source).unwrap_or(Source::Phone);
    match ty {
        "screen" => {
            let name = s("title").filter(|t| t.len() < 60).or(s("screen")).unwrap_or("a screen");
            Some((Source::Phone, "screen".into(), format!("Opened {}", friendly_screen(s("pkg").unwrap_or(""), name))))
        }
        "tap" => {
            let verb = match who {
                Source::Computer => "Clicked",
                Source::Ai => "AI tapped",
                _ => "Tapped",
            };
            Some((who, "tap".into(), format!("{verb} {}", label())))
        }
        "long_press" => Some((who, "long_press".into(), format!("Long-pressed {}", label()))),
        "text" => {
            let field = s("field").unwrap_or("a field");
            let value = s("value").unwrap_or("");
            let password = v.get("password").and_then(Value::as_bool).unwrap_or(false);
            if let Some(PendingInput { kind: PendingKind::Paste(txt), source, .. }) = attributed {
                let shown = if password { "a password".to_string() } else { format!("\"{}\"", crate::util::truncate(txt, 40)) };
                return Some((*source, "paste".into(), format!("Pasted {shown} into {field}")));
            }
            let prefix = match who {
                Source::Computer => "Typed (keyboard)",
                Source::Ai => "AI typed",
                _ => "Typed",
            };
            if password {
                Some((who, "text".into(), format!("{prefix} a password into {field}")))
            } else if value.is_empty() {
                Some((who, "text".into(), format!("Cleared {field}")))
            } else {
                Some((who, "text".into(), format!("{prefix} into {field}: \"{}\"", crate::util::truncate(value, 40))))
            }
        }
        "scroll" => {
            let dir = s("dir").unwrap_or("");
            Some((Source::Phone, "scroll".into(), format!("Scrolled {dir}").trim().to_string()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn typing_reported_twice_is_one_ai_step() {
        let mut tl = Timeline::default();
        tl.expect(Source::Ai, PendingKind::Type, 2500);
        let t = now_ms();
        // The phone reports "S", then "SAVE10": both are the AI's, and they become one step.
        let a = tl.take_attribution(t, false).expect("first");
        assert_eq!(a.source, Source::Ai);
        let first = tl.push_at(t, Source::Ai, "text", "AI typed into Promo code: \"S\"".into(), json!({"field": "Promo code"}), None);
        tl.note_text(t, first.id, "Promo code");
        let b = tl.take_attribution(t + 300, false).expect("second");
        assert_eq!(b.source, Source::Ai);
        let merged = tl.merge_text(t + 300, "Promo code", Source::Ai, "AI typed into Promo code: \"SAVE10\"", &json!({"field": "Promo code"})).expect("merged");
        assert_eq!(merged.id, first.id);
        assert_eq!(tl.last(10).len(), 1);
        assert!(tl.last(1)[0].text.contains("SAVE10"));
        // A tap in between starts a new step.
        tl.push_at(t + 500, Source::Ai, "tap", "AI tapped \"Apply\"".into(), json!({}), None);
        assert!(tl.merge_text(t + 600, "Promo code", Source::Ai, "x", &json!({})).is_none());
        // Taps are still claimed once.
        tl.expect(Source::Ai, PendingKind::Tap, 1200);
        assert!(tl.take_attribution(t, true).is_some());
        assert!(tl.take_attribution(t, true).is_none());
    }

    #[test]
    fn friendly_screen_names() {
        assert_eq!(friendly_screen("com.google.android.apps.nexuslauncher", "NexusLauncherActivity"), "Home screen");
        assert_eq!(friendly_screen("dev.x", "CheckoutActivity"), "Checkout");
        assert_eq!(friendly_screen("dev.x", "Network & internet"), "Network & internet");
        assert_eq!(friendly_screen("dev.x", "Photos 2 of 5"), "Photos");
        assert_eq!(friendly_screen("dev.x", "OrderDetailsFragment"), "Order Details");
    }

    #[test]
    fn describes_taps_and_text() {
        let tap = json!({"type":"tap","text":"Sign in","id":"sign_in"});
        assert_eq!(describe_phone(&tap, None).unwrap().2, "Tapped \"Sign in\"");
        let pw = json!({"type":"text","field":"Password","value":"••••","password":true});
        assert_eq!(describe_phone(&pw, None).unwrap().2, "Typed a password into Password");
        let paste = PendingInput { source: Source::Computer, kind: PendingKind::Paste("test@example.com".into()), until: 0 };
        let email = json!({"type":"text","field":"Email","value":"test@example.com","password":false});
        let d = describe_phone(&email, Some(&paste)).unwrap();
        assert_eq!(d.0, Source::Computer);
        assert_eq!(d.2, "Pasted \"test@example.com\" into Email");
    }

    #[test]
    fn keeps_order_and_attribution() {
        let mut tl = Timeline::default();
        let base = now_ms();
        tl.push_at(base + 2000, Source::Phone, "tap", "b".into(), Value::Null, None);
        tl.push_at(base + 1000, Source::Phone, "tap", "a".into(), Value::Null, None);
        let all = tl.range(0, i64::MAX);
        assert_eq!(all[0].text, "a");
        tl.expect(Source::Computer, PendingKind::Tap, 800);
        assert!(tl.take_attribution(now_ms(), false).is_none());
        assert!(tl.take_attribution(now_ms(), true).is_some());
        assert!(tl.take_attribution(now_ms(), true).is_none());
    }
}
