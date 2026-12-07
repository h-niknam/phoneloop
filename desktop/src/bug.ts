// Standalone bug page (browser previews and the demo recorder). The app shows bugs in its main window.
import { win } from "./api";
import { mountBug } from "./bug-view";

const id = new URLSearchParams(location.search).get("id") ?? "";
mountBug(document.getElementById("app")!, id, {
  onTitle: (t) => { document.title = t; win()?.setTitle(t); },
  onDeleted: () => (win() ? win()!.close() : window.close()),
});
