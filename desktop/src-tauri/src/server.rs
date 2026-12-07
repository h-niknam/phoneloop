//! Local HTTP server (127.0.0.1 only): MCP for AI tools, the live video WebSocket for mirror
//! windows, and saved files (bug videos) for the bug viewer.

use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use phoneloop_stream::{ControlEvent, KeyAction, Packet, TouchAction};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::manager::Manager;
use crate::model::Source;

pub const BASE_PORT: u16 = 47800;

#[derive(Clone)]
pub struct Ctx {
    pub m: Arc<Manager>,
    pub token: String,
}

pub async fn start(m: Arc<Manager>, token: String) -> anyhow::Result<u16> {
    let ctx = Ctx { m, token };
    let files = Router::new()
        .nest_service("/files", tower_http::services::ServeDir::new(crate::util::app_home()))
        .layer(middleware::from_fn_with_state(ctx.clone(), require_token));
    let app = Router::new()
        .route("/mcp", post(mcp_post).get(mcp_get).delete(mcp_delete))
        .route("/ws/video/{serial}", get(video_ws))
        .route("/health", get(|| async { "ok" }))
        .merge(files);
    // Debug builds only: lets the UI run in a normal browser (UI checks, demo recordings).
    #[cfg(debug_assertions)]
    let app = app.route("/dev/invoke/{cmd}", post(dev_invoke));
    let app = app.with_state(ctx);
    let mut port = BASE_PORT;
    let listener = loop {
        match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => break l,
            Err(_) if port < BASE_PORT + 20 => port += 1,
            Err(e) => return Err(e.into()),
        }
    };
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(port)
}

