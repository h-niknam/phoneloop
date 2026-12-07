// The main window: a sidebar (phones, saved bugs, tools), the centre (the phone's screen, a bug, pairing,
// test conditions, Connect AI) and the live activity log on the right. Resizable and movable.
import { AppState, Device, Ev, ago, call, esc, icon, isMac, listen, mmss, saveKeys, sourceIcon, toast } from "./api";
import { focusMirror, mountMirror } from "./mirror-view";
import { mountBug } from "./bug-view";

type View =
  | { kind: "phone" }
  | { kind: "bug"; id: string }
  | { kind: "bugs" }
  | { kind: "pair" }
  | { kind: "conditions" }
  | { kind: "ai" };

const TOGGLES: [keyof Device["toggles"], string, string, string][] = [
  ["dark", "Dark mode", "moon", "The whole phone in dark theme"],
  ["font", "Big font", "textSize", "Largest system font size"],
  ["taps", "Show taps", "finger", "A dot wherever the screen is touched"],
  ["awake", "Stay awake", "eye", "Screen stays on while connected"],
  ["no_anim", "No animations", "bolt", "Turns system animations off"],
  ["bounds", "Layout bounds", "grid", "Outlines every view on screen"],
];
const PORTS = [8081, 3000, 5173, 8080, 4200];
const SIDEBAR_BUGS = 6;

const app = document.getElementById("app")!;
let S: AppState | null = null;
let view: View = viewFromUrl();
let showActivity = localStorage.getItem("main.activity") !== "0";
let showCode = false;
let events: Ev[] = [];
let eventsFor = "";
let mounted: { key: string; dispose: () => void } | null = null;
let lastJson = "";
let lastPage = "";

function viewFromUrl(): View {
  const q = new URLSearchParams(location.search);
  return toView(q.get("view") ?? "phone", q.get("arg"));
}

function toView(kind: string, arg?: string | null): View {
  if (kind === "bug" && arg) return { kind: "bug", id: arg };
  if (kind === "bugs" || kind === "pair" || kind === "conditions" || kind === "ai") return { kind };
  return { kind: "phone" };
}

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

// ------------------------------------------------------------------ shell
app.innerHTML = `
  <header class="tb ${isMac ? "mac" : ""}" data-tauri-drag-region>
    <div class="chip" id="chip"></div>
    <div class="rec" id="rec"></div>
    <div class="grow" data-tauri-drag-region></div>
    <button class="btn ghost tl" id="shot" title="Screenshot, copied so you can paste it">${icon("camera")}<span>Screenshot</span></button>
    <button class="btn ghost tl" id="gif" title="GIF of the last 10 seconds">${icon("gif")}<span>GIF</span></button>
    <button class="btn ghost tl" id="record" title="Record the phone's screen as a video"></button>
    <span class="tsep"></span>
    <button class="btn ghost tl" id="acttoggle" title="Show or hide the activity log">${icon("list")}<span>Activity</span></button>
    <button class="btn save" id="save" title="Save the last minute as a bug">${icon("bug")} Save bug <span class="kbd">${saveKeys}</span></button>
  </header>
  <nav class="sb scroll" id="sb" aria-label="PhoneLoop"></nav>
  <main class="center" id="center"></main>
  <aside class="act" id="act" aria-label="Activity">
    <div class="act-head"><span>Activity</span><span class="faint" id="actwho"></span></div>
    <div class="rows scroll" id="rows"></div>
  </aside>`;
const center = document.getElementById("center")!;

// ------------------------------------------------------------------ render
function render() {
  if (!S) return;
  const d = active();
  const online = !!d && d.status === "online";
  app.classList.toggle("noact", !showActivity || view.kind !== "phone" || !online);
  document.getElementById("acttoggle")!.classList.toggle("on", showActivity);

  // Toolbar: which phone, and the replay.
  document.getElementById("chip")!.innerHTML = d
    ? `<span class="dot ${online ? "on" : ""}"></span><span class="name">${esc(d.name)}</span><span class="faint">${esc(meta(d))}</span>`
    : `<span class="dot"></span><span class="name">No phone</span>`;
  document.getElementById("rec")!.innerHTML = online
    ? `<span class="dot ${d!.recording ? "rec" : ""}"></span><span>${d!.recording ? `Last minute · <span class="num">${Math.min(d!.buffered, 60)} s</span> held` : "Starting the replay…"}</span>`
    : "";
  for (const id of ["shot", "gif", "record", "save"]) (document.getElementById(id) as HTMLButtonElement).disabled = !online;
  const recBtn = document.getElementById("record")!;
  const since = online ? d!.clip_since : null;
  recBtn.classList.toggle("recording", !!since);
  recBtn.innerHTML = since
    ? `${icon("stop")}<span>Stop <span class="num" data-since="${since}">${mmss(Date.now() - since)}</span></span>`
    : `${icon("record")}<span>Record video</span>`;

  renderSidebar(d);
  renderCenter(d);
  renderActivity(d);
}

