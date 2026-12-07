// Records the README demo: the real PhoneLoop main window (mirror, activity log with network calls, bug
// viewer) and the menu-bar popover against a live phone, as a GIF and an MP4. Needs `bun tauri dev` running
// (debug build: it serves the /dev bridge), the demo app (dev.phoneloop.demoshop) and the companion on the
// phone, and Google Chrome.
//
//   node demo/record.mjs [serial]        → demo/out/phoneloop-demo.gif + .mp4
//
// For a clean sidebar and log, run the app with PHONELOOP_HOME=<empty folder> (pass the same here) and
// PHONELOOP_ONLY=<serial>, so no one's own phone shows up.
import { chromium } from "playwright-core";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";

const serial = process.argv[2] ?? "emulator-5554";
const realPhone = !serial.startsWith("emulator-");
const here = path.dirname(new URL(import.meta.url).pathname);
const out = path.join(here, "out");
const home = process.env.PHONELOOP_HOME ?? path.join(os.homedir(), "PhoneLoop");
const [port, token] = readFileSync(path.join(home, ".dev-endpoint"), "utf8").trim().split(" ");
const DEMO_PKG = "dev.phoneloop.demoshop";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const adb = (...a) => execFileSync("adb", ["-s", serial, ...a], { encoding: "utf8" });

async function invoke(cmd, args = {}) {
  const r = await fetch(`http://localhost:1420/pl/dev/invoke/${cmd}?token=${token}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(args) });
  if (!r.ok) throw new Error(`${cmd}: ${await r.text()}`);
  return r.json();
}

async function mcp(name, args = {}) {
  const r = await fetch(`http://127.0.0.1:${port}/mcp`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ jsonrpc: "2.0", id: Date.now(), method: "tools/call", params: { name, arguments: args } }) });
  return (await r.json()).result;
}

// The companion's accessibility tree, read directly so the recording itself leaves no AI actions.
function tree() {
  const fport = adb("forward", "tcp:0", "localabstract:phoneloop").trim();
  return new Promise((resolve, reject) => {
    const s = net.connect(Number(fport), "127.0.0.1");
    let buf = "";
    let settled = false;
    const done = (v, e) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      s.destroy();
      try { adb("forward", "--remove", `tcp:${fport}`); } catch {}
      e ? reject(e) : resolve(v);
    };
    s.on("data", (d) => {
      buf += d;
      let i;
      while ((i = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, i); buf = buf.slice(i + 1);
        try { const v = JSON.parse(line); if (v.type === "tree") return done(v); if (v.type === "error") return done(null, new Error(v.message)); } catch {}
      }
    });
    s.on("error", (e) => done(null, e));
    s.write('{"cmd":"tree"}\n');
    const timer = setTimeout(() => done(null, new Error("tree timeout")), 5000);
  });
}

async function findNode(label, { editable = false, timeout = 8000 } = {}) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    try {
      const t = await tree();
      const hits = t.nodes.filter((n) => (!editable || n.edit) && [n.text, n.desc, n.id].some((v) => v && v.toLowerCase() === label.toLowerCase()));
      const n = hits.find((n) => n.click || n.edit) ?? hits[0];
      if (n) return { n, w: t.w, h: t.h };
    } catch {}
    await sleep(300);
  }
  throw new Error(`not on screen: ${label}`);
}

let page, app;

/** Android's own screenshot mode: a fixed clock, full Wi-Fi and battery, and no notification icons;
 *  plus Do Not Disturb, so nothing pops up mid-recording. Put back the way it was at the end. */
let before = null;
function cleanStatusBar(on) {
  const demo = (...a) => adb("shell", "am", "broadcast", "-a", "com.android.systemui.demo", "-e", "command", ...a);
  try {
    if (on) {
      before = {
        demoAllowed: adb("shell", "settings", "get", "global", "sysui_demo_allowed").trim(),
        dndWasOn: adb("shell", "settings", "get", "global", "zen_mode").trim() !== "0",
      };
      adb("shell", "settings", "put", "global", "sysui_demo_allowed", "1");
      demo("enter");
      demo("clock", "-e", "hhmm", "0941");
      demo("notifications", "-e", "visible", "false");
      demo("battery", "-e", "level", "100", "-e", "plugged", "false");
      demo("network", "-e", "wifi", "show", "-e", "level", "4");
      demo("network", "-e", "mobile", "hide");
      if (!before.dndWasOn) adb("shell", "cmd", "notification", "set_dnd", "priority");
    } else if (before) {
      demo("exit");
      adb("shell", "settings", "put", "global", "sysui_demo_allowed", before.demoAllowed === "1" ? "1" : "0");
      if (!before.dndWasOn) adb("shell", "cmd", "notification", "set_dnd", "off");
      before = null;
    }
  } catch (e) {
    console.warn("status bar:", e.message);
  }
}

async function cursorTo(x, y) {
  await page.evaluate(([x, y]) => window.demo.move(x, y), [x, y]);
  await sleep(600);
}

