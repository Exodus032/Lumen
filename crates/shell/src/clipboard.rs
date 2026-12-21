//! Minimal text clipboard without extra crates (no `unsafe` Win32 calls):
//! Windows' `clip.exe` for copy, PowerShell `Get-Clipboard` for paste. Other
//! platforms: no clipboard. Used by the omnibox, dialogs and pages
//! (`SetClipboard` / `RequestPaste` → `Paste`); [`Clipboard`] lets tests swap
//! in a fake.

#[cfg(windows)]
use std::io::Write;
#[cfg(windows)]
use std::process::{Command, Stdio};

/// The system clipboard as the shell uses it.
pub trait Clipboard: Send + Sync {
    /// Put `text` on the clipboard (fire and forget).
    fn copy(&self, text: &str);
    /// Read clipboard text (`None` when it holds none). May block for a few
    /// hundred ms: call off the UI thread.
    fn paste(&self) -> Option<String>;
}

/// The real clipboard ([`copy`], [`paste`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn copy(&self, text: &str) {
        copy(text);
    }

    fn paste(&self) -> Option<String> {
        paste()
    }
}

/// Put `text` on the clipboard (fire and forget). Automation runs
/// (`LUMEN_AUTOMATION`) report it on stderr (`lumen-clipboard: <escaped>`)
/// instead of replacing the user's clipboard.
pub fn copy(text: &str) {
    if std::env::var_os("LUMEN_AUTOMATION").is_some() {
        eprintln!("lumen-clipboard: {}", text.escape_debug());
        return;
    }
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

/// Read clipboard text exactly (line breaks inside and at the end kept).
/// Blocks for a few hundred ms: call off the UI thread.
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
        let text = strip_output_newline(text.trim_start_matches('\u{FEFF}'));
        (!text.is_empty()).then(|| text.to_owned())
    }
    #[cfg(not(windows))]
    None
}

/// PowerShell ends its output with one line break of its own.
#[cfg_attr(not(windows), allow(dead_code))]
fn strip_output_newline(s: &str) -> &str {
    s.strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .unwrap_or(s)
}

#[cfg(windows)]
fn hidden(program: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW).stderr(Stdio::null());
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_powershells_own_newline_is_stripped() {
        assert_eq!(strip_output_newline("a\r\nb\r\n\r\n"), "a\r\nb\r\n");
        assert_eq!(strip_output_newline("a\n"), "a");
        assert_eq!(strip_output_newline("a"), "a");
    }
}
