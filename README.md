# PhoneLoop

Your Android phone on your Mac. For developers, QA and AI coding.

![PhoneLoop demo](docs/phoneloop-demo.gif)

**[Download for Mac](https://github.com/h-niknam/phoneloop/releases/latest)** · free and open source

## What it does

**For developers**

- Wireless debugging and a live mirror of your phone. No Android Studio. A cable works too.
- Wireless debugging turns itself back on when Wi-Fi comes back.
- Record your demos as full-quality videos or small GIFs.
- Click, type, take screenshots and read logs from your Mac.

**For QA**

- The last minute is always recorded, so you never miss a bug that happens once.
- The steps to reproduce are written for you, as clear text.
- Every bug has the video, logs and API calls. Crashes save themselves.

**For AI coding**

- Claude Code, Cursor and Codex read the bug.
- They tap and type on your phone.
- They replay the bug to check their fix.

**Also**

- Dark mode, big font and more in one click.
- Passwords are hidden in the steps.

## Start

1. Download PhoneLoop and drag it to Applications. The first time, go to
   **System Settings › Privacy & Security** and click **Open Anyway** (it isn't signed by Apple yet).
2. Install adb: `brew install android-platform-tools`
3. On your phone (Android 11+): **Developer options › Wireless debugging › Pair device with QR code**, then
   scan the code in PhoneLoop. Or plug in a cable with USB debugging on.
4. Click **Set up phone**. Click **Connect AI** to add PhoneLoop to your AI tool.

## Good to know

- Nothing leaves your Mac. Bugs are saved in `~/PhoneLoop`.
- API calls come from your app's debug HTTP log (like OkHttp's logging interceptor).
- Needs a Mac with Apple silicon. Tested on an Android 14 emulator and a Galaxy A54 (Android 16).
- The MCP server runs at `http://127.0.0.1:47800/mcp`.

<details>
<summary>All MCP tools</summary>

| Tool | What it does |
|---|---|
| `list_phones` | Phones, Android version, app on screen, replay status |
| `get_bug`, `list_bugs`, `capture_bug` | Saved bugs; save the last minute now |
| `screenshot`, `read_screen` | The screen as an image, or as a list of elements |
| `tap`, `type_text`, `swipe`, `press_key` | Use the phone by element text or id (or coordinates) |
| `get_logs`, `get_timeline` | App logs; everything that happened, and who did it |
| `install_app`, `launch_app`, `replay_bug` | Install a build, start an app, repeat a bug's steps |
| `wait_for` | Wait for text on screen, a crash, a new screen or an error |
| `set_condition`, `check_screen` | Dark mode, big font and more; screenshot a screen in each |
| `open_link`, `forward_port` | Deep links; let the phone reach a server on your Mac |

</details>

## Build

Needs Rust, Bun and adb.

```bash
cd desktop && bun install && bun tauri dev
```

`bun run release` makes the `.app` and `.dmg`.

## License

MIT. PhoneLoop includes scrcpy-server and other open-source parts: see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