function renderSidebar(d: Device | undefined) {
  const s = S!;
  const sel = (on: boolean) => (on ? "on" : "");
  const phones = s.devices
    .filter((x) => x.status === "online" || x.status === "unauthorized")
    .map((x) => `<button class="si ${sel(view.kind === "phone" && x.serial === d?.serial)}" data-phone="${esc(x.serial)}">
        <span class="dot ${x.status === "online" ? "on" : ""}"></span>
        <span class="col"><span class="txt">${esc(x.name)}</span><span class="sub">${x.status === "online" ? esc(meta(x)) : "Waiting for Allow"}</span></span></button>`)
    .join("");
  const bugs = s.bugs.slice(0, SIDEBAR_BUGS)
    .map((b) => `<button class="si ${sel(view.kind === "bug" && view.id === b.id)}" data-bug="${esc(b.id)}" title="${esc(b.title)}">
        ${sourceIcon(b.crash ? "crash" : "computer")}<span class="col"><span class="txt">${esc(b.title.replace(/^Crash: /, ""))}</span><span class="sub">${ago(b.created)} ago · ${esc(b.device)}</span></span></button>`)
    .join("");
  const ai = s.ai;
  const aiNames = [ai.claude && "Claude Code", ai.cursor && "Cursor", ai.codex && "Codex"].filter(Boolean) as string[];
  document.getElementById("sb")!.innerHTML = `
    <div class="sh">Phones</div>
    ${phones}
    <button class="si add ${sel(view.kind === "pair")}" data-view="pair">${icon("plus")}<span class="txt">Add phone</span></button>
    <div class="sh">Saved bugs${s.bugs.length ? ` <span class="faint">${s.bugs.length}</span>` : ""}</div>
    ${bugs || `<div class="sb-empty">Crashes are saved here by themselves. Press ${saveKeys} to save any minute.</div>`}
    ${s.bugs.length > SIDEBAR_BUGS ? `<button class="si more ${sel(view.kind === "bugs")}" data-view="bugs"><span class="txt">All bugs</span></button>` : ""}
    <div class="sh">Tools</div>
    <button class="si ${sel(view.kind === "conditions")}" data-view="conditions">${icon("grid")}<span class="txt">Test conditions</span></button>
    <button class="si ${sel(view.kind === "ai")}" data-view="ai">${icon("sparkles")}<span class="txt">Connect AI</span>${aiNames.length ? `<span class="ok">${icon("check")}</span>` : ""}</button>
    <div class="sb-foot">${aiNames.length ? `${icon("sparkles")}<span><b>${esc(aiNames.join(", "))}</b> can use this phone</span>` : `${icon("sparkles")}<span>Your AI isn't connected yet</span>`}</div>`;
}

/** The centre swaps between live views (mirror, bug: mounted once) and plain HTML views (redrawn). */
function renderCenter(d: Device | undefined) {
  const online = !!d && d.status === "online";
  let key = view.kind as string;
  if (view.kind === "phone") key = online ? `phone:${d!.serial}` : d?.status === "unauthorized" ? "unauth" : "connect";
  if (view.kind === "bug") key = `bug:${view.id}`;

  if (mounted?.key !== key) {
    const wasPairing = mounted && (mounted.key === "connect" || mounted.key === "pair");
    const isPairing = key === "connect" || key === "pair";
    // A phone came in another way (USB, or paired elsewhere): stop advertising the QR code.
    if (wasPairing && !isPairing && S!.pairing && S!.pairing.stage !== "done") call("pair_cancel");
    mounted?.dispose();
    lastPage = "";
    mounted = null;
    center.innerHTML = "";
    if (key.startsWith("phone:")) {
      center.innerHTML = `<div class="phoneview"><div class="banner-slot"></div><div class="mirrorbox"></div></div>`;
      const box = center.querySelector<HTMLElement>(".mirrorbox")!;
      mounted = { key, dispose: mountMirror(box, d!.serial) };
    } else if (view.kind === "bug") {
      const id = view.id;
      mounted = { key, dispose: mountBug(center, id, { onDeleted: () => { toast("Moved to the Trash"); go({ kind: "phone" }); } }) };
    } else {
      mounted = { key, dispose: () => { center.innerHTML = ""; } };
    }
    if (key === "connect" || key === "pair") { showCode = false; if (!S!.pairing || ["done", "failed"].includes(S!.pairing.stage)) call("pair_qr"); }
  }

  if (key.startsWith("phone:")) {
    center.querySelector(".banner-slot")!.innerHTML = setupBanner(d!);
    return;
  }
  if (key.startsWith("bug:")) return;
  // Don't redraw under the user's typing; refresh only the pairing status line.
  if (document.activeElement instanceof HTMLInputElement && center.contains(document.activeElement)) {
    const st = center.querySelector(".pstage");
    if (st && S!.pairing) { st.className = `pstage ${S!.pairing.stage}`; st.textContent = S!.pairing.message; }
    return;
  }
  const html = pageHtml(key, d);
  if (html === lastPage) return; // same content: keep the DOM (hover, scroll, a click under way)
  lastPage = html;
  const top = center.querySelector(".page")?.scrollTop ?? 0;
  center.innerHTML = `<div class="page scroll">${html}</div>`;
  center.querySelector(".page")!.scrollTop = top;
}

