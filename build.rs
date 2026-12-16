//! Embeds the app icon (resource 1), the tray "streaming" icon (resource 2) and the
//! version info (company: Northvector) into the executable.

use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let icon = root.join("assets").join("icon.ico");
    let icon_active = root.join("assets").join("icon-active.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed={}", icon_active.display());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(mic_bundled)");
    let setup = root.join("mic/usbip-setup.exe");
    println!("cargo:rerun-if-changed={}", setup.display());
    if setup.is_file() && std::env::var("CARGO_CFG_TARGET_ARCH").unwrap() == "x86_64" {
        println!("cargo:rustc-cfg=mic_bundled");
    }

    // Bundle the Xbox Game Bar widget (src/widget.rs) when gamebar\build.ps1 has built it.
    println!("cargo::rustc-check-cfg=cfg(widget_bundled)");
    let widget = root.join("gamebar").join("dist");
    let msix = widget.join("DualSound-Widget.msix");
    let cer = widget.join("DualSound-Widget.cer");
    println!("cargo:rerun-if-changed={}", msix.display());
    println!("cargo:rerun-if-changed={}", cer.display());
    println!("cargo:rerun-if-changed={}", root.join("gamebar").join("install.ps1").display());
    if msix.is_file() && cer.is_file() {
        println!("cargo:rustc-cfg=widget_bundled");
    } else {
        println!("cargo:warning=gamebar\\dist has no built widget: this exe will not include the Game Bar widget (run gamebar\\build.ps1 first)");
    }

    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut parts: Vec<u16> = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    parts.resize(4, 0);
    let numeric = parts.iter().map(u16::to_string).collect::<Vec<_>>().join(",");
    let path = |p: &PathBuf| p.display().to_string().replace('\\', "\\\\");

    let rc = format!(
        r#"1 ICON "{icon}"
2 ICON "{icon_active}"

1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Northvector"
      VALUE "FileDescription", "DualSound"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "dualsound"
      VALUE "OriginalFilename", "dualsound.exe"
      VALUE "ProductName", "DualSound"
      VALUE "ProductVersion", "{version}"
      VALUE "LegalCopyright", "Northvector"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon = path(&icon),
        icon_active = path(&icon_active),
    );
    let rc_path = out.join("app.rc");
    std::fs::write(&rc_path, rc).unwrap();
    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
