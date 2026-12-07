//! PhoneLoop desktop app: the main window (phones, mirror, bugs, activity), a menu-bar popover, MCP server.

mod adb;
mod ai_connect;
mod apk;
mod bugs;
mod companion;
mod device;
mod http_log;
mod logcat;
mod manager;
mod mcp;
mod model;
mod pairing;
mod server;
mod timeline;
mod toggles;
mod util;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager as _, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_global_shortcut::ShortcutState;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_positioner::{Position, WindowExt};

use crate::manager::{Manager, Paths};
use crate::model::{BugSummary, StateView};

pub struct App {
    pub m: Arc<Manager>,
    pub port: RwLock<u16>,
    pub token: String,
}

type Res<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl App {
    fn mcp_url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", *self.port.read())
    }
}

// ------------------------------------------------------------------ commands

#[tauri::command]
fn get_state(app: State<'_, App>) -> StateView {
    app.m.state()
}

#[tauri::command]
fn endpoints(app: State<'_, App>) -> Value {
    json!({"port": *app.port.read(), "token": app.token, "mcp": app.mcp_url(), "home": util::app_home()})
}

#[tauri::command]
fn recent(app: State<'_, App>, serial: String) -> Res<Vec<model::Event>> {
    let dev = app.m.device(Some(&serial)).map_err(err)?;
    let evs = dev.timeline.lock().last(150);
    Ok(evs)
}

#[tauri::command]
fn set_active(app: State<'_, App>, serial: String) {
    app.m.set_active(&serial);
}

#[tauri::command]
fn pair_qr(app: State<'_, App>) {
    app.m.pair_qr_start();
}

#[tauri::command]
fn pair_code(app: State<'_, App>, addr: String, code: String) {
    app.m.pair_code_start(addr, code);
}

#[tauri::command]
fn pair_cancel(app: State<'_, App>) {
    app.m.pair_cancel();
}

#[tauri::command]
async fn setup_phone(app: State<'_, App>, serial: Option<String>) -> Res<()> {
    app.m.setup_phone(serial.as_deref()).await.map_err(err)
}

#[tauri::command]
async fn toggle(app: State<'_, App>, serial: Option<String>, name: String, on: bool) -> Res<String> {
    app.m.toggle(serial.as_deref(), &name, on).await.map_err(err)
}

#[tauri::command]
async fn reverse(app: State<'_, App>, serial: Option<String>, port: u16, on: bool) -> Res<String> {
    app.m.reverse(serial.as_deref(), port, on).await.map_err(err)
}

#[tauri::command]
async fn save_minute(handle: AppHandle, app: State<'_, App>, serial: Option<String>) -> Res<BugSummary> {
    let b = app.m.capture_bug(serial.as_deref(), false).await.map_err(err)?;
    let _ = handle.emit("bug-saved", &b);
    Ok(b)
}

#[tauri::command]
async fn screenshot(handle: AppHandle, app: State<'_, App>, serial: Option<String>) -> Res<String> {
    let (path, png) = app.m.screenshot(serial.as_deref()).await.map_err(err)?;
    if let Ok(img) = image::load_from_memory(&png) {
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        let _ = handle.clipboard().write_image(&tauri::image::Image::new_owned(rgba.into_raw(), w, h));
    }
    Ok(path.to_string_lossy().into())
}

#[tauri::command]
async fn make_gif(app: State<'_, App>, serial: Option<String>, seconds: Option<u32>) -> Res<String> {
    let p = app.m.make_gif(serial.as_deref(), seconds.unwrap_or(10)).await.map_err(err)?;
    Ok(p.to_string_lossy().into())
}

/// Opens (or brings forward) the main window at a view: phone, bug (arg = id), bugs, pair, conditions, ai.
#[tauri::command]
fn record_start(app: State<'_, App>, serial: Option<String>) -> Res<()> {
    app.m.record_start(serial.as_deref()).map_err(err)
}

#[tauri::command]
async fn record_stop(app: State<'_, App>, serial: Option<String>) -> Res<String> {
    let p = app.m.record_stop(serial.as_deref()).await.map_err(err)?;
    Ok(p.to_string_lossy().into())
}

#[tauri::command]
fn open_main(handle: AppHandle, view: Option<String>, arg: Option<String>) -> Res<()> {
    open_main_window(&handle, view.as_deref().unwrap_or("phone"), arg.as_deref()).map_err(err)
}

#[tauri::command]
fn open_mirror(handle: AppHandle, app: State<'_, App>, serial: Option<String>) -> Res<()> {
    let dev = app.m.device(serial.as_deref()).map_err(err)?;
    app.m.set_active(&dev.serial);
    open_main_window(&handle, "phone", None).map_err(err)
}

