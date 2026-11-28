//! Minimal text clipboard for the omnibox without extra crates (no `unsafe`
//! Win32 calls): Windows' `clip.exe` for copy, PowerShell `Get-Clipboard` for
//! paste. Other platforms: no clipboard.

#[cfg(windows)]
use std::io::Write;
#[cfg(windows)]
use std::process::{Command, Stdio};

/// Put `text` on the clipboard (fire and forget).
pub fn copy(text: &str) {
    #[cfg(windows)]
    {
        // clip.exe treats input starting with a UTF-16LE BOM as Unicode.
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let Ok(mut child) = hidden("clip.exe")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
        else {
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&bytes);
        }
        std::thread::spawn(move || child.wait());
    }
    #[cfg(not(windows))]
    let _ = text;
}

/// Read clipboard text. Blocks for a few hundred ms: call off the UI thread.
pub fn paste() -> Option<String> {
    #[cfg(windows)]
    {
        let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-Clipboard -Raw";
        let out = hidden("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let text = text
            .trim_start_matches('\u{FEFF}')
            .trim_end_matches(['\r', '\n']);
        (!text.is_empty()).then(|| text.to_owned())
    }
    #[cfg(not(windows))]
    None
}

#[cfg(windows)]
fn hidden(program: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW).stderr(Stdio::null());
    cmd
}
