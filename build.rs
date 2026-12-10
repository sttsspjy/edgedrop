use std::path::{Path, PathBuf};

use embed_manifest::manifest::DpiAwareness;
use embed_manifest::{embed_manifest, new_manifest};

#[path = "src/art.rs"]
mod art;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/art.rs");
    println!("cargo:rerun-if-changed=release-key.pub");
    println!("cargo:rerun-if-env-changed=EDGEDROP_UPDATE_SOURCE");

    // Release signing key: when release-key.pub exists, updates must carry a valid signature
    // from the matching private key before they install themselves without asking.
    if let Ok(k) = std::fs::read_to_string("release-key.pub") {
        let k = k.trim();
        if k.len() == 64 && k.chars().all(|c| c.is_ascii_hexdigit()) {
            println!("cargo:rustc-env=EDGEDROP_RELEASE_KEY={}", k.to_ascii_lowercase());
        } else {
            println!("cargo:warning=release-key.pub is not a 64-character hex key; ignoring it");
        }
    }
    // Where to look for updates by default: <repository>/releases/latest/download/latest.json
    let source = std::env::var("EDGEDROP_UPDATE_SOURCE").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
        let repo = std::env::var("CARGO_PKG_REPOSITORY").unwrap_or_default();
        if repo.starts_with("https://github.com/") {
            format!("{}/releases/latest/download/latest.json", repo.trim_end_matches('/'))
        } else {
            String::new()
        }
    });
    println!("cargo:rustc-env=EDGEDROP_DEFAULT_UPDATE_SOURCE={source}");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    // Per-monitor DPI awareness + Common Controls v6 (themed buttons in the small dialogs).
    let manifest = new_manifest("EdgeDrop").dpi_awareness(DpiAwareness::PerMonitorV2);
    // With windres (part of MinGW) we also embed the icon and version info; without it, just
    // the manifest (the app works the same, Explorer shows a generic icon).
    match resources_with_windres(&manifest.to_string()) {
        Ok(obj) => println!("cargo:rustc-link-arg-bins={}", obj.display()),
        Err(e) => {
            println!("cargo:warning=no icon/version resource ({e}); embedding the manifest only");
            embed_manifest(manifest).expect("unable to embed manifest");
        }
    }
}

fn resources_with_windres(manifest_xml: &str) -> Result<PathBuf, String> {
    let out = PathBuf::from(std::env::var("OUT_DIR").map_err(|e| e.to_string())?);
    let windres = find_windres().ok_or("windres not found on PATH")?;
    std::fs::write(out.join("edgedrop.ico"), art::ico_file(art::ICO_SIZES)).map_err(|e| e.to_string())?;
    std::fs::write(out.join("edgedrop.manifest"), manifest_xml).map_err(|e| e.to_string())?;
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let mut nums: Vec<u32> = ver.split(['.', '-', '+']).take(3).map(|p| p.parse().unwrap_or(0)).collect();
    nums.resize(3, 0);
    let commas = format!("{},{},{},0", nums[0], nums[1], nums[2]);
    let rc = format!(
        r#"#pragma code_page(65001)
1 ICON "edgedrop.ico"
1 24 "edgedrop.manifest"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "EdgeDrop"
      VALUE "FileDescription", "EdgeDrop"
      VALUE "FileVersion", "{ver}"
      VALUE "InternalName", "edgedrop"
      VALUE "LegalCopyright", "MIT License"
      VALUE "OriginalFilename", "edgedrop.exe"
      VALUE "ProductName", "EdgeDrop"
      VALUE "ProductVersion", "{ver}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    std::fs::write(out.join("edgedrop.rc"), rc).map_err(|e| e.to_string())?;
    let obj = out.join("edgedrop-res.o");
    let status = std::process::Command::new(&windres)
        .current_dir(&out)
        .args(["-O", "coff", "-i", "edgedrop.rc", "-o"])
        .arg(&obj)
        .status()
        .map_err(|e| format!("running {}: {e}", windres.display()))?;
    if !status.success() {
        return Err(format!("windres failed ({status})"));
    }
    Ok(obj)
}

fn find_windres() -> Option<PathBuf> {
    let names = ["x86_64-w64-mingw32-windres.exe", "windres.exe", "windres"];
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for n in names {
            let p = Path::new(&dir).join(n);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}