async function clickAt(x, y) {
  await cursorTo(x, y);
  await page.evaluate(([x, y]) => window.demo.ripple(x, y), [x, y]);
  await page.mouse.click(x, y);
}

/** Clicks an element of the main window, like a person would. */
async function clickEl(loc, dx = 0.5) {
  await loc.waitFor({ state: "visible", timeout: 8000 });
  const b = await loc.boundingBox();
  await clickAt(b.x + b.width * dx, b.y + b.height / 2);
}

/** Points at an element without clicking it. */
async function pointAt(loc, dx = 0.5) {
  const b = await loc.boundingBox();
  if (b) await cursorTo(b.x + b.width * dx, b.y + b.height / 2);
}

/** Clicks a phone element (by text, hint or id) through the mirror, like a person would. */
async function tapPhone(label, opts) {
  const { n, w, h } = await findNode(label, opts);
  const box = await app.locator(".mirrorbox canvas.screen").boundingBox();
  const [l, t, r, b] = n.bounds;
  await clickAt(box.x + (((l + r) / 2) / w) * box.width, box.y + (((t + b) / 2) / h) * box.height);
}

const caption = (title, sub = "") => page.evaluate(([a, b]) => window.demo.caption(a, b), [title, sub]);
const type = (text) => page.keyboard.type(text, { delay: 75 });

