# PhoneLoop: phone companion ↔ desktop protocol (v1)

Working name: **PhoneLoop**. Purpose: catch every bug on an Android phone (always-on 1-minute replay +
full action log), hand it to AI, check the fix on the real phone.

## Packages

| What | Value |
|---|---|
| Companion app id | `dev.phoneloop.companion` |
| Accessibility service | `dev.phoneloop.companion/.LoopAccessibilityService` |
| Quick Settings tile | "Mac link" (label "PhoneLoop" on Windows hosts is fine too: the tile just says "Computer link") |
| Demo app id (for tests and the demo GIF) | `dev.phoneloop.demoshop` |
| Local socket | abstract `localabstract:phoneloop` |

## One-time setup (done by the desktop app over adb)

```
adb install -r companion.apk
adb shell pm grant dev.phoneloop.companion android.permission.WRITE_SECURE_SETTINGS
adb shell settings put secure enabled_accessibility_services <existing>:dev.phoneloop.companion/.LoopAccessibilityService
adb shell settings put secure accessibility_enabled 1
```

With `WRITE_SECURE_SETTINGS` the companion can switch wireless debugging on by itself
(`Settings.Global "adb_wifi_enabled" = 1`), so after the first QR pairing the phone connects with one tap.

## Event stream (phone → desktop)

The companion's accessibility service runs a `LocalServerSocket("phoneloop")`. The desktop runs
`adb -s <serial> forward tcp:0 localabstract:phoneloop`, connects to the returned port and reads
**newline-delimited JSON** (UTF-8, one object per line). Several clients may connect; each gets every event.

First line on every connection:

```json
{"type":"hello","v":1,"t":1764931200123,"device":"Pixel 8","sdk":34,"companion":"1.0"}
```

`t` is always the phone's `System.currentTimeMillis()`. The desktop measures the clock offset from
`hello` (and `adb shell date +%s%3N`) and maps every `t` to host time.

Event types (all carry `t`, `type`, `pkg` = package of the app the event came from):

```json
{"type":"screen","t":0,"pkg":"dev.phoneloop.demoshop","screen":"CheckoutActivity","title":"Checkout"}
{"type":"tap","t":0,"pkg":"…","text":"Pay now","id":"pay_button","cls":"Button","bounds":[l,t,r,b]}
{"type":"long_press","t":0,"pkg":"…","text":"…","id":"…","cls":"…","bounds":[l,t,r,b]}
{"type":"text","t":0,"pkg":"…","field":"Email","id":"email","value":"test@example.com","password":false}
{"type":"scroll","t":0,"pkg":"…","id":"…","cls":"RecyclerView","dir":"down"}
{"type":"keyboard","t":0,"pkg":"…","shown":true}
```

Rules:
- `id` is the view id entry name without package (`pay_button`), or `null`.
- `text` = the node's text, else content description, else the text of its first labelled child, else `null`.
- `field` (for `text` events) = hint text, else content description, else `id`, else `"field"`.
- `text` events are **debounced**: emit once typing pauses for 700 ms (or focus leaves the field), with the
  final value. Password fields: `"password":true` and `value` is `"•"` repeated to the length, never the text.
- `screen` = window state change: `screen` is the activity/class short name, `title` the window title if any.
  Skip duplicate consecutive screen events and events from `com.android.systemui` and the IME package.
- Ignore events whose package is `dev.phoneloop.companion` itself.

The desktop may send one command per line (phone ← desktop):

```json
{"cmd":"ping"}            → {"type":"pong","t":…}
{"cmd":"status"}          → {"type":"status","t":…,"adb_wifi":true,"wifi_ssid":"…"|null,"ip":"192.168.1.24"|null}
{"cmd":"tree"}            → {"type":"tree",…}  (below)
```

The reply goes only to the connection that sent the command, mixed in with the normal event lines
(that connection still gets every event), so read until the reply's `type` shows up. An unknown
command, or a command that cannot run, gets `{"type":"error","t":…,"message":"…","cmd":"…"|null}`.

`wifi_ssid` is only known if the companion also has `ACCESS_FINE_LOCATION` (optional:
`adb shell pm grant dev.phoneloop.companion android.permission.ACCESS_FINE_LOCATION`) and location is on;
otherwise it is `null`.

### `{"cmd":"tree"}`: the screen as a flat list

Reads the active window's UI, much faster than `uiautomator dump`. Use this instead: a
`uiautomator dump` (any UiAutomation session, also Appium/Maestro) makes Android unbind every
accessibility service while it runs, so events pause for that time (connections stay open).

```json
{"type":"tree","t":…,"pkg":"dev.phoneloop.demoshop","screen":"CheckoutActivity","w":1080,"h":2400,
 "nodes":[{"i":0,"cls":"Button","text":"Apply","desc":null,"id":"apply","bounds":[l,t,r,b],
           "click":true,"edit":false,"focused":false,"password":false,"scroll":false,"checked":null,"enabled":true}, …]}
```

- `nodes`: pre-order (top to bottom of the view tree), only nodes that are visible to the user **and** have text,
  a content description or an id, or are clickable, editable or scrollable. Empty layout containers are skipped.
- `text`: the node's text. Password fields: `"•"` × length (the hint when empty), never the text.
  An empty text field shows its hint as `text`.
- `checked`: `true`/`false` for checkable nodes (switches, check boxes), else `null`. `focused` = has input focus.
- `w`/`h`: real screen size in pixels in the current rotation; `bounds` are screen pixels in the same space.
- `pkg`: package of the active window (can be `com.android.systemui` for the notification shade or a system dialog).
  `screen`: the last `screen` name seen for that package, or `null`.
- If the accessibility service is not running: `{"type":"error",…,"message":"accessibility service is not running","cmd":"tree"}`.

## Wireless debugging (companion side)

- Quick Settings tile "Mac link": tap → toggles `adb_wifi_enabled` 0/1 and the "keep connected" preference.
  Tile state = active when wireless debugging is on.
- While "keep connected" is on, a small foreground service watches Wi-Fi (`ConnectivityManager.NetworkCallback`)
  and re-enables wireless debugging when Wi-Fi comes back (Android turns it off on network changes).
  Its notification reads "Connected to your computer · Disconnect".
- If `WRITE_SECURE_SETTINGS` is missing, the tile opens the companion app, which says in one line how to finish
  setup ("Open PhoneLoop on your computer and click Set up phone").
