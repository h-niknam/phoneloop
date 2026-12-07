// One saved bug: the replay video, the steps (click one to jump there), the crash and the app log.
// Mounted into the main window's centre (or the standalone bug page); returns a teardown function.
import { call, endpoints, esc, icon, mmss, sourceIcon, sourceLabel, toast } from "./api";

export interface BugOpts {
  onDeleted?: () => void;
  onTitle?: (title: string) => void;
}

export function mountBug(root: HTMLElement, id: string, opts: BugOpts = {}): () => void {
  let tab: "steps" | "logs" = "steps";
  let showStack = false;
  let disposed = false;
  root.innerHTML = `<div class="bv"><div class="bv-empty">Opening the bug…</div></div>`;

  (async () => {
    const [d, ep] = await Promise.all([call<any>("bug_detail", { id }), endpoints()]);
    if (disposed) return;
    const sum = d.meta.summary;
    const dev = d.device ?? {};
    const timeline: any[] = d.timeline ?? [];
    const crash = [...timeline].reverse().find((e) => e.source === "crash");
    const when = new Date(sum.created).toLocaleString([], { hour: "2-digit", minute: "2-digit", month: "short", day: "numeric" });
    const metaLine = [dev.name, dev.android && `Android ${dev.android}`, dev.app && `${dev.app}${dev.app_version ? " " + dev.app_version : ""}`, when, sum.auto ? "saved on crash" : "saved by hand"].filter(Boolean).join(" · ");
    const videoUrl = `http://127.0.0.1:${ep.port}/files/Bugs/${encodeURIComponent(id)}/replay.mp4?token=${ep.token}`;
    const steps = timeline.filter((e) => e.kind !== "scroll");
    opts.onTitle?.(sum.title);

    const render = () => {
      const v0 = root.querySelector<HTMLVideoElement>("video");
      const at = v0?.currentTime ?? 0;
      root.innerHTML = `<div class="bv">
        <header class="bh">
          <div class="t"><div class="title ${sum.crash ? "crash" : ""}">${esc(sum.title)}</div><div class="meta">${esc(metaLine)}</div></div>
          <button class="btn primary" data-copy title="Copies steps, crash and logs for your AI chat">${icon("sparkles")} Copy for AI</button>
          <button class="btn" data-reveal>${icon("folder")} Show files</button>
          <button class="btn ghost icon" data-del title="Move to Trash" aria-label="Move to Trash">${icon("trash")}</button>
        </header>
        <div class="bmain">
          <section class="player">${d.video ? `<video src="${videoUrl}" controls ${v0 ? "" : "autoplay"} muted playsinline></video>` : `<div class="none">No video for this bug.</div>`}</section>
          <section class="right">
            <div class="seg" role="tablist">
              <button class="${tab === "steps" ? "on" : ""}" data-tab="steps" role="tab">Steps <span class="faint">${steps.length}</span></button>
              <button class="${tab === "logs" ? "on" : ""}" data-tab="logs" role="tab">App log</button>
            </div>
            ${crash ? `<div class="crashcard"><div class="ct">${icon("bug")} ${esc(crash.text.replace(/^Crash: /, ""))}<button class="link" data-stack>${showStack ? "Hide stack" : "Show stack"}</button></div>${showStack ? `<pre>${esc(crash.data?.stack ?? crash.data?.detail ?? "")}</pre>` : ""}</div>` : ""}
            ${tab === "steps" ? `<div class="list scroll">${steps.map((e, i) => `
              <div class="step ${e.source === "crash" ? "crash" : e.source === "log" ? "log" : e.source === "net" ? (e.data?.ok ? "net" : "net bad") : ""}" data-i="${i}" data-t="${e.t_ms}" tabindex="0">
                <span class="tm num">${mmss(e.t_ms)}</span>${sourceIcon(e.source)}<span class="txt">${esc(e.text)}</span>
                ${e.source === "computer" || e.source === "ai" ? `<span class="who">${sourceLabel(e.source)}</span>` : ""}
              </div>`).join("") || `<div class="bv-empty">No actions in this minute.</div>`}</div>`
            : `<div class="logs scroll">${esc(d.logs || "No app log lines in this minute.")}</div>`}
          </section>
        </div></div>`;
      const v = root.querySelector<HTMLVideoElement>("video");
      if (v && v0) v.currentTime = at;
      v?.addEventListener("timeupdate", () => {
        const ms = v.currentTime * 1000;
        let cur = -1;
        steps.forEach((e, i) => { if (e.t_ms <= ms + 150) cur = i; });
        root.querySelectorAll<HTMLElement>(".step").forEach((el) => el.classList.toggle("cur", Number(el.dataset.i) === cur));
      });
    };
    render();

    root.onclick = async (ev) => {
      const t = ev.target as HTMLElement;
      const step = t.closest<HTMLElement>(".step");
      if (step) {
        const v = root.querySelector<HTMLVideoElement>("video");
        if (v) { v.currentTime = Math.max(0, Number(step.dataset.t) / 1000 - 0.4); v.play(); }
        return;
      }
      const b = t.closest<HTMLButtonElement>("button");
      if (!b) return;
      if (b.dataset.tab) { tab = b.dataset.tab as typeof tab; render(); }
      else if (b.dataset.stack !== undefined) { showStack = !showStack; render(); }
      else if (b.dataset.copy !== undefined) call("copy_bug_for_ai", { id }).then(() => toast("Copied. Paste it into your AI chat.")).catch((e) => toast(String(e)));
      else if (b.dataset.reveal !== undefined) call("reveal", { path: d.dir + (d.video ? "/replay.mp4" : "/summary.md") });
      else if (b.dataset.del !== undefined) {
        if (!confirm("Move this bug to the Trash?")) return;
        await call("delete_bug", { id });
        opts.onDeleted?.();
      }
    };
  })().catch((e) => {
    if (!disposed) root.innerHTML = `<div class="bv"><div class="bv-empty">Couldn't open this bug: ${esc(String(e))}</div></div>`;
  });

  return () => {
    disposed = true;
    root.onclick = null;
    root.querySelector<HTMLVideoElement>("video")?.pause();
    root.innerHTML = "";
  };
}
