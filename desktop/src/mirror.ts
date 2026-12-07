// Standalone mirror page (browser previews and the demo recorder). The app shows the mirror in its main window.
import { call, icon, isMac, saveKeys, toast } from "./api";
import { mountMirror } from "./mirror-view";

const serial = new URLSearchParams(location.search).get("serial") ?? "";
const app = document.getElementById("app")!;
app.innerHTML = `
  <div class="bar ${isMac ? "mac" : ""}" data-tauri-drag-region>
    <span class="title" data-tauri-drag-region><span class="dot rec" title="Recording the last minute"></span><span id="name">Phone</span></span>
    <button class="btn ghost icon" id="shot" title="Screenshot (copied)" aria-label="Screenshot">${icon("camera")}</button>
    <button class="btn rec" id="save" title="Save the last minute as a bug (${saveKeys})">${icon("bug")} Save</button>
  </div>
  <div id="view"></div>`;
mountMirror(document.getElementById("view")!, serial, {
  onInfo: (name) => { document.getElementById("name")!.textContent = name; document.title = name; },
});
app.querySelector(".bar")!.addEventListener("click", (ev) => {
  const b = (ev.target as HTMLElement).closest<HTMLButtonElement>("button");
  if (b?.id === "shot") call("screenshot", { serial }).then(() => toast("Screenshot copied. Paste it anywhere.")).catch((e) => toast(String(e)));
  else if (b?.id === "save") call<any>("save_minute", { serial }).then((bug) => toast(`Saved: ${bug.title}`)).catch((e) => toast(String(e)));
});