async function main() {
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });

  // A clean start: demo app closed, phone on the home screen, touches shown on screen. On a real phone
  // the demo app opens right away instead, on top of PhoneLoop's own phone app: when the crashing demo
  // app closes, that plain screen shows, so its owner's home screen (icons, wallpaper) is never filmed.
  adb("shell", "am", "force-stop", DEMO_PKG);
  try { adb("shell", "am", "broadcast", "-a", "android.intent.action.CLOSE_SYSTEM_DIALOGS"); } catch {}
  adb("shell", "input", "keyevent", "KEYCODE_HOME");
  if (realPhone) {
    const open = (pkg) => {
      const comp = adb("shell", "cmd", "package", "resolve-activity", "--brief", "-c", "android.intent.category.LAUNCHER", pkg).trim().split("\n").at(-1);
      adb("shell", "am", "start", "-n", comp);
    };
    open("dev.phoneloop.companion");
    await sleep(800);
    open(DEMO_PKG);
  }
  await sleep(1500);
  cleanStatusBar(true);
  // Only the demo phone, and it is the one the window shows.
  const state = await invoke("get_state");
  const others = state.devices.filter((d) => d.serial !== serial && d.status === "online");
  if (others.length) console.warn(`other phones are connected (${others.map((d) => d.name).join(", ")}); run the app with PHONELOOP_ONLY=${serial}`);
  await invoke("set_active", { serial });
  const tapsWereOn = state.devices.find((d) => d.serial === serial)?.toggles.taps;
  if (!tapsWereOn) await invoke("toggle", { serial, name: "taps", on: true });
  // The saved bug's video is the minute before the crash: wait until that whole minute has the clean status bar.
  console.log("Waiting a minute so the replay holds only the clean status bar…");
  await sleep(62000);
  const bugsBefore = new Set((await invoke("get_state")).bugs.map((b) => b.id));

  const browser = await chromium.launch({ channel: "chrome", headless: true });
  const W = 1280, H = 880;
  const context = await browser.newContext({ viewport: { width: W, height: H } });
  page = await context.newPage();
  // It opens on "Add a phone": pairing over Wi-Fi is the first thing to show.
  await page.goto(`http://localhost:1420/demo/demo.html?pltoken=${token}&plport=${port}&serial=${serial}&view=pair`);
  app = page.frameLocator("#mainf");
  await app.locator(".qr svg").waitFor({ timeout: 15000 });
  await sleep(800);

  // Chrome's screencast sends a JPEG on every repaint; system ffmpeg turns them into the GIF/MP4.
  const framesDir = path.join(out, "frames");
  mkdirSync(framesDir);
  const frames = [];
  const cdp = await context.newCDPSession(page);
  cdp.on("Page.screencastFrame", (f) => {
    const file = path.join(framesDir, `${String(frames.length).padStart(6, "0")}.jpg`);
    writeFileSync(file, Buffer.from(f.data, "base64"));
    frames.push({ file, t: f.metadata.timestamp });
    cdp.send("Page.screencastFrameAck", { sessionId: f.sessionId }).catch(() => {});
  });
  await cdp.send("Page.startScreencast", { format: "jpeg", quality: 90, maxWidth: W, maxHeight: H });

  try {
    await caption("Connect your phone over Wi-Fi", "Scan one QR code. No cable, no Android Studio.");
    await sleep(1600);
    await pointAt(app.locator(".qr"), 0.5);
    await sleep(2400);

    await clickEl(app.locator(`.sb [data-phone="${serial}"]`), 0.4);
    await app.locator(".mirrorbox canvas.screen").waitFor({ state: "attached", timeout: 15000 });
    await app.locator(".mirrorbox .overlay").waitFor({ state: "hidden", timeout: 15000 });
    await caption("Use your phone right from your Mac", "Live mirror over Wi-Fi. Click, type and paste.");
    await sleep(1400);
    if (!realPhone) {
      await tapPhone("Demo Shop");
      await sleep(1800);
    }
    await tapPhone("Email", { editable: true });
    await sleep(500);
    await type("sara@example.com");
    await sleep(500);
    await tapPhone("Password", { editable: true });
    await sleep(400);
    await type("demo1234");
    await sleep(900);

    await caption("See every tap, screen and API call", "Network calls come straight from your app's debug log");
    await tapPhone("Sign in");
    await sleep(1200);
    await pointAt(app.locator(".row.net").first(), 0.3).catch(() => {});
    await sleep(2000);
    await tapPhone("Promo code", { editable: true });
    await sleep(400);
    await type("SAVE10");
    await sleep(700);
    await tapPhone("Apply");
    await sleep(700);
    await pointAt(app.locator(".row.net", { hasText: "/cart/promo" }).first(), 0.3).catch(() => {});

    await caption("Never lose the steps to a bug", "The last minute is always recorded. Crashes save themselves.");
    let bug;
    for (let i = 0; i < 40 && !bug; i++) {
      await sleep(250);
      bug = (await invoke("get_state")).bugs.find((b) => !bugsBefore.has(b.id));
    }
    if (!bug) throw new Error("no bug was saved");
    await sleep(1800);
    await clickEl(app.locator(`.sb [data-bug="${bug.id}"]`), 0.4);
    await app.locator(".bv .step").first().waitFor({ timeout: 8000 });

    await caption("Steps to reproduce, written for you", "Video, steps, API calls and the crash, in one bug");
    await sleep(3000);
    await caption("Jump to any moment", "Click a step and the video goes right there");
    await clickEl(app.locator(".bv .step", { hasText: "/cart/promo" }).first(), 0.3);
    await sleep(2400);
    await clickEl(app.locator(".bv .step", { hasText: 'Clicked "Apply"' }).first(), 0.3);
    await sleep(2000);
    await clickEl(app.locator(".bv [data-stack]"));
    await sleep(2200);

    await caption("Hand the bug to your AI", "Claude Code, Cursor and Codex read it and replay it over MCP");
    await clickEl(app.locator(`.sb [data-phone="${serial}"]`), 0.4);
    await app.locator(".mirrorbox canvas.screen").waitFor({ timeout: 8000 });
    await sleep(800);
    await pointAt(app.locator("#rows"), 0.5);
    await mcp("replay_bug", { id: bug.id, inputs: { Password: "demo1234" } });
    await sleep(1200);
    await caption("It checks its own fix", "Replays the bug. Still crashing? It keeps going.");
    await sleep(2800);

    await caption("Always one click away", "Save the last minute, a screenshot, a GIF or a video from the menu bar");
    const [tx, ty] = await page.evaluate(() => window.demo.trayAt());
    await clickAt(tx, ty);
    await page.evaluate(() => window.demo.showPanel());
    await sleep(3800);
    await page.evaluate(() => window.demo.hidePanel());
    await sleep(500);

    await page.evaluate(() => window.demo.endCard("PhoneLoop", "Catch the bug. Fix it. Check it."));
    await sleep(3400);
  } finally {
    await cdp.send("Page.stopScreencast").catch(() => {});
    if (!tapsWereOn) await invoke("toggle", { serial, name: "taps", on: false }).catch(() => {});
    cleanStatusBar(false);
    if (realPhone) try { adb("shell", "input", "keyevent", "KEYCODE_HOME"); } catch {}
    await context.close();
    await browser.close();
  }

  // Each frame lasts until the next one (screencast frames come only when something changed).
  const list = frames.map((f, i) => `file '${f.file}'\nduration ${Math.max(0.001, ((frames[i + 1]?.t ?? f.t + 1) - f.t)).toFixed(4)}`).join("\n");
  const listFile = path.join(out, "frames.txt");
  writeFileSync(listFile, `${list}\nfile '${frames.at(-1).file}'\n`);
  const gif = path.join(out, "phoneloop-demo.gif");
  const mp4 = path.join(out, "phoneloop-demo.mp4");
  const input = ["-y", "-loglevel", "error", "-f", "concat", "-safe", "0", "-i", listFile];
  // The story runs at a pace a person can follow live; the saved videos play it twice as fast.
  const fast = "setpts=PTS/2";
  execFileSync("ffmpeg", [...input, "-vf", `${fast},fps=30,format=yuv420p`, "-c:v", "libx264", "-crf", "20", "-preset", "slow", "-movflags", "+faststart", mp4]);
  execFileSync("ffmpeg", [...input, "-vf",
    `${fast},fps=15,scale=1000:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=160:stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle`, gif]);
  rmSync(framesDir, { recursive: true });
  rmSync(listFile);
  console.log(`saved ${gif}\nsaved ${mp4}`);
}

main().catch((e) => { console.error(e); cleanStatusBar(false); process.exit(1); });