function setupBanner(d: Device): string {
  if (d.companion === "ready") return "";
  if (d.companion === "setting_up") return `<div class="banner">Setting up the phone…</div>`;
  return `<div class="banner"><span><b>Finish setup:</b> every tap in the activity log, crash details and one-tap Wi-Fi.</span><button class="btn primary" id="setup">Set up phone</button></div>`;
}

function pageHtml(key: string, d: Device | undefined): string {
  const s = S!;
  if (key === "unauth") {
    return `<section class="hero">${icon("phone", "ic big")}<h1>Allow this computer on the phone</h1><p>Tap <b>Allow</b> on the phone's “Allow USB debugging?” prompt.</p></section>`;
  }
  if (key === "connect" || key === "pair") {
    return `<section class="hero">
      <h1>${key === "pair" && d ? "Add a phone" : "Connect a phone"}</h1>
      <p>Same Wi-Fi as this computer. Or plug in a USB cable: it shows up by itself.</p>
      ${pairBody()}
    </section>`;
  }
  if (key === "bugs") {
    return `<h1>Saved bugs</h1><div class="list">${s.bugs.map((b) => `
      <button class="lrow" data-bug="${esc(b.id)}">${sourceIcon(b.crash ? "crash" : "computer")}<span class="col"><span class="txt">${esc(b.title)}</span><span class="sub">${esc(b.device)} · ${ago(b.created)} ago${b.auto ? " · saved on crash" : ""}</span></span></button>`).join("") || `<p class="faint">No bugs yet.</p>`}</div>`;
  }
  if (key === "conditions") {
    if (!d || d.status !== "online") return `<h1>Test conditions</h1><p class="faint">Connect a phone first.</p>`;
    const rev = d.toggles.reverse;
    return `<h1>Test conditions</h1><p class="lead">Check a screen the way your users see it. Applies to ${esc(d.name)} right away.</p>
      <div class="tiles">${TOGGLES.map(([k, label, ic, help]) => `<button class="tile2 ${d.toggles[k] ? "on" : ""}" data-toggle="${k}" aria-pressed="${!!d.toggles[k]}">${icon(ic)}<span class="col"><span class="txt">${label}</span><span class="sub">${help}</span></span></button>`).join("")}</div>
      <h2>Phone localhost → this computer</h2><p class="lead">The phone's <b>localhost:port</b> reaches this computer's: Metro, Expo, Vite or a local API.</p>
      <div class="ports">${PORTS.concat(rev.filter((p) => !PORTS.includes(p))).map((p) => `<button class="port ${rev.includes(p) ? "on" : ""}" data-port="${p}"><span class="num">:${p}</span><span>${rev.includes(p) ? "On" : "Off"}</span></button>`).join("")}
        <form class="portform" id="portform"><input id="portin" placeholder="Other port" inputmode="numeric" /><button class="btn" type="submit">Add</button></form></div>`;
  }
  if (key === "ai") {
    const ai = s.ai;
    const row = (id: string, name: string, on: boolean) => `<div class="lrow static"><span class="col"><span class="txt">${name}</span></span>${on ? `<span class="okline">${icon("check")} Connected</span>` : `<button class="btn" data-connect="${id}">Connect</button>`}</div>`;
    const last = ai.last_call && ai.last_call_t ? `<p class="lead">Last thing your AI did: <b>${esc(ai.last_call)}</b>, ${ago(ai.last_call_t)} ago.</p>` : "";
    return `<h1>Connect AI</h1><p class="lead">Your AI tool gets the phone: read the screen, tap, type, logs, saved bugs, install builds, and replay a bug to check a fix.</p>
      <div class="list">${row("claude", "Claude Code", ai.claude)}${row("cursor", "Cursor", ai.cursor)}${row("codex", "Codex", ai.codex)}</div>
      <h2>Other tools</h2><p class="lead">Add this MCP server (Streamable HTTP, this computer only).</p>
      <div class="urlbox"><code>${esc(ai.url)}</code><button class="btn ghost icon" id="copyurl" aria-label="Copy">${icon("copy")}</button></div>${last}`;
  }
  return "";
}

