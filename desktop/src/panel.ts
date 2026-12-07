// The menu-bar popover: a glance and the quick actions. Everything else lives in the main window.
import { LogicalSize } from "@tauri-apps/api/dpi";
import { AppState, Device, Ev, ago, call, esc, icon, listen, mmss, saveKeys, sourceIcon, toast, win } from "./api";

const app = document.getElementById("app")!;
let S: AppState | null = null;
let menuOpen = false;
const WIDTH = 340;

/** The phone shown: the chosen one while it's here, else any online phone, else one waiting for Allow. */
function active(): Device | undefined {
  if (!S) return undefined;
  const here = (d: Device) => d.status === "online" || d.status === "unauthorized";
  const chosen = S.devices.find((d) => d.serial === S!.active);
  return (chosen && here(chosen) ? chosen : undefined) ?? S.devices.find((d) => d.status === "online") ?? S.devices.find(here);
}

function meta(d: Device): string {
  const parts = [d.android ? `Android ${d.android}` : "", { wifi: "Wi-Fi", usb: "USB", emulator: "Emulator" }[d.transport] ?? d.transport];
  if (d.battery != null) parts.push(`${d.battery}%`);
  return parts.filter(Boolean).join(" · ");
}

const openMain = (view = "phone", arg?: string) => call("open_main", { view, arg: arg ?? null }).then(() => call("hide_panel"));

function render() {
  if (!S) return;
  const d = active();
  const online = !!d && d.status === "online";
  const phones = S.devices.filter((x) => x.status === "online");
  app.innerHTML = `
    <header class="dev">
      <div class="dev-main">
        <span class="dot ${online ? "on" : ""}"></span>
        <div style="min-width:0">
          <div class="dev-name">${online ? esc(d!.name) : "PhoneLoop"}</div>
          <div class="dev-meta">${online ? esc(meta(d!)) : d ? "Waiting for Allow on the phone" : "No phone connected"}</div>
        </div>
      </div>
      <button class="btn ghost icon" data-act="window" title="Open PhoneLoop window" aria-label="Open PhoneLoop window">${icon("desktop")}</button>
      <button class="btn ghost icon" id="menu" aria-label="More">${icon("dots")}</button>
    </header>
    ${online ? deviceView(d!) : emptyView(d)}
    ${footer()}
    <div class="menu ${menuOpen ? "open" : ""}" role="menu">
      ${phones.length > 1 ? phones.map((x) => `<button data-dev="${esc(x.serial)}">${icon("phone")} ${esc(x.name)}${x.serial === d?.serial ? `<span class="cur">${icon("check")}</span>` : ""}</button>`).join("") + "<hr>" : ""}
      <button data-act="window">${icon("desktop")} Open PhoneLoop</button>
      <button data-act="pair">${icon("plus")} Add a phone</button>
      <button data-act="bugs">${icon("bug")} Saved bugs</button>
      <button data-act="conditions">${icon("grid")} Test conditions</button>
      <button data-act="ai">${icon("sparkles")} Connect AI</button>
      <hr>
      <button data-act="folder">${icon("folder")} Open screenshots and GIFs</button>
      <button data-act="quit">${icon("x")} Quit PhoneLoop</button>
    </div>
    ${S.busy ? `<div class="busy">${esc(S.busy)}</div>` : ""}`;
  fit();
}

function emptyView(unauth?: Device): string {
  if (unauth) {
    return `<section class="connect">
      <div class="hero-ic">${icon("phone", "ic big")}</div>
      <h1>Allow this computer</h1>
      <p>Tap <b>Allow</b> on the phone's “Allow USB debugging?” prompt.</p>
    </section>`;
  }
  return `<section class="connect">
    <div class="hero-ic">${icon("phone", "ic big")}</div>
    <h1>Connect a phone</h1>
    <p>Same Wi-Fi as this computer, or a USB cable.</p>
    <button class="btn primary wide" data-act="pair">${icon("plus")} Connect a phone</button>
  </section>`;
}

function deviceView(d: Device): string {
  const banner =
    d.companion === "ready"
      ? ""
      : d.companion === "setting_up"
        ? `<div class="banner">Setting up the phone…</div>`
        : `<div class="banner"><span><b>Finish setup</b> for every tap in the log.</span><button class="btn primary" id="setup">Set up</button></div>`;
  const bug = S!.bugs[0];
  return `
    ${banner}
    <section class="tape" aria-label="Last minute replay">
      <div class="tape-head">
        <span class="dot ${d.recording ? "rec" : ""}"></span>
        <span class="label">Last minute</span>
        <span>${d.recording ? "always recording" : "starting…"}</span>
        <span class="num faint">${d.recording ? `${Math.min(d.buffered, 60)}s held` : ""}</span>
      </div>
      <div class="strip" id="strip">${strip(S!.recent, d.buffered)}</div>
      <div class="scale" aria-hidden="true"><span>−60s</span><span>now</span></div>
      <button class="btn save" id="save">${icon("bug")} Save last minute <span class="kbd">${saveKeys}</span></button>
    </section>
    <section class="actions">
      <button class="btn" id="shot">${icon("camera")} Screenshot</button>
      <button class="btn" id="gif">${icon("gif")} GIF</button>
      ${d.clip_since
        ? `<button class="btn recording" id="record">${icon("stop")} Stop <span class="num" data-since="${d.clip_since}">${mmss(Date.now() - d.clip_since)}</span></button>`
        : `<button class="btn" id="record" title="Record the phone's screen as a video">${icon("record")} Record video</button>`}
    </section>
    ${bug ? `<button class="lastbug" data-bug="${esc(bug.id)}" title="${esc(bug.title)}">${sourceIcon(bug.crash ? "crash" : "computer")}<span class="txt">${esc(bug.title)}</span><span class="t num" data-t="${bug.created}">${ago(bug.created)}</span></button>` : ""}`;
}