#[tauri::command]
fn open_bug(handle: AppHandle, id: String) -> Res<()> {
    open_main_window(&handle, "bug", Some(&id)).map_err(err)
}

const MAIN: &str = "main";

/// Where the main window was, so it opens there next time (logical points).
#[derive(Serialize, Deserialize, Clone, Copy)]
struct Frame {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn frame_file() -> std::path::PathBuf {
    util::app_home().join("window.json")
}

fn saved_frame() -> Option<Frame> {
    let f: Frame = serde_json::from_slice(&std::fs::read(frame_file()).ok()?).ok()?;
    (f.w >= 600.0 && f.h >= 400.0 && f.w < 10000.0 && f.h < 10000.0).then_some(f)
}

fn save_frame(w: &tauri::WebviewWindow) {
    if w.is_minimized().unwrap_or(true) || w.is_maximized().unwrap_or(false) || w.is_fullscreen().unwrap_or(false) {
        return;
    }
    let (Ok(pos), Ok(size), Ok(scale)) = (w.outer_position(), w.inner_size(), w.scale_factor()) else { return };
    let f = Frame { x: pos.x as f64 / scale, y: pos.y as f64 / scale, w: size.width as f64 / scale, h: size.height as f64 / scale };
    let _ = std::fs::write(frame_file(), serde_json::to_vec(&f).unwrap_or_default());
}

/// True when the frame's top-left corner area is on one of the screens (a screen may have been unplugged).
fn on_a_screen(w: &tauri::WebviewWindow, f: &Frame) -> bool {
    w.available_monitors().unwrap_or_default().iter().any(|m| {
        let s = m.scale_factor();
        let (mx, my) = (m.position().x as f64 / s, m.position().y as f64 / s);
        let (mw, mh) = (m.size().width as f64 / s, m.size().height as f64 / s);
        let (cx, cy) = (f.x + 80.0, f.y + 20.0); // a bit of the title bar must be reachable
        cx >= mx && cx < mx + mw && cy >= my && cy < my + mh
    })
}

/// While the window is open PhoneLoop is a normal app (Dock icon, ⌘-Tab); closed, it's menu-bar only.
fn set_dock(handle: &AppHandle, visible: bool) {
    #[cfg(target_os = "macos")]
    let _ = handle.set_activation_policy(if visible { tauri::ActivationPolicy::Regular } else { tauri::ActivationPolicy::Accessory });
    #[cfg(not(target_os = "macos"))]
    let _ = (handle, visible);
}

static FRAME_GEN: AtomicU64 = AtomicU64::new(0);

fn open_main_window(handle: &AppHandle, view: &str, arg: Option<&str>) -> tauri::Result<()> {
    if let Some(w) = handle.get_webview_window(MAIN) {
        let _ = handle.emit_to(MAIN, "navigate", json!({ "view": view, "arg": arg }));
        set_dock(handle, true);
        let _ = w.unminimize();
        let _ = w.show();
        return w.set_focus();
    }
    set_dock(handle, true);
    let mut url = format!("app.html?view={}", urlencode(view));
    if let Some(a) = arg {
        url.push_str(&format!("&arg={}", urlencode(a)));
    }
    let frame = saved_frame();
    let b = WebviewWindowBuilder::new(handle, MAIN, WebviewUrl::App(url.into()))
        .title("PhoneLoop")
        .inner_size(frame.map_or(1180.0, |f| f.w), frame.map_or(760.0, |f| f.h))
        .min_inner_size(900.0, 560.0)
        .resizable(true)
        .visible(false);
    #[cfg(target_os = "macos")]
    let b = b
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(16.0, 20.0));
    let w = b.build()?;
    match frame {
        Some(f) if on_a_screen(&w, &f) => {
            let _ = w.set_position(tauri::LogicalPosition::new(f.x, f.y));
        }
        _ => {
            let _ = w.center();
        }
    }
    let w2 = w.clone();
    let h2 = handle.clone();
    w.on_window_event(move |e| match e {
        // Remember the frame a moment after the user stops moving or resizing.
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
            let gen = FRAME_GEN.fetch_add(1, Ordering::Relaxed) + 1;
            let w3 = w2.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                if FRAME_GEN.load(Ordering::Relaxed) == gen {
                    save_frame(&w3);
                }
            });
        }
        WindowEvent::CloseRequested { .. } => save_frame(&w2),
        WindowEvent::Destroyed => set_dock(&h2, false),
        _ => {}
    });
    let _ = w.show();
    w.set_focus()
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tauri::command]
fn bug_detail(app: State<'_, App>, id: String) -> Res<Value> {
    app.m.bugs.detail(&id).map_err(err)
}

