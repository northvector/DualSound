//! The Xbox Game Bar widget, bundled into this exe.
//!
//! When `gamebar\dist` holds a built widget at compile time (see build.rs and
//! gamebar\build.ps1), its signed package, certificate and install script are embedded
//! here. Installing writes them to a temporary folder and runs the script, which asks for
//! administrator rights, trusts the certificate, installs the package and lets the widget
//! reach this app on 127.0.0.1.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;

#[cfg(widget_bundled)]
const FILES: &[(&str, &[u8])] = &[
    ("DualSound-Widget.msix", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/gamebar/dist/DualSound-Widget.msix"))),
    ("DualSound-Widget.cer", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/gamebar/dist/DualSound-Widget.cer"))),
    ("install.ps1", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/gamebar/install.ps1"))),
];
#[cfg(not(widget_bundled))]
const FILES: &[(&str, &[u8])] = &[];

/// Whether this build carries the widget.
pub fn bundled() -> bool {
    !FILES.is_empty()
}

/// Unpacks the widget and starts its installer (which shows a UAC prompt and its own
/// window). With `wait`, returns once the installer window has closed.
pub fn install(wait: bool) -> anyhow::Result<()> {
    if !bundled() {
        anyhow::bail!("this build does not include the Game Bar widget");
    }
    let dir = std::env::temp_dir().join("DualSound-Widget");
    std::fs::create_dir_all(&dir)?;
    for (name, bytes) in FILES {
        std::fs::write(dir.join(name), bytes)?;
    }
    let script: PathBuf = dir.join("install.ps1");
    // No window for this first, unelevated step: the script reopens itself elevated in a
    // window of its own.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    if wait {
        child.wait()?;
    }
    Ok(())
}