function strip(evs: Ev[], held = 60): string {
  const now = Date.now();
  const heldPct = Math.max(0, Math.min(100, (held / 60) * 100));
  const ticks = evs
    .filter((e) => now - e.t <= 60000 && e.kind !== "scroll")
    .map((e) => {
      const x = 100 - ((now - e.t) / 60000) * 100;
      return `<span class="tick k-${e.kind} s-${e.source}" style="left:${x.toFixed(2)}%" title="${esc(e.text)}"></span>`;
    })
    .join("");
  return `<span class="held" style="width:${heldPct.toFixed(1)}%"></span>${ticks}<span class="now"></span>`;
}

function footer(): string {
  const ai = S!.ai;
  const names = [ai.claude && "Claude Code", ai.cursor && "Cursor", ai.codex && "Codex"].filter(Boolean) as string[];
  const last = ai.last_call && ai.last_call_t && Date.now() - ai.last_call_t < 10 * 60000 ? `${esc(ai.last_call)} · ${ago(ai.last_call_t)}` : "";
  if (!names.length) {
    return `<footer class="ai">${icon("sparkles")}<span>Let your AI use this phone</span><button class="btn" data-act="ai">Connect AI</button></footer>`;
  }
  return `<footer class="ai">${icon("sparkles")}<span class="who">${names.join(", ")}</span><span>connected</span>${last ? `<span class="last" title="Last thing your AI did">${last}</span>` : ""}</footer>`;
}

/** The popover is as tall as what it shows. */
let lastH = 0;
function fit() {
  const h = Math.ceil(app.scrollHeight);
  if (!h || Math.abs(h - lastH) < 2) return;
  lastH = h;
  win()?.setSize(new LogicalSize(WIDTH, h)).catch(() => {});
}

async function act(fn: () => Promise<unknown>, ok?: (r: any) => string) {
  try {
    const r = await fn();
    if (ok) toast(ok(r));
  } catch (e) {
    toast(String(e));
  }
}

app.addEventListener("click", (ev) => {
  const t = ev.target as HTMLElement;
  const b = t.closest<HTMLElement>("button");
  if (!t.closest(".menu") && !t.closest("#menu") && menuOpen) {
    menuOpen = false;
    render();
    if (!b) return;
  }
  if (!b) return;
  const d = active();
  if (b.id === "menu") { menuOpen = !menuOpen; render(); return; }
  if (b.dataset.dev) { menuOpen = false; call("set_active", { serial: b.dataset.dev }); return; }
  const a = b.dataset.act;
  if (a) {
    menuOpen = false;
    if (a === "quit") call("quit");
    else if (a === "folder") call("open_folder", { which: "captures" });
    else openMain(a === "window" ? "phone" : a);
    render();
    return;
  }
  if (b.dataset.bug) { openMain("bug", b.dataset.bug); return; }
  if (b.id === "save") act(() => call("save_minute", { serial: d?.serial }), (bug) => `Saved: ${bug.title}`);
  else if (b.id === "shot") act(() => call("screenshot", { serial: d?.serial }), () => "Screenshot copied. Paste it anywhere.");
  else if (b.id === "gif") act(() => call<string>("make_gif", { serial: d?.serial, seconds: 10 }).then((p) => call("reveal", { path: p })), () => "GIF of the last 10 s saved");
  else if (b.id === "record" && d) {
    if (d.clip_since) act(() => call<string>("record_stop", { serial: d.serial }).then((p) => call("reveal", { path: p })), () => "Recording saved in Captures");
    else act(() => call("record_start", { serial: d.serial }));
  }
  else if (b.id === "setup") act(() => call("setup_phone", { serial: d?.serial }), () => "Phone is set up");
});

document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  if (menuOpen) { menuOpen = false; render(); }
  else call("hide_panel");
});

let lastJson = "";
function apply(s: AppState) {
  // Nothing new: keep the DOM as it is, so a click that is under way isn't lost to a redraw.
  const json = JSON.stringify(s);
  if (json === lastJson) return;
  lastJson = json;
  S = s;
  render();
}

listen<AppState>("state", (e) => apply(e.payload));
listen("panel-shown", () => call<AppState>("get_state").then(apply));
call<AppState>("get_state").then(apply);

// Keep the tape and the "ago" times moving.
setInterval(() => {
  if (!S) return;
  const st = document.getElementById("strip");
  const d = active();
  if (st) st.innerHTML = strip(S.recent, d?.buffered ?? 60);
  document.querySelectorAll<HTMLElement>("[data-t]").forEach((el) => { el.textContent = ago(Number(el.dataset.t)); });
  document.querySelectorAll<HTMLElement>("[data-since]").forEach((el) => { el.textContent = mmss(Date.now() - Number(el.dataset.since)); });
}, 1000);
