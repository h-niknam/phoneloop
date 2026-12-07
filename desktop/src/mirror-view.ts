// The live phone screen: H.264 over a WebSocket into WebCodecs, plus touch, keys, text and paste back.
// Mounted into the main window's centre (or the standalone mirror page); returns a function that tears
// it down (socket, decoder, listeners).
import { call, endpoints, icon, inApp, toast } from "./api";

export interface MirrorOpts {
  /** The phone's name and screen size, when the stream says it. */
  onInfo?: (name: string, w: number, h: number) => void;
}

export function mountMirror(root: HTMLElement, serial: string, opts: MirrorOpts = {}): () => void {
  root.innerHTML = `
    <div class="mv">
      <div class="stage">
        <canvas class="screen" width="360" height="780"></canvas>
        <div class="overlay"><div class="box">${icon("phone")}<span class="ovtext">Connecting…</span></div></div>
        <textarea class="kb" autocapitalize="off" autocomplete="off" spellcheck="false" aria-label="Type on the phone"></textarea>
        <div class="hint">Click to tap · scroll to swipe · type or paste · right-click is Back</div>
      </div>
      <nav class="navkeys" aria-label="Phone buttons">
        <button class="btn ghost icon" data-key="4" title="Back" aria-label="Back">${icon("back")}</button>
        <button class="btn ghost icon" data-key="3" title="Home" aria-label="Home">${icon("home")}</button>
        <button class="btn ghost icon" data-key="187" title="Recent apps" aria-label="Recent apps">${icon("square")}</button>
        <button class="btn ghost icon rot" data-rotate title="Rotate" aria-label="Rotate">${icon("rotate")}</button>
      </nav>
    </div>`;

  const q = <T extends Element>(s: string) => root.querySelector(s) as T;
  const canvas = q<HTMLCanvasElement>("canvas.screen");
  const ctx = canvas.getContext("2d")!;
  const overlay = q<HTMLElement>(".overlay");
  const kb = q<HTMLTextAreaElement>(".kb");
  let ws: WebSocket | null = null;
  let decoder: VideoDecoder | null = null;
  let codec = "";
  let needKey = true;
  let disposed = false;
  let retry = 0;

  const setOverlay = (text: string | null) => {
    overlay.style.display = text ? "grid" : "none";
    if (text) q<HTMLElement>(".ovtext").textContent = text;
  };
  const send = (o: object) => { if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(o)); };

  let reported = false;
  const report = (msg: string) => { if (inApp) call("ui_log", { msg: `mirror ${serial}: ${msg}` }).catch(() => {}); };

  function makeDecoder() {
    if (decoder && decoder.state !== "closed") decoder.close();
    decoder = new VideoDecoder({
      output: (frame) => {
        ctx.drawImage(frame, 0, 0, canvas.width, canvas.height);
        frame.close();
        setOverlay(null);
        if (!reported) { reported = true; report(`video decoding (${codec}, ${canvas.width}x${canvas.height})`); }
      },
      error: (e) => {
        report(`decoder error: ${e}`);
        needKey = true;
        if (!disposed) setTimeout(() => codec && !disposed && makeDecoder(), 50);
      },
    });
    decoder.configure({ codec, optimizeForLatency: true, hardwareAcceleration: "prefer-hardware" });
    needKey = true;
  }

  async function connect() {
    if (disposed) return;
    if (typeof VideoDecoder === "undefined") {
      setOverlay("This system can't decode video here (WebCodecs missing).");
      return;
    }
    const ep = await endpoints();
    if (disposed) return;
    ws = new WebSocket(`ws://127.0.0.1:${ep.port}/ws/video/${encodeURIComponent(serial)}?token=${ep.token}`);
    ws.binaryType = "arraybuffer";
    ws.onmessage = (m) => {
      if (typeof m.data === "string") {
        const msg = JSON.parse(m.data);
        if (msg.type === "info") {
          opts.onInfo?.(msg.name, msg.width, msg.height);
          if (canvas.width !== msg.width || canvas.height !== msg.height || codec !== msg.codec) {
            canvas.width = msg.width;
            canvas.height = msg.height;
            codec = msg.codec;
            makeDecoder();
          }
        } else if (msg.type === "waiting") setOverlay("Starting the phone's video…");
        else if (msg.type === "ended") setOverlay("The phone disconnected.");
        else if (msg.type === "error") setOverlay(msg.message);
        return;
      }
      retry = 0;
      const buf = new Uint8Array(m.data as ArrayBuffer);
      const key = (buf[0] & 1) === 1;
      const config = (buf[0] & 2) === 2;
      const pts = Number(new DataView(m.data as ArrayBuffer).getBigUint64(1));
      // Keyframes already carry SPS/PPS, so config packets are only a hint (the size comes in "info").
      if (config || !decoder || decoder.state !== "configured") return;
      if (needKey && !key) return;
      if (!key && decoder.decodeQueueSize > 8) { needKey = true; return; } // behind: wait for a keyframe
      try {
        decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp: pts, data: buf.subarray(9) }));
        needKey = false;
      } catch {
        needKey = true;
      }
    };
    ws.onclose = () => {
      if (disposed) return;
      setOverlay("Reconnecting…");
      retry++;
      setTimeout(connect, Math.min(1500 * retry, 6000));
    };
  }

  // ------------------------------------------------------------------ input
  const point = (e: PointerEvent | WheelEvent) => {
    const r = canvas.getBoundingClientRect();
    const x = Math.round(((e.clientX - r.left) / r.width) * canvas.width);
    const y = Math.round(((e.clientY - r.top) / r.height) * canvas.height);
    return { x: Math.max(0, Math.min(canvas.width - 1, x)), y: Math.max(0, Math.min(canvas.height - 1, y)), w: canvas.width, h: canvas.height };
  };
  const key = (code: number, meta = 0) => {
    send({ t: "key", code, a: "down", meta });
    send({ t: "key", code, a: "up", meta });
  };

  let down = false;
  let moveQueued: PointerEvent | null = null;
  canvas.addEventListener("pointerdown", (e) => {
    if (e.button === 2) { send({ t: "back" }); return; }
    if (e.button === 1) { key(3); return; }
    down = true;
    canvas.setPointerCapture(e.pointerId);
    send({ t: "touch", a: "down", ...point(e) });
  });
  canvas.addEventListener("pointermove", (e) => {
    if (!down) return;
    if (!moveQueued) requestAnimationFrame(() => { if (moveQueued && down) send({ t: "touch", a: "move", ...point(moveQueued) }); moveQueued = null; });
    moveQueued = e;
  });
  const up = (e: PointerEvent) => {
    if (!down) return;
    down = false;
    send({ t: "touch", a: "up", ...point(e) });
    kb.focus({ preventScroll: true });
  };
  canvas.addEventListener("pointerup", up);
  canvas.addEventListener("pointercancel", up);
  canvas.addEventListener("contextmenu", (e) => e.preventDefault());
  canvas.addEventListener("wheel", (e) => {
    e.preventDefault();
    const clamp = (v: number) => Math.max(-1, Math.min(1, v));
    send({ t: "scroll", ...point(e), dx: clamp(-e.deltaX / 60), dy: clamp(-e.deltaY / 60) });
  }, { passive: false });

  const KEYS: Record<string, number> = { Backspace: 67, Enter: 66, Tab: 61, Escape: 111, ArrowLeft: 21, ArrowRight: 22, ArrowUp: 19, ArrowDown: 20, Delete: 112, Home: 122, End: 123 };
  kb.addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "v") return; // the paste event handles it
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "a") { e.preventDefault(); key(29, 0x1000); return; }
    if (e.metaKey || e.ctrlKey) return; // app shortcuts (⌘⇧B and the like)
    const code = KEYS[e.key];
    if (code !== undefined && !e.isComposing) { e.preventDefault(); key(code); }
  });
  const flushText = () => { const text = kb.value; kb.value = ""; if (text) send({ t: "text", s: text }); };
  kb.addEventListener("input", (e) => { if (!(e as InputEvent).isComposing) flushText(); });
  kb.addEventListener("compositionend", flushText);
  kb.addEventListener("paste", (e) => {
    e.preventDefault();
    const text = e.clipboardData?.getData("text/plain") ?? "";
    if (text) { send({ t: "paste", s: text }); toast("Pasted on the phone"); }
  });

  root.querySelector(".navkeys")!.addEventListener("click", (ev) => {
    const b = (ev.target as HTMLElement).closest<HTMLButtonElement>("button");
    if (!b) return;
    if (b.dataset.key) key(Number(b.dataset.key));
    else if (b.dataset.rotate !== undefined) send({ t: "rotate" });
    kb.focus({ preventScroll: true });
  });

  connect();
  kb.focus({ preventScroll: true });
  // The usage hint is for the first look; it steps aside after a few seconds.
  const hintTimer = setTimeout(() => root.querySelector(".hint")?.classList.add("gone"), 7000);

  return () => {
    disposed = true;
    clearTimeout(hintTimer);
    if (ws) { ws.onclose = null; ws.close(); }
    if (decoder && decoder.state !== "closed") decoder.close();
    root.innerHTML = "";
  };
}

/** Focus the phone's keyboard target inside a mounted mirror (after clicking around the window). */
export function focusMirror(root: HTMLElement) {
  root.querySelector<HTMLTextAreaElement>(".mv .kb")?.focus({ preventScroll: true });
}