#[tauri::command]
fn delete_bug(app: State<'_, App>, id: String) -> Res<()> {
    app.m.bugs.delete(&id).map_err(err)?;
    app.m.mark();
    Ok(())
}

#[tauri::command]
fn copy_bug_for_ai(handle: AppHandle, app: State<'_, App>, id: String) -> Res<()> {
    let md = app.m.bugs.summary_text(&id).map_err(err)?;
    let dir = app.m.bugs.dir(&id);
    let text = format!("Fix this bug from my Android phone. Everything is in {} (replay.mp4, timeline.json, logs.txt, frames/). If you have the PhoneLoop MCP tools, call get_bug with id \"{id}\".\n\n{md}", dir.display());
    handle.clipboard().write_text(text).map_err(err)
}

#[tauri::command]
fn copy_text(handle: AppHandle, text: String) -> Res<()> {
    handle.clipboard().write_text(text).map_err(err)
}

#[tauri::command]
fn reveal(handle: AppHandle, path: String) -> Res<()> {
    use tauri_plugin_opener::OpenerExt;
    handle.opener().reveal_item_in_dir(path).map_err(err)
}

#[tauri::command]
fn open_folder(handle: AppHandle, which: String) -> Res<()> {
    use tauri_plugin_opener::OpenerExt;
    let p = if which == "captures" { util::captures_dir() } else { util::bugs_dir() };
    handle.opener().open_path(p.to_string_lossy(), None::<&str>).map_err(err)
}

#[tauri::command]
async fn connect_ai(app: State<'_, App>, client: String) -> Res<()> {
    ai_connect::connect(&client, &app.mcp_url()).await.map_err(err)?;
    refresh_ai(&app.m, &app.mcp_url());
    Ok(())
}

fn refresh_ai(m: &Manager, url: &str) {
    let (claude, cursor, codex) = ai_connect::status();
    let mut ai = m.ai.write();
    ai.url = url.to_string();
    ai.claude = claude;
    ai.cursor = cursor;
    ai.codex = codex;
    drop(ai);
    m.mark();
}

#[tauri::command]
fn hide_panel(handle: AppHandle) {
    if let Some(w) = handle.get_webview_window("panel") {
        let _ = w.hide();
    }
}

#[tauri::command]
fn quit(handle: AppHandle) {
    handle.exit(0);
}

/// Lets the web views report problems (e.g. video decoding) to the app's log.
#[tauri::command]
fn ui_log(msg: String) {
    eprintln!("[ui] {msg}");
}

// ---------------------------------------------------------------------- app

fn toggle_panel(handle: &AppHandle) {
    let Some(w) = handle.get_webview_window("panel") else { return };
    if w.is_visible().unwrap_or(false) {
        let _ = w.hide();
    } else {
        #[cfg(target_os = "macos")]
        let _ = w.move_window(Position::TrayBottomCenter);
        #[cfg(not(target_os = "macos"))]
        let _ = w.move_window(Position::TrayCenter);
        let _ = w.show();
        let _ = w.set_focus();
        let _ = handle.emit("panel-shown", ());
    }
}