/// The same commands the Tauri windows call, over HTTP. Debug builds only, token required.
#[cfg(debug_assertions)]
async fn dev_invoke(State(ctx): State<Ctx>, Path(cmd): Path<String>, Query(q): Query<TokenQ>, body: Option<Json<Value>>) -> Response {
    if q.token.as_deref() != Some(ctx.token.as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let a = body.map(|Json(v)| v).unwrap_or(json!({}));
    let s = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_string);
    let m = &ctx.m;
    let r: anyhow::Result<Value> = async {
        Ok(match cmd.as_str() {
            "get_state" => serde_json::to_value(m.state())?,
            "recent" => serde_json::to_value(m.device(s("serial").as_deref())?.timeline.lock().last(150))?,
            "set_active" => {
                m.set_active(&s("serial").unwrap_or_default());
                Value::Null
            }
            "toggle" => json!(m.toggle(s("serial").as_deref(), &s("name").unwrap_or_default(), a["on"].as_bool().unwrap_or(false)).await?),
            "reverse" => json!(m.reverse(s("serial").as_deref(), a["port"].as_u64().unwrap_or(0) as u16, a["on"].as_bool().unwrap_or(false)).await?),
            "save_minute" => serde_json::to_value(m.capture_bug(s("serial").as_deref(), false).await?)?,
            "screenshot" => json!(m.screenshot(s("serial").as_deref()).await?.0),
            "record_start" => {
                m.record_start(s("serial").as_deref())?;
                Value::Null
            }
            "record_stop" => json!(m.record_stop(s("serial").as_deref()).await?),
            "make_gif" => json!(m.make_gif(s("serial").as_deref(), a["seconds"].as_u64().unwrap_or(10) as u32).await?),
            "bug_detail" => m.bugs.detail(&s("id").unwrap_or_default())?,
            "setup_phone" => {
                m.setup_phone(s("serial").as_deref()).await?;
                Value::Null
            }
            "pair_qr" => {
                m.pair_qr_start();
                Value::Null
            }
            "pair_cancel" => {
                m.pair_cancel();
                Value::Null
            }
            other => anyhow::bail!("{other} is not available in the browser preview"),
        })
    }
    .await;
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct TokenQ {
    token: Option<String>,
}

async fn require_token(State(ctx): State<Ctx>, Query(q): Query<TokenQ>, req: Request, next: Next) -> Response {
    if q.token.as_deref() != Some(ctx.token.as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

/// Browsers send an Origin header; AI tools don't. Refusing web origins blocks DNS-rebinding pages.
fn origin_ok(h: &HeaderMap) -> bool {
    match h.get("origin").and_then(|v| v.to_str().ok()) {
        None => true,
        Some(o) => o.starts_with("http://127.0.0.1") || o.starts_with("http://localhost") || o.starts_with("tauri://") || o.starts_with("http://tauri.localhost"),
    }
}

async fn mcp_post(State(ctx): State<Ctx>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut resp = if let Some(batch) = body.as_array() {
        let mut out = vec![];
        for r in batch {
            if let Some(v) = crate::mcp::handle(&ctx.m, r.clone()).await {
                out.push(v);
            }
        }
        if out.is_empty() {
            StatusCode::ACCEPTED.into_response()
        } else {
            Json(Value::Array(out)).into_response()
        }
    } else {
        match crate::mcp::handle(&ctx.m, body).await {
            Some(v) => Json(v).into_response(),
            None => StatusCode::ACCEPTED.into_response(),
        }
    };
    resp.headers_mut().insert("mcp-session-id", "phoneloop".parse().unwrap());
    resp
}

async fn mcp_get() -> Response {
    // No server-initiated stream; tools like wait_for cover live events.
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

async fn mcp_delete() -> Response {
    StatusCode::OK.into_response()
}

async fn video_ws(State(ctx): State<Ctx>, Path(serial): Path<String>, Query(q): Query<TokenQ>, ws: WebSocketUpgrade) -> Response {
    if q.token.as_deref() != Some(ctx.token.as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.on_upgrade(move |socket| video_session(ctx, serial, socket))
}

fn pack(p: &Packet) -> Message {
    let mut b = Vec::with_capacity(p.data.len() + 9);
    b.push((p.keyframe as u8) | ((p.config as u8) << 1));
    b.extend_from_slice(&p.pts_us.to_be_bytes());
    b.extend_from_slice(&p.data);
    Message::Binary(b.into())
}

async fn video_session(ctx: Ctx, serial: String, mut socket: WebSocket) {
    let Ok(dev) = ctx.m.device(Some(&serial)) else {
        let _ = socket.send(Message::Text(json!({"type":"error","message":"This phone is not connected."}).to_string().into())).await;
        return;
    };
    dev.mirror_open.store(true, std::sync::atomic::Ordering::Relaxed);
    ctx.m.mark();
    // Wait for the stream to be up (it may be starting).
    let stream = loop {
        if let Some(s) = dev.stream() {
            break s;
        }
        if socket.send(Message::Text(json!({"type":"waiting"}).to_string().into())).await.is_err() {
            dev.mirror_open.store(false, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    };
    let info_msg = |s: &phoneloop_stream::Stream| {
        let i = s.info();
        Message::Text(json!({"type":"info","width":i.width,"height":i.height,"codec":i.codec_string,"name":dev.view().name}).to_string().into())
    };
    let mut rx = stream.subscribe();
    let mut ok = socket.send(info_msg(&stream)).await.is_ok();
    for p in stream.snapshot_for_new_viewer() {
        if !ok {
            break;
        }
        ok = socket.send(pack(&p)).await.is_ok();
    }
    while ok {
        tokio::select! {
            r = rx.recv() => match r {
                Ok(p) => {
                    if p.config {
                        ok = socket.send(info_msg(&stream)).await.is_ok();
                    }
                    if ok { ok = socket.send(pack(&p)).await.is_ok(); }
                }
                Err(RecvError::Lagged(_)) => {
                    // Too slow: restart from the latest keyframe.
                    rx = stream.subscribe();
                    ok = socket.send(info_msg(&stream)).await.is_ok();
                    for p in stream.snapshot_for_new_viewer() {
                        if !ok { break; }
                        ok = socket.send(pack(&p)).await.is_ok();
                    }
                }
                Err(RecvError::Closed) => break,
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        if let Some(ev) = to_control(&v) {
                            if let Err(e) = dev.input(ev, Source::Computer).await {
                                eprintln!("control failed: {e:#}");
                            }
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            },
        }
        if !stream.is_alive() {
            let _ = socket.send(Message::Text(json!({"type":"ended"}).to_string().into())).await;
            break;
        }
    }
    dev.mirror_open.store(false, std::sync::atomic::Ordering::Relaxed);
    ctx.m.mark();
}

fn to_control(v: &Value) -> Option<ControlEvent> {
    let n = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let u = |k: &str| n(k).max(0.0) as u32;
    Some(match v.get("t")?.as_str()? {
        "touch" => ControlEvent::Touch {
            action: match v.get("a")?.as_str()? {
                "down" => TouchAction::Down,
                "up" => TouchAction::Up,
                _ => TouchAction::Move,
            },
            x: u("x"),
            y: u("y"),
            frame_w: u("w"),
            frame_h: u("h"),
        },
        "scroll" => ControlEvent::Scroll { x: u("x"), y: u("y"), frame_w: u("w"), frame_h: u("h"), h: n("dx") as f32, v: n("dy") as f32 },
        "key" => ControlEvent::Key {
            keycode: u("code"),
            action: if v.get("a").and_then(Value::as_str) == Some("up") { KeyAction::Up } else { KeyAction::Down },
            repeat: 0,
            meta: u("meta"),
        },
        "text" => ControlEvent::Text(v.get("s")?.as_str()?.to_string()),
        "paste" => ControlEvent::SetClipboard { text: v.get("s")?.as_str()?.to_string(), paste: true },
        "back" => ControlEvent::BackOrScreenOn,
        "rotate" => ControlEvent::RotateDevice,
        _ => return None,
    })
}
