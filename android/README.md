# PhoneLoop: Android side

Two apps in one Gradle project. The contract with the desktop app is `../docs/PROTOCOL.md`.

## Build

```
./gradlew :companion:assembleDebug :demoshop:assembleDebug
```

Outputs `companion/build/outputs/apk/debug/companion-debug.apk` and
`demoshop/build/outputs/apk/debug/demoshop-debug.apk`. The desktop app ships them as
`desktop/src-tauri/resources/companion.apk` and `demoshop.apk` (copy them there after a build).

Needs JDK 17 or newer to run Gradle (tested with 21 and 25) and the Android SDK in `local.properties`
(`sdk.dir=…`). Gradle 9.7.1, Android Gradle Plugin 9.5.1 (built-in Kotlin 2.4.21), compileSdk/targetSdk 37,
minSdk 30. No libraries: platform APIs only, so builds are fast.

The APKs the desktop app ships are signed with a private key that is not in the repo. To use your own,
add `phoneloop.keystore=/path/to/key.jks` and `phoneloop.keystorePassword=…` to `local.properties` (key
alias `phoneloop`). Without them, Gradle uses Android's own debug key. A phone that has the companion
from a different key needs `adb uninstall dev.phoneloop.companion` before the new one installs.

## companion (`dev.phoneloop.companion`)

- `LoopAccessibilityService`: turns taps, long presses, typing, screen changes, scrolls and the
  keyboard into the newline-delimited JSON stream on the abstract socket `phoneloop`
  (`adb forward tcp:0 localabstract:phoneloop`). Typing is debounced (700 ms or focus loss) and
  password fields only report their length. Also answers `ping`, `status` and `tree`. Only adb (shell),
  root and the app itself may connect; other apps on the phone are refused.
- `MacLinkTileService`: the "Mac link" Quick Settings tile. Toggles wireless debugging
  (`Settings.Global adb_wifi_enabled`) and "keep connected".
- `KeepConnectedService`: foreground service while "keep connected" is on. Turns wireless debugging
  back on when Wi-Fi returns. Notification: "Connected to your computer" with a Disconnect action.
- `MainActivity`: four checks (accessibility, permission, wireless debugging, keep connected) and one
  button.

One-time setup over adb (the desktop app does this):

```
adb install -r companion.apk
adb shell pm grant dev.phoneloop.companion android.permission.WRITE_SECURE_SETTINGS
adb shell pm grant dev.phoneloop.companion android.permission.POST_NOTIFICATIONS   # notification on Android 13+
adb shell settings put secure enabled_accessibility_services <existing>:dev.phoneloop.companion/.LoopAccessibilityService
adb shell settings put secure accessibility_enabled 1
```

## demoshop (`dev.phoneloop.demoshop`)

A small shop app for tests and the demo GIF: Sign in (`email`, `password`, `sign_in`), then Checkout
(`promo_code`, `apply`, `pay_button`), then Paid. The promo code `SAVE10` logs
`E CheckoutVM: promo response is null` and crashes with a `NullPointerException` in
`CheckoutViewModel.applyPromo` (`CheckoutViewModel.kt`). Any other code shows "Code not valid".