fn resource(handle: &AppHandle, name: &str) -> std::path::PathBuf {
    let bundled = handle
        .path()
        .resolve(format!("resources/{name}"), tauri::path::BaseDirectory::Resource)
        .ok()
        .filter(|p| p.exists());
    // Dev builds can also use the source folder; release builds keep no build-machine paths.
    #[cfg(debug_assertions)]
    let bundled = bundled.or_else(|| Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources").join(name)));
    bundled.unwrap_or_else(|| std::path::PathBuf::from("resources").join(name))
}

pub fn run() {
    let shortcut = tauri_plugin_global_shortcut::Builder::new()
        .with_shortcuts(["CmdOrCtrl+Shift+B"])
        .expect("shortcut")
        .with_handler(|handle, _sc, event| {
            if event.state != ShortcutState::Pressed {
                return;
            }
            let handle = handle.clone();
            tauri::async_runtime::spawn(async move {
                let app = handle.state::<App>();
                match app.m.capture_bug(None, false).await {
                    Ok(b) => {
                        let _ = handle.emit("bug-saved", &b);
                        let _ = handle.notification().builder().title("Last minute saved").body(&b.title).show();
                    }
                    Err(e) => {
                        let _ = handle.notification().builder().title("Couldn't save").body(e.to_string()).show();
                    }
                }
            });
        })
        .build();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_positioner::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(shortcut)
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let handle = app.handle().clone();
            let paths = Paths {
                server_jar: resource(&handle, "scrcpy-server-5.0.1.jar"),
                companion_apk: resource(&handle, "companion.apk"),
                demoshop_apk: resource(&handle, "demoshop.apk"),
            };
            let h1 = handle.clone();
            let h2 = handle.clone();
            let h3 = handle.clone();
            let m = Manager::new(
                adb::Adb::new(util::find_adb()),
                paths,
                Arc::new(move |s| {
                    let _ = h1.emit("state", s);
                }),
                Arc::new(move |serial, ev| {
                    let _ = h2.emit("timeline", json!({"serial": serial, "event": ev}));
                }),
                Arc::new(move |title, body| {
                    let _ = h3.notification().builder().title(title).body(body).show();
                }),
            );
            let token: String = {
                use rand::Rng;
                let mut r = rand::rng();
                (0..24).map(|_| char::from(b"abcdefghijklmnopqrstuvwxyz0123456789"[r.random_range(0..36)])).collect()
            };
            app.manage(App { m: m.clone(), port: RwLock::new(server::BASE_PORT), token: token.clone() });

            let h = handle.clone();
            tauri::async_runtime::spawn(async move {
                match server::start(m.clone(), token).await {
                    Ok(port) => {
                        let app = h.state::<App>();
                        *app.port.write() = port;
                        refresh_ai(&m, &app.mcp_url());
                        #[cfg(debug_assertions)]
                        let _ = std::fs::write(util::app_home().join(".dev-endpoint"), format!("{port} {}", app.token));
                    }
                    Err(e) => eprintln!("server failed: {e:#}"),
                }
                m.start();
            });

            // Menu-bar icon.
            let open_i = MenuItem::with_id(app, "open", "Open PhoneLoop", true, None::<&str>)?;
            let open_bugs = MenuItem::with_id(app, "bugs", "Open bugs folder", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "Quit PhoneLoop", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_i, &open_bugs, &PredefinedMenuItem::separator(app)?, &quit_i])?;
            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?;
            TrayIconBuilder::with_id("main")
                .icon_templated(icon)
                .tooltip("PhoneLoop")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "quit" => app.exit(0),
                    "open" => {
                        let _ = open_main_window(app, "phone", None);
                    }
                    "bugs" => {
                        use tauri_plugin_opener::OpenerExt;
                        let _ = app.opener().open_path(util::bugs_dir().to_string_lossy(), None::<&str>);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    tauri_plugin_positioner::on_tray_event(tray.app_handle(), &event);
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        toggle_panel(tray.app_handle());
                    }
                })
                .build(app)?;

            if let Some(panel) = app.get_webview_window("panel") {
                #[cfg(target_os = "macos")]
                let _ = window_vibrancy::apply_vibrancy(&panel, window_vibrancy::NSVisualEffectMaterial::Popover, Some(window_vibrancy::NSVisualEffectState::Active), Some(14.0));
                #[cfg(target_os = "windows")]
                let _ = window_vibrancy::apply_mica(&panel, None);
                let p2 = panel.clone();
                panel.on_window_event(move |e| {
                    if let WindowEvent::Focused(false) = e {
                        if std::env::var("PHONELOOP_PIN_PANEL").is_err() {
                            let _ = p2.hide();
                        }
                    }
                });
                if std::env::var("PHONELOOP_SHOW_PANEL").is_ok() {
                    let _ = panel.move_window(Position::TopRight);
                    let _ = panel.show();
                }
            }
            // The window opens at launch; after that, the menu-bar icon and the Dock bring it back.
            if std::env::var("PHONELOOP_NO_WINDOW").is_err() {
                open_main_window(&handle, "phone", None)?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state, endpoints, recent, set_active, pair_qr, pair_code, pair_cancel, setup_phone, toggle, reverse,
            save_minute, screenshot, make_gif, record_start, record_stop, open_main, open_mirror, open_bug, bug_detail, delete_bug, copy_bug_for_ai,
            copy_text, reveal, open_folder, connect_ai, hide_panel, quit, ui_log
        ])
        .build(tauri::generate_context!())
        .expect("error while building PhoneLoop");

    app.run(|handle, event| match event {
        // Closing windows keeps the menu-bar app running; only Quit exits.
        RunEvent::ExitRequested { api, code: None, .. } => api.prevent_exit(),
        // Dock icon clicked (only shown while the window is open, or just closing).
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { has_visible_windows: false, .. } => {
            let _ = open_main_window(handle, "phone", None);
        }
        _ => {}
    });
}
