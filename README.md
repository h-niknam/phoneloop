# PhoneLoop

Your Android phone in a window on your computer, for people who code with AI and no longer open Android Studio.
Catch a bug, hand it to your AI, check the fix.

![PhoneLoop demo](docs/phoneloop-demo.gif)

- **One window, plus a menu-bar shortcut.** A resizable window with your phones, saved bugs and tools on the
  left, the phone's screen in the middle and the live activity log on the right. The menu-bar icon gives a
  quick glance: save the last minute, screenshot, GIF, the latest bug.
- **Connect once, then one click.** Wi-Fi pairing by QR code (or the 6-digit code), and a small phone app
  with a Quick Settings tile that keeps wireless debugging on.
- **Mirror.** Click to tap, scroll to swipe, type and paste from the computer, right-click is Back.
- **The last minute is always saved.** A 720p replay of the screen runs all the time. `⌘⇧B` (Ctrl+Shift+B)
  saves it as a bug, and every crash is saved by itself.
- **A full activity log.** Taps, typed text (passwords hidden), screens, app errors and crashes, plus who did
  each one: the phone, this computer ("Typed (keyboard) into Email") or your AI.
- **Bugs you can watch.** Video, steps (click one to jump there), crash stack, app log. "Copy for AI" puts all
  of it on the clipboard.
- **MCP for your AI.** Claude Code, Cursor and Codex can read bugs, drive the phone and replay a bug to
  check a fix. "Connect AI" in the window sets it up.
- **Test conditions in one tap.** Dark mode, big font, show taps, stay awake, no animations, layout bounds,
  phone localhost → computer.
- Screenshots (copied), GIFs of the last 10 s, several phones at once.

## Download

1. Download `PhoneLoop_0.1.0_aarch64.dmg` from [Releases](https://github.com/h-niknam/phoneloop/releases)
   (Macs with Apple silicon) and drag PhoneLoop to Applications.
2. PhoneLoop isn't signed by Apple yet, so macOS blocks the first open. Open it once, then go to
   System Settings › Privacy & Security and click **Open Anyway**.
3. Install adb, which PhoneLoop uses to talk to the phone: `brew install android-platform-tools`
   (or use the one from Android Studio).
4. On the phone, turn on Developer options (tap Build number 7 times), then go to Developer options →
   Wireless debugging → Pair device with QR code, and scan the code PhoneLoop shows.
5. Click **Set up phone** once. To let your AI use the phone, click **Connect AI**.

## The loop

1. Use the app on the phone or in the mirror. When something breaks, it is already saved (crash), or press `⌘⇧B`.
2. Your AI calls `get_bug`: title, steps with times, crash stack, error logs, device, key frames.
3. It fixes the code, builds, calls `install_app`, then `replay_bug` to repeat the steps on the phone. It
   reports each step, whether it crashed again, and a final screenshot.

## MCP tools

`http://127.0.0.1:47800/mcp` (Streamable HTTP, local only).

| Tool | What it does |
|---|---|
| `list_phones` | Phones, Android version, app on screen, replay status |
| `get_bug`, `list_bugs`, `capture_bug` | Saved bugs with steps, crash, logs and key frames; save the last minute now |
| `screenshot`, `read_screen` | The screen as an image, or as a list of elements with text, ids and flags |
| `tap`, `type_text`, `swipe`, `press_key` | Drive the phone by element text or id (or coordinates) |
| `get_logs`, `get_timeline` | App logs; everything that happened, with who did it |
| `install_app`, `launch_app`, `replay_bug` | Install a build, start an app, repeat a bug's steps |
| `wait_for` | Wait for text on screen, a crash, a new screen or an error |
| `set_condition`, `check_screen` | Dark mode, big font and more; screenshot a screen in several conditions |
| `open_link`, `forward_port` | Deep links; make the phone's localhost reach the computer |

Every AI action shows up in the activity log in purple, so you can see what it did.

## Build from source

Needs Rust, Bun, and adb (from the Android SDK or Homebrew `android-platform-tools`).

```bash
cd desktop && bun install && bun tauri dev
```

Build the app: `bun run release` (macOS `.app`/`.dmg`, Windows installer; it keeps your folder paths out of
the binary). The window opens at launch; after
closing it, the menu-bar icon (or the Dock) brings it back. With no phone connected, the window shows the
pairing QR code. On the phone: Developer options → Wireless
debugging → Pair device with QR code. Then "Set up phone" installs the companion app (once).

Re-record the demo: run the app on an empty data folder with only the demo phone (`PHONELOOP_HOME=/tmp/pl-demo PHONELOOP_ONLY=emulator-5554 bun tauri dev`), then `PHONELOOP_HOME=/tmp/pl-demo node desktop/demo/record.mjs` → `desktop/demo/out/`. It hides the phone's notification icons while recording.

## Layout

- `desktop/`: the Tauri app. Rust in `src-tauri/src` (devices, timeline, logcat, bugs, pairing, MCP,
  local server), the web UI in `src/` (`main` window, menu-bar `panel`, and the `mirror-view` and `bug-view` it mounts).
- `crates/stream/`: the video engine. One scrcpy-server H.264 stream per phone feeds the mirror, the 60 s ring
  buffer and MP4 saves. Also sends touch, keys, text and clipboard. See `docs/ENGINE_API.md`.
- `android/`: the companion app (accessibility events, screen tree, Wi-Fi tile) and Demo Shop, a test app
  with a crash on the promo code SAVE10. See `docs/PROTOCOL.md`.

## Status

Tested end to end on an Android 14 emulator on macOS: mirror (including in the built `.app`), activity log
and attribution, crash auto-save, bug viewer, and every MCP flow above. Engine: 35 unit tests and 3 device
tests.

Also tested on a real Samsung Galaxy A54 (Android 16) over Wi-Fi: QR pairing from scratch, mirror with the
phone's own encoder, taps, typing and buttons from the computer, the 1-minute replay, crash auto-save,
`get_bug` and `replay_bug`.
Samsung freezes background apps, so while a computer is linked the phone app runs as a foreground service
(the "Connected to your computer" notification), and setup exempts it from battery limits.

Not tested yet: other phone brands, a Windows build. iOS comes later.

## License

MIT, see `LICENSE`. PhoneLoop ships scrcpy-server and a few other open-source parts; see
`THIRD_PARTY_NOTICES.md`.
