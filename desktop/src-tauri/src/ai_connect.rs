//! "Connect AI": adds PhoneLoop's MCP server to Claude Code, Cursor and Codex (only when the user
//! clicks), and reads whether each one already has it.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::util::{command, run_output};

pub const NAME: &str = "phoneloop";

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_default()
}

pub fn claude_bin() -> Option<PathBuf> {
    let h = home();
    let mut c = vec![
        h.join(".local/bin/claude"),
        h.join(".claude/local/claude"),
        PathBuf::from("/opt/homebrew/bin/claude"),
        PathBuf::from("/usr/local/bin/claude"),
        h.join(".npm-global/bin/claude"),
        h.join("AppData/Roaming/npm/claude.cmd"),
        h.join(".local/bin/claude.exe"),
    ];
    if let Ok(p) = which::which("claude") {
        c.insert(0, p);
    }
    c.into_iter().find(|p| p.exists())
}

pub fn status() -> (bool, bool, bool) {
    let claude = std::fs::read_to_string(home().join(".claude.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|v| v.get("mcpServers").and_then(|m| m.get(NAME)).is_some())
        .unwrap_or(false);
    let cursor = std::fs::read_to_string(home().join(".cursor/mcp.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|v| v.get("mcpServers").and_then(|m| m.get(NAME)).is_some())
        .unwrap_or(false);
    let codex = std::fs::read_to_string(home().join(".codex/config.toml"))
        .map(|t| t.contains(&format!("[mcp_servers.{NAME}]")))
        .unwrap_or(false);
    (claude, cursor, codex)
}

pub async fn connect(client: &str, url: &str) -> Result<()> {
    match client {
        "claude" => {
            let bin = claude_bin().ok_or_else(|| anyhow!("Claude Code isn't installed on this computer"))?;
            let mut rm = command(&bin);
            rm.args(["mcp", "remove", "--scope", "user", NAME]);
            let _ = run_output(rm, Duration::from_secs(20)).await;
            let mut c = command(&bin);
            c.args(["mcp", "add", "--transport", "http", "--scope", "user", NAME, url]);
            let (ok, out) = run_output(c, Duration::from_secs(30)).await?;
            if !ok {
                bail!(out.trim().to_string());
            }
        }
        "cursor" => {
            let p = home().join(".cursor/mcp.json");
            let mut v: Value = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}));
            if !v.get("mcpServers").map(Value::is_object).unwrap_or(false) {
                v["mcpServers"] = json!({});
            }
            v["mcpServers"][NAME] = json!({ "url": url });
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, serde_json::to_string_pretty(&v)?)?;
        }
        "codex" => {
            let p = home().join(".codex/config.toml");
            let txt = std::fs::read_to_string(&p).unwrap_or_default();
            let mut doc: toml_edit::DocumentMut = txt.parse().unwrap_or_default();
            if doc.get("mcp_servers").is_none() {
                let mut t = toml_edit::Table::new();
                t.set_implicit(true);
                doc["mcp_servers"] = toml_edit::Item::Table(t);
            }
            let mut entry = toml_edit::Table::new();
            entry["url"] = toml_edit::value(url);
            doc["mcp_servers"][NAME] = toml_edit::Item::Table(entry);
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, doc.to_string())?;
        }
        other => bail!("unknown AI tool {other}"),
    }
    Ok(())
}
