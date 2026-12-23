//! RAM acceptance check, in its own test binary (= its own process) so no
//! other test has loaded fonts yet.
//!
//! Measured 2026-11-27 (Windows 11 x64, `PrivateMemorySize64` via PowerShell):
//! construction + first shape of "Hello World" added 0.13 MB of private bytes
//! in both debug and release test builds (font files are memory-mapped, which
//! is shared/file-backed memory, not private).

#[cfg(windows)]
#[test]
fn construction_and_first_shape_add_less_than_20_mb() {
    use std::sync::Arc;

    use lumen_common::style::{FontFamily, FontStyle, FontWeight};
    use lumen_common::text::{FontDescriptor, TextSystem};

    fn private_bytes() -> Option<u64> {
        let script = format!(
            "(Get-Process -Id {}).PrivateMemorySize64",
            std::process::id()
        );
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }

    let Some(before) = private_bytes() else {
        eprintln!("skipping: could not query process memory via PowerShell");
        return;
    };
    let text = lumen_text::LumenTextSystem::new();
    let font = FontDescriptor {
        families: Arc::from([FontFamily::SansSerif]),
        size: 16.0,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        scope: lumen_common::text::FontScope::NONE,
        script: Default::default(),
        settings: None,
        spaced: false,
    };
    let shaped = text.shape("Hello World", &font);
    assert!(shaped.width > 0.0);
    let after = private_bytes().expect("second memory query");
    let added_mb = after.saturating_sub(before) as f64 / (1024.0 * 1024.0);
    eprintln!("text system construction + first shape added {added_mb:.2} MB private bytes");
    assert!(added_mb < 20.0, "added {added_mb:.2} MB");
}