function pairBody(): string {
  const p = S!.pairing;
  const stage = p?.stage ?? "waiting";
  if (showCode) {
    return `<form class="codeform" id="codeform">
        <input id="addr" placeholder="192.168.1.24:37099" aria-label="IP address and port" spellcheck="false" />
        <input id="code" placeholder="123456" aria-label="Pairing code" inputmode="numeric" maxlength="6" />
        <button class="btn primary" type="submit">Pair</button></form>
      <p class="faint small">On the phone: Wireless debugging › Pair device with pairing code</p>
      <div class="pstage ${stage}">${p && stage !== "waiting" ? esc(p.message) : ""}</div>
      <button class="link" id="togglecode">Scan a QR code instead</button>`;
  }
  const qr = p?.qr_svg ? p.qr_svg.replace(/<\?xml[^>]*>/, "") : `<div class="wait">Making a code…</div>`;
  return `<div class="qr">${stage === "waiting" ? qr : `<div class="wait">${icon(stage === "done" ? "check" : "phone")}</div>`}</div>
    <div class="path">On the phone: <b>Settings</b> › <b>Developer options</b> › <b>Wireless debugging</b> › <b>Pair device with QR code</b></div>
    <div class="pstage ${stage}">${stage !== "waiting" && p ? esc(p.message) : ""}</div>
    ${stage === "failed" ? `<button class="btn" id="newqr">New code</button>` : ""}
    <button class="link" id="togglecode">Use a pairing code instead</button>`;
}

// ---------------------------------------------------------------- activity
async function renderActivity(d: Device | undefined) {
  const serial = d && d.status === "online" ? d.serial : "";
  document.getElementById("actwho")!.textContent = serial ? d!.name : "";
  if (serial !== eventsFor) {
    eventsFor = serial;
    events = [];
    drawRows();
    if (serial) {
      try { const r = await call<Ev[]>("recent", { serial }); if (eventsFor === serial) { events = r; drawRows(); } } catch {}
    }
  }
}

/** "POST /api/order  500  2s": the call, its result (green or red) and when. Full URL and time on hover. */
function netRow(e: Ev): string {
  const d = e.data ?? {};
  const ok = !!d.ok;
  const result = d.status ?? "failed";
  const took = d.ms != null ? (d.ms >= 1000 ? `${(d.ms / 1000).toFixed(1)} s` : `${d.ms} ms`) : "";
  const tip = [d.method, d.url, d.status ?? d.error, took].filter(Boolean).join(" · ");
  return `<div class="row net ${ok ? "" : "bad"}" title="${esc(tip)}">${sourceIcon("net")}<span class="txt"><span class="m">${esc(d.method || "Call")}</span> ${esc(d.path ?? e.text)}</span><span class="code num ${ok ? "ok" : "bad"}">${esc(String(result))}</span><span class="t num">${ago(e.t)}</span></div>`;
}

function drawRows() {
  const el = document.getElementById("rows")!;
  const list = events.slice(-200).reverse();
  el.innerHTML = list.length
    ? list.map((e) => (e.kind === "http" ? netRow(e) : `<div class="row ${e.source === "crash" ? "crash" : e.source === "log" ? "log" : ""}" ${e.source === "crash" ? 'data-crash="1"' : ""}>${sourceIcon(e.source)}<span class="txt">${esc(e.text)}</span><span class="t num">${ago(e.t)}</span></div>`)).join("")
    : `<div class="act-empty">Use the phone. Every tap, typed text, screen, app error and crash shows up here, and who did it.</div>`;
}

listen<{ serial: string; event: Ev }>("timeline", (e) => {
  if (!eventsFor || e.payload.serial !== eventsFor) return;
  // The same id again is an update (typing folded into its step).
  const i = events.findIndex((x) => x.id === e.payload.event.id);
  if (i >= 0) events[i] = e.payload.event;
  else events.push(e.payload.event);
  if (events.length > 500) events = events.slice(-400);
  drawRows();
});
setInterval(() => eventsFor && drawRows(), 10000);
// The recording timer.
setInterval(() => document.querySelectorAll<HTMLElement>("[data-since]").forEach((el) => { el.textContent = mmss(Date.now() - Number(el.dataset.since)); }), 1000);

