// Shared by the examples: locate adb and the server jar.
use std::path::PathBuf;

/// `PHONELOOP_ADB`, else the Android SDK default location, else `adb` on PATH.
pub fn adb_path() -> PathBuf {
    if let Some(p) = std::env::var_os("PHONELOOP_ADB") {
        return p.into();
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    if let Some(home) = home {
        let exe = if cfg!(windows) { "adb.exe" } else { "adb" };
        for sdk in ["Library/Android/sdk", "AppData/Local/Android/Sdk", "Android/Sdk"] {
            let p = PathBuf::from(&home).join(sdk).join("platform-tools").join(exe);
            if p.is_file() {
                return p;
            }
        }
    }
    PathBuf::from("adb")
}

/// `PHONELOOP_SERVER_JAR`, else the copy shipped with the desktop app.
pub fn server_jar() -> PathBuf {
    if let Some(p) = std::env::var_os("PHONELOOP_SERVER_JAR") {
        return p.into();
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../desktop/src-tauri/resources/scrcpy-server-5.0.1.jar")
}
