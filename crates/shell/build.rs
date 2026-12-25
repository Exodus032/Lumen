//! Embeds the Windows application manifest into `lumen.exe` (and the
//! examples, so in-process measurements run under the same heap): segment
//! heap (PLAN.md §10.8 P4-Shell (c): it returns freed memory to the OS far
//! more eagerly than the NT heap), per-monitor-v2 DPI awareness (what winit
//! also requests at run time) and long paths.
//!
//! GNU targets: MinGW's gcc links `default-manifest.o` from its library
//! directory into every executable (a second `RT_MANIFEST` #1, which `ld`
//! cannot merge with ours: "multiple non-default manifests"). We compile our
//! manifest with `windres` (part of the toolchain; override with `WINDRES`)
//! into `OUT_DIR/default-manifest.o` and put `OUT_DIR` first on gcc's
//! search path (`-B`), so ours replaces the toolchain's: exactly one
//! manifest. MSVC targets let `link.exe` embed it. Without `windres` the
//! build still succeeds (warning, toolchain manifest).
//!
//! GNU targets are linked with the LLD that comes with rustc: GNU ld cannot
//! say in a program file that it is ready for shadow stacks (CET), with which
//! the processor checks every return address of the browser process.
//!
//! `LUMEN_NO_SEGMENT_HEAP=1` drops only the heap setting, for A/B
//! measurements.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const SEGMENT_HEAP: &str = r#"
    <heapType xmlns="http://schemas.microsoft.com/SMI/2020/WindowsSettings">SegmentHeap</heapType>"#;

fn manifest(segment_heap: bool) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Lumen.Browser" version="1.0.0.0"/>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
    <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>{}
    </windowsSettings>
  </application>
</assembly>
"#,
        if segment_heap { SEGMENT_HEAP } else { "" }
    )
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LUMEN_NO_SEGMENT_HEAP");
    println!("cargo:rerun-if-env-changed=WINDRES");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let path = out.join("lumen.exe.manifest");
    let segment_heap = env::var_os("LUMEN_NO_SEGMENT_HEAP").is_none();
    fs::write(&path, manifest(segment_heap)).expect("write manifest");
    let link_arg = |arg: &str| {
        println!("cargo:rustc-link-arg-bins={arg}");
        println!("cargo:rustc-link-arg-examples={arg}");
    };
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        link_arg("/MANIFEST:EMBED");
        link_arg(&format!("/MANIFESTINPUT:{}", path.display()));
        return;
    }
    match lld() {
        Some(folder) => {
            for arg in ["-fuse-ld=lld", "-Wl,-Xlink=-cetcompat"] {
                link_arg(arg);
            }
            link_arg(&format!("-B{}", folder.display()));
        }
        None => println!(
            "cargo:warning=rustc comes without ld.lld: lumen.exe runs without shadow stacks"
        ),
    }
    // RT_MANIFEST (24), id 1 (CREATEPROCESS_MANIFEST_RESOURCE_ID), the
    // language of the toolchain's default manifest; the application icon
    // (group 1: Explorer, taskbar and `frame::window_attributes` use it) and
    // the version block shown in the file's Properties.
    fs::write(out.join("lumen.ico"), icon::ico()).expect("write icon");
    fs::write(out.join("lumen.rc"), resources()).expect("write rc");
    let windres = env::var("WINDRES").unwrap_or_else(|_| "windres".to_owned());
    let status = Command::new(&windres)
        .current_dir(&out)
        .args([
            "--input",
            "lumen.rc",
            "--output",
            "default-manifest.o",
            "--output-format=coff",
        ])
        .status();
    match status {
        Ok(s) if s.success() => link_arg(&format!("-B{}", out.display())),
        other => println!(
            "cargo:warning=`{windres}` failed ({other:?}): lumen.exe keeps the toolchain's manifest (no segment heap)"
        ),
    }
}

/// The folder of rustc's `ld.lld`.
fn lld() -> Option<PathBuf> {
    let output = Command::new(env::var_os("RUSTC")?)
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    let sysroot = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    let folder = ["lib", "rustlib", &env::var("HOST").ok()?, "bin", "gcc-ld"]
        .iter()
        .fold(sysroot, |path, part| path.join(part));
    let program = format!("ld.lld{}", env::consts::EXE_SUFFIX);
    folder.join(program).exists().then_some(folder)
}

/// The resource script compiled into `default-manifest.o`.
fn resources() -> String {
    let version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let mut parts = version
        .split(['.', '-', '+'])
        .map(|p| p.parse::<u16>().unwrap_or(0))
        .chain(std::iter::repeat(0));
    let [a, b, c] = [(); 3].map(|()| parts.next().unwrap_or(0));
    format!(
        r#"LANGUAGE 9, 1
1 24 "lumen.exe.manifest"
1 ICON "lumen.ico"
1 VERSIONINFO
FILEVERSION {a},{b},{c},0
PRODUCTVERSION {a},{b},{c},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "Lumen"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "lumen"
      VALUE "OriginalFilename", "lumen.exe"
      VALUE "ProductName", "Lumen"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    )
}