// ------------------------------------------------------------------ actions
function go(v: View) {
  view = v;
  render();
  if (v.kind === "phone") setTimeout(() => focusMirror(center), 0);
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
  const b = t.closest<HTMLElement>("button, [data-crash]");
  if (!b) {
    if (view.kind === "phone" && t.closest(".center")) focusMirror(center);
    return;
  }
  const d = active();
  if (b.dataset.phone) { call("set_active", { serial: b.dataset.phone }); go({ kind: "phone" }); return; }
  if (b.dataset.bug) { go({ kind: "bug", id: b.dataset.bug }); return; }
  if (b.dataset.view) { go(toView(b.dataset.view)); return; }
  if (b.dataset.crash && S!.bugs[0]) { go({ kind: "bug", id: S!.bugs[0].id }); return; }
  if (b.id === "save") act(() => call("save_minute", { serial: d?.serial }), (bug) => `Saved: ${bug.title}`);
  else if (b.id === "shot") act(() => call("screenshot", { serial: d?.serial }), () => "Screenshot copied. Paste it anywhere.");
  else if (b.id === "gif") act(() => call<string>("make_gif", { serial: d?.serial, seconds: 10 }).then((p) => call("reveal", { path: p })), () => "GIF of the last 10 s saved");
  else if (b.id === "record" && d) {
    if (d.clip_since) act(() => call<string>("record_stop", { serial: d.serial }).then((p) => call("reveal", { path: p })), () => "Recording saved in Captures");
    else act(() => call("record_start", { serial: d.serial }));
  }
  else if (b.id === "acttoggle") { showActivity = !showActivity; localStorage.setItem("main.activity", showActivity ? "1" : "0"); render(); }
  else if (b.id === "setup") act(() => call("setup_phone", { serial: d?.serial }), () => "Phone is set up");
  else if (b.id === "newqr") call("pair_qr");
  else if (b.id === "togglecode") { showCode = !showCode; if (!showCode) call("pair_qr"); renderCenter(d); }
  else if (b.id === "copyurl") act(() => call("copy_text", { text: S!.ai.url }), () => "Copied");
  else if (b.dataset.toggle && d) {
    const k = b.dataset.toggle as keyof Device["toggles"];
    const on = !d.toggles[k];
    b.classList.toggle("on", on);
    act(() => call("toggle", { serial: d.serial, name: k, on }));
  } else if (b.dataset.port && d) {
    const port = Number(b.dataset.port);
    act(() => call("reverse", { serial: d.serial, port, on: !d.toggles.reverse.includes(port) }));
  } else if (b.dataset.connect) act(() => call("connect_ai", { client: b.dataset.connect }), () => "Connected. Restart your AI tool to see PhoneLoop.");
  if (view.kind === "phone" && !b.closest(".sb")) focusMirror(center);
});

app.addEventListener("submit", (ev) => {
  ev.preventDefault();
  const f = ev.target as HTMLFormElement;
  if (f.id === "codeform") {
    const addr = (f.querySelector("#addr") as HTMLInputElement).value.trim();
    const code = (f.querySelector("#code") as HTMLInputElement).value.trim();
    if (!/^[\w.\-\[\]:]+:\d+$/.test(addr)) return toast("Enter the IP address and port shown on the phone");
    if (!/^\d{6}$/.test(code)) return toast("Enter the 6-digit code shown on the phone");
    (document.activeElement as HTMLElement)?.blur();
    call("pair_code", { addr, code });
  } else if (f.id === "portform") {
    const port = Number((f.querySelector("#portin") as HTMLInputElement).value);
    const d = active();
    if (!d || !(port > 0 && port < 65536)) return toast("Enter a port number");
    (document.activeElement as HTMLElement)?.blur();
    act(() => call("reverse", { serial: d.serial, port, on: true }));
  }
});

// ------------------------------------------------------------------ state
function apply(s: AppState) {
  const json = JSON.stringify(s);
  if (json === lastJson) return; // nothing new: keep the DOM, so a click under way isn't lost
  lastJson = json;
  S = s;
  if (view.kind === "pair" && s.pairing?.stage === "done") view = { kind: "phone" };
  render();
}

listen<AppState>("state", (e) => apply(e.payload));
listen<{ view: string; arg?: string }>("navigate", (e) => go(toView(e.payload.view, e.payload.arg)));
call<AppState>("get_state").then(apply);
