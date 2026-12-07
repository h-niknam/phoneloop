import { invoke } from "@tauri-apps/api/core";
import { listen as tauriListen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

import phone from "@tabler/icons/outline/device-mobile.svg?raw";
import desktop from "@tabler/icons/outline/device-desktop.svg?raw";
import camera from "@tabler/icons/outline/camera.svg?raw";
import gif from "@tabler/icons/outline/gif.svg?raw";
import sparkles from "@tabler/icons/outline/sparkles.svg?raw";
import bug from "@tabler/icons/outline/bug.svg?raw";
import moon from "@tabler/icons/outline/moon.svg?raw";
import textSize from "@tabler/icons/outline/text-size.svg?raw";
import finger from "@tabler/icons/outline/hand-finger.svg?raw";
import eye from "@tabler/icons/outline/eye.svg?raw";
import bolt from "@tabler/icons/outline/bolt.svg?raw";
import grid from "@tabler/icons/outline/layout-grid.svg?raw";
import world from "@tabler/icons/outline/world.svg?raw";
import chevron from "@tabler/icons/outline/chevron-down.svg?raw";
import dots from "@tabler/icons/outline/dots.svg?raw";
import back from "@tabler/icons/outline/arrow-back-up.svg?raw";
import home from "@tabler/icons/outline/home.svg?raw";
import square from "@tabler/icons/outline/square.svg?raw";
import copy from "@tabler/icons/outline/copy.svg?raw";
import folder from "@tabler/icons/outline/folder.svg?raw";
import trash from "@tabler/icons/outline/trash.svg?raw";
import x from "@tabler/icons/outline/x.svg?raw";
import check from "@tabler/icons/outline/check.svg?raw";
import alert from "@tabler/icons/outline/alert-triangle.svg?raw";
import fileText from "@tabler/icons/outline/file-text.svg?raw";
import plug from "@tabler/icons/outline/plug-connected.svg?raw";
import rotate from "@tabler/icons/outline/rotate-clockwise.svg?raw";
import keyboard from "@tabler/icons/outline/keyboard.svg?raw";
import point from "@tabler/icons/outline/point.svg?raw";
import list from "@tabler/icons/outline/list-details.svg?raw";
import plus from "@tabler/icons/outline/plus.svg?raw";
import record from "@tabler/icons/outline/player-record.svg?raw";
import stop from "@tabler/icons/outline/player-stop.svg?raw";

const raw: Record<string, string> = {
  phone, desktop, camera, gif, sparkles, bug, moon, textSize, finger, eye, bolt, grid, world, chevron, dots,
  back, home, square, copy, folder, trash, x, check, alert, fileText, plug, rotate, keyboard, point, list, plus,
  record, stop,
};

export function icon(name: string, cls = "ic"): string {
  const s = raw[name] ?? raw.point;
  return s.replace("<svg", `<svg class="${cls}" aria-hidden="true"`).replace(/ width="24" height="24"/, "");
}

export type Source = "computer" | "phone" | "ai" | "log" | "net" | "crash" | "system";

export interface Ev {
  id: number;
  t: number;
  source: Source;
  kind: string;
  text: string;
  data: any;
  level?: string | null;
}

export interface Toggles {
  dark: boolean; font: boolean; taps: boolean; awake: boolean; no_anim: boolean; bounds: boolean; reverse: number[];
}

export interface Device {
  serial: string; name: string; android: string; battery: number | null; transport: string; ip: string | null;
  status: string; companion: string; recording: boolean; buffered: number; foreground: string | null; screen: string | null;
  toggles: Toggles; mirror_open: boolean;
  /** When the screen recording started (ms since epoch), while one runs. */
  clip_since: number | null;
}

export interface Bug { id: string; title: string; device: string; created: number; dir: string; crash: boolean; auto: boolean }

export interface AppState {
  devices: Device[];
  active: string | null;
  recent: Ev[];
  bugs: Bug[];
  ai: { url: string; claude: boolean; cursor: boolean; codex: boolean; last_call: string | null; last_call_t: number | null };
  pairing: { stage: string; qr_svg: string | null; message: string } | null;
  buffer_secs: number;
  busy: string | null;
}

// Inside the app the UI talks to Rust through Tauri. In a plain browser (dev builds only: UI checks and
// demo recordings) the same calls go over the local server's /dev bridge, proxied by Vite at /pl.
export const inApp = "__TAURI_INTERNALS__" in window;
const qs = new URLSearchParams(location.search);
if (!inApp && qs.get("pltoken")) localStorage.setItem("pl.dev", JSON.stringify({ port: Number(qs.get("plport") ?? 47800), token: qs.get("pltoken") }));
const dev: { port: number; token: string } = inApp ? { port: 0, token: "" } : JSON.parse(localStorage.getItem("pl.dev") ?? '{"port":47800,"token":""}');

async function bridge<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  switch (cmd) {
    case "endpoints":
      return { port: dev.port, token: dev.token, mcp: `http://127.0.0.1:${dev.port}/mcp`, home: "" } as T;
    // Browser preview: the main window is app.html in a named tab; it navigates itself when it's this page.
    case "open_main": case "open_mirror": case "open_bug": {
      const view = cmd === "open_bug" ? "bug" : cmd === "open_mirror" ? "phone" : String(args.view ?? "phone");
      const arg = cmd === "open_bug" ? String(args.id) : (args.arg as string | null) ?? "";
      if (location.pathname.endsWith("/app.html")) window.dispatchEvent(new CustomEvent("pl-navigate", { detail: { view, arg } }));
      else window.open(`/app.html?view=${encodeURIComponent(view)}&arg=${encodeURIComponent(arg)}`, "pl-main");
      return null as T;
    }
    case "hide_panel": case "reveal": case "open_folder": case "copy_text": case "copy_bug_for_ai": case "connect_ai": case "quit": case "delete_bug":
      return null as T;
  }
  const r = await fetch(`/pl/dev/invoke/${cmd}?token=${encodeURIComponent(dev.token)}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(args) });
  if (!r.ok) throw await r.text();
  return r.json();
}

export const call = <T = any>(cmd: string, args?: Record<string, unknown>): Promise<T> => (inApp ? invoke<T>(cmd, args) : bridge<T>(cmd, args));

type Handler<T> = (e: { payload: T }) => void;
export function listen<T>(name: string, cb: Handler<T>): Promise<() => void> {
  if (inApp) return tauriListen<T>(name, cb);
  // Browser preview: poll instead of push.
  let stop = false;
  if (name === "state") {
    const tick = async () => { if (stop) return; try { cb({ payload: await bridge<T>("get_state") }); } catch {} setTimeout(tick, 400); };
    tick();
  } else if (name === "navigate") {
    const h = (e: Event) => cb({ payload: (e as CustomEvent).detail as T });
    window.addEventListener("pl-navigate", h);
    return Promise.resolve(() => window.removeEventListener("pl-navigate", h));
  } else if (name === "timeline") {
    let last = -1;
    let serial: string | null = null;
    const tick = async () => {
      if (stop) return;
      try {
        // Follow the phone the window shows (it can switch), unless the page names one.
        const now = qs.get("serial") ?? (await bridge<AppState>("get_state")).active;
        if (now !== serial) { serial = now; last = -1; }
        const evs = await bridge<Ev[]>("recent", { serial });
        for (const e of evs) if (last >= 0 && e.id > last) cb({ payload: { serial, event: e } as T });
        last = Math.max(last, 0, ...evs.map((e) => e.id));
      } catch {}
      setTimeout(tick, 300);
    };
    tick();
  }
  return Promise.resolve(() => { stop = true; });
}

/** The Tauri window, or null in a browser preview. */
export const win = () => (inApp ? getCurrentWindow() : null);

export function sourceIcon(s: Source): string {
  const name = s === "computer" ? "desktop" : s === "ai" ? "sparkles" : s === "crash" ? "bug" : s === "log" ? "fileText" : s === "net" ? "world" : s === "system" ? "check" : "phone";
  return `<span class="src ${s}" title="${sourceLabel(s)}">${icon(name)}</span>`;
}

export function sourceLabel(s: Source): string {
  return { computer: "From this computer", phone: "On the phone", ai: "By AI", log: "App log", net: "Network call (from the app's log)", crash: "Crash", system: "PhoneLoop" }[s];
}

export function esc(s: string): string {
  return s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]!));
}

export function ago(t: number, now = Date.now()): string {
  const s = Math.max(0, Math.round((now - t) / 1000));
  if (s < 5) return "now";
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}

export function mmss(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

export const isMac = navigator.userAgent.includes("Mac");
export const saveKeys = isMac ? "⌘⇧B" : "Ctrl+Shift+B";

let toastTimer = 0;
export function toast(msg: string) {
  let el = document.querySelector<HTMLDivElement>(".toast");
  if (!el) {
    el = document.createElement("div");
    el.className = "toast";
    el.setAttribute("role", "status");
    document.body.appendChild(el);
  }
  el.textContent = msg;
  el.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => el!.classList.remove("show"), 2200);
}

export async function endpoints(): Promise<{ port: number; token: string; mcp: string; home: string }> {
  return call("endpoints");
}