/// The application icon, drawn here so no binary asset lives in the repo:
/// a rounded blue-to-cyan tile with a white disc and halo ("lumen" = light).
mod icon {
    /// Sizes in the `.ico`; Windows scales the nearest larger one. 96 px
    /// covers 150 % large icons while keeping the exe ≈ 80 KB larger.
    const SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 96];
    /// Samples per axis per pixel (anti-aliasing).
    const SS: u32 = 4;

    /// Straight-alpha RGBA of the artwork at `(x, y)` in unit coordinates.
    fn shade(x: f32, y: f32) -> [f32; 4] {
        let mut px = [0.0f32; 4];
        // Tile: rounded square, 1/16 margin, corner radius 0.2.
        let (lo, hi, r) = (0.0625, 0.9375, 0.2);
        let dx = (lo + r - x).max(x - (hi - r)).max(0.0);
        let dy = (lo + r - y).max(y - (hi - r)).max(0.0);
        let inside = x >= lo && x <= hi && y >= lo && y <= hi && dx * dx + dy * dy <= r * r;
        if inside {
            let t = ((y - lo) / (hi - lo)).clamp(0.0, 1.0);
            let top = [0x25 as f32, 0x63 as f32, 0xEB as f32];
            let bottom = [0x06 as f32, 0xB6 as f32, 0xD4 as f32];
            px = [
                (top[0] + (bottom[0] - top[0]) * t) / 255.0,
                (top[1] + (bottom[1] - top[1]) * t) / 255.0,
                (top[2] + (bottom[2] - top[2]) * t) / 255.0,
                1.0,
            ];
        }
        let d = ((x - 0.5).powi(2) + (y - 0.5).powi(2)).sqrt();
        let over = |px: &mut [f32; 4], a: f32| {
            // White over `px` with coverage `a`.
            let (base_a, out_a) = (px[3], a + px[3] * (1.0 - a));
            if out_a > 0.0 {
                for c in &mut px[..3] {
                    *c = (a + *c * base_a * (1.0 - a)) / out_a;
                }
            }
            px[3] = out_a;
        };
        if inside && (0.28..=0.34).contains(&d) {
            over(&mut px, 0.55); // halo
        }
        if d <= 0.19 {
            over(&mut px, 1.0); // disc
        }
        px
    }

    /// One size as a 32-bit BMP icon image (BITMAPINFOHEADER, bottom-up
    /// BGRA with straight alpha, all-zero AND mask).
    fn image(size: u32) -> Vec<u8> {
        let mask_row = size.div_ceil(32) * 4;
        let mut v = Vec::with_capacity((40 + size * size * 4 + mask_row * size) as usize);
        for n in [40u32, size, size * 2] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        v.extend_from_slice(&1u16.to_le_bytes()); // planes
        v.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        for n in [0u32, size * size * 4 + mask_row * size, 0, 0, 0, 0] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        let n = (SS * SS) as f32;
        for row in (0..size).rev() {
            for col in 0..size {
                let mut acc = [0.0f32; 4];
                for sy in 0..SS {
                    for sx in 0..SS {
                        let x = (col as f32 + (sx as f32 + 0.5) / SS as f32) / size as f32;
                        let y = (row as f32 + (sy as f32 + 0.5) / SS as f32) / size as f32;
                        let p = shade(x, y);
                        for c in 0..3 {
                            acc[c] += p[c] * p[3];
                        }
                        acc[3] += p[3];
                    }
                }
                let a = acc[3] / n;
                let color = |c: usize| {
                    let v = if acc[3] > 0.0 { acc[c] / acc[3] } else { 0.0 };
                    (v * 255.0).round().clamp(0.0, 255.0) as u8
                };
                v.extend_from_slice(&[color(2), color(1), color(0)]);
                v.push((a * 255.0).round() as u8);
            }
        }
        v.resize(v.len() + (mask_row * size) as usize, 0);
        v
    }

    /// The whole `.ico` file.
    pub fn ico() -> Vec<u8> {
        let images: Vec<Vec<u8>> = SIZES.iter().map(|&s| image(s)).collect();
        let mut v = Vec::new();
        for n in [0u16, 1, SIZES.len() as u16] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        let mut offset = 6 + 16 * SIZES.len() as u32;
        for (&size, img) in SIZES.iter().zip(&images) {
            v.extend_from_slice(&[size as u8, size as u8, 0, 0]);
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&32u16.to_le_bytes());
            v.extend_from_slice(&(img.len() as u32).to_le_bytes());
            v.extend_from_slice(&offset.to_le_bytes());
            offset += img.len() as u32;
        }
        for img in images {
            v.extend_from_slice(&img);
        }
        v
    }
}
