//! Small helpers around the `adb` executable (works on macOS, Linux and Windows).

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// An async `adb -s <serial> ...` command with no console window on Windows.
pub(crate) fn command(adb: &Path, serial: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(adb);
    cmd.arg("-s").arg(serial);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// A blocking `adb -s <serial> ...` command (for `Drop` paths), no console window on Windows.
pub(crate) fn command_sync(adb: &Path, serial: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(adb);
    cmd.arg("-s").arg(serial);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Removes an adb forward when dropped (unless disarmed), so a cancelled `start()` leaves
/// nothing behind. The removal runs in the background (fire and forget).
pub(crate) struct ForwardGuard {
    pub adb: std::path::PathBuf,
    pub serial: String,
    pub port: u16,
    pub armed: bool,
}

impl Drop for ForwardGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = command_sync(&self.adb, &self.serial)
                .args(["forward", "--remove", &format!("tcp:{}", self.port)])
                .spawn();
        }
    }
}

/// Run `adb -s serial <args>` and return stdout. Fails on non-zero exit or timeout.
pub(crate) async fn run(adb: &Path, serial: &str, args: &[&str], timeout: Duration) -> Result<String> {
    let mut cmd = command(adb, serial);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .with_context(|| format!("cannot run adb at {}", adb.display()))?;
    let out = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .with_context(|| format!("adb {} timed out after {timeout:?}", args.join(" ")))??;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "adb {} failed ({}): {}{}",
            args.join(" "),
            out.status,
            stderr.trim(),
            stdout.trim()
        );
    }
    Ok(stdout)
}

/// `adb forward tcp:0 localabstract:<name>`: returns the local port adb picked.
pub(crate) async fn forward_any_port(adb: &Path, serial: &str, socket_name: &str) -> Result<u16> {
    let remote = format!("localabstract:{socket_name}");
    let out = run(adb, serial, &["forward", "tcp:0", &remote], Duration::from_secs(10)).await?;
    let port = out
        .split_whitespace()
        .find_map(|t| t.parse::<u16>().ok())
        .with_context(|| format!("adb forward did not report a port: {out:?}"))?;
    Ok(port)
}

pub(crate) async fn forward_remove(adb: &Path, serial: &str, port: u16) -> Result<()> {
    let local = format!("tcp:{port}");
    run(adb, serial, &["forward", "--remove", &local], Duration::from_secs(5)).await?;
    Ok(())
}
