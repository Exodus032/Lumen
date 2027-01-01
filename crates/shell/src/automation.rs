//! Test-only automation channel: with `LUMEN_AUTOMATION=1`, lines read from
//! stdin become [`Command`]s posted into the winit loop (the harness in
//! `examples/sites.ps1` uses this; it is entirely inert unless the variable
//! is set). The parser is kept here so it can be unit-tested without a window.

use std::path::PathBuf;

use lumen_common::msg::{Key, Modifiers, NamedKey};

/// One line of the automation channel.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// `click X Y`: page-area CSS px (pointer state updated first).
    Click {
        x: f32,
        y: f32,
    },
    /// `move X Y`: page-area CSS px.
    Move {
        x: f32,
        y: f32,
    },
    /// `down X Y` / `up X Y`: press or release the left button there
    /// (drags: `down`, `move`…, `up`).
    Down {
        x: f32,
        y: f32,
    },
    Up {
        x: f32,
        y: f32,
    },
    /// `rclick X Y`: right-button click (context menus).
    RightClick {
        x: f32,
        y: f32,
    },
    /// `wheel DY`: CSS px of downward scroll.
    Wheel(f32),
    /// `key [Ctrl+][Shift+][Alt+][Meta+]<KeyName>` (`Enter`, `Tab`,
    /// `ArrowDown`, `a`, `Shift+Home`, `Ctrl+a`, …).
    Key(Key, Modifiers),
    /// `text <utf8>`: committed text through the IME/page text path.
    Text(String),
    /// `ime-preedit [@N] <utf8>`: an IME composition update with its
    /// cursor after `N` characters (default: at the end), routed like
    /// winit's `Ime::Preedit`; `cursor` is a byte offset into `text`.
    ImePreedit {
        text: String,
        cursor: usize,
    },
    /// `ime-commit <utf8>`: commit the composition with this text (winit's
    /// cleared preedit, `Commit`, then `Disabled`).
    ImeCommit(String),
    /// `ime-cancel`: end the composition without a commit (cleared
    /// preedit, then `Disabled`).
    ImeCancel,
    /// `eval <js>`: run in the active tab's main realm.
    Eval(String),
    /// `wait-load`: print `lumen-wait-load: done` when the active tab's load
    /// finishes (immediately when it is not loading).
    WaitLoad,
    /// `capture <path.png>`: write the current window framebuffer.
    Capture(String),
    /// `resize W H`: set the window's inner size in logical px through
    /// winit's request path (what an OS resize delivers).
    Resize {
        w: u32,
        h: u32,
    },
    /// `scale F`: as if the window moved to a display with this scaling (1.25
    /// = 125 %); a `resize` after it is in the new logical px.
    Scale(f64),
    /// `resize-drag W0 H0 W1 H1 STEPS INTERVAL_MS`: resize along a linear
    /// ramp, one step every `INTERVAL_MS` like an interactive drag, and
    /// print per-step latency (size change → presented frame) on stderr.
    ResizeDrag {
        from: (u32, u32),
        to: (u32, u32),
        steps: u32,
        interval_ms: u32,
    },
    /// `menu <label>`: choose the open context menu's item labelled exactly
    /// `<label>`.
    Menu(String),
    /// `picker-pick <value>`: commit `<value>` in the open date/time/color
    /// picker (announced as `lumen-picker: <type> <value>`) and close it.
    PickerPick(String),
    /// `picker-close`: dismiss the open picker (a color keeps its value).
    PickerClose,
    /// `omnibox-list`: print the rows under the omnibox
    /// (`lumen-omnibox-list:`).
    OmniboxList,
    /// `memory`: print `lumen-memory: browser <MB> helpers <MB> shared <MB>
    /// sum <MB> tabs <live ones>`: private memory of the processes, and what
    /// they share once; then `lumen-process: <id> <site>: <addresses>` for
    /// each process of a site.
    Memory,
    /// `choose-files <path>|<path>…`: answer the pending file chooser
    /// request (announced as `lumen-file-chooser: …`); no paths cancels.
    ChooseFiles(Vec<PathBuf>),
    /// `print <path.pdf>`: print the active tab to a PDF file (no dialog);
    /// prints `lumen-print: <pages> pages <path>` when written.
    Print(PathBuf),
    /// `drop-files X Y <path>|<path>…`: drag these files from the OS onto
    /// page-area CSS px `X Y` and drop them there.
    DropFiles {
        x: f32,
        y: f32,
        paths: Vec<PathBuf>,
    },
    /// `save-page <path>`: save the active tab's page there (Ctrl+S
    /// without the Save As dialog); prints `lumen-save-page: <path>`, then
    /// `lumen-download: complete <path> <bytes>` once written.
    SavePage(PathBuf),
    /// `window <N>`: later commands go to window `N` (0-based, creation
    /// order); prints `lumen-window: N`.
    Window(usize),
    /// `permission allow|allow-once|block|dismiss`: answer the active tab's
    /// permission prompt (announced as `lumen-permission: <origin>
    /// <names>`): Allow / "Allow while visiting the site", "Allow this
    /// time", Block / "Never allow", or ✕.
    Permission(lumen_common::permissions::Answer),
    /// `share choose <title>|audio|ok|cancel|stop|switch`: the user's part in
    /// the picker of `getDisplayMedia()` (announced as `lumen-share: ask
    /// <origin>`) and in the bar shown while sharing.
    Share(String),
    /// `notification click [button]|close`: the user clicks (`Some`) or closes
    /// the newest page notification (announced as `lumen-notification: …`).
    Notification(Option<String>),
    /// `suggest <N>|<value>`: choose row `N` (0-based) or the row whose
    /// value is `<value>` of the open autofill list (announced as
    /// `lumen-suggestions: a|b (label)|…`).
    Suggest(Suggestion),
    /// `pip point X Y|press|resize W H|capture <path>`:
    /// the window with a video (announced as `lumen-pip: open WxH|closed`).
    Pip(String),
    /// `suggest-delete <N>`: Shift+Delete on row `N` (an autocomplete
    /// entry) of the open autofill list.
    SuggestDelete(usize),
    /// `address save|edit|no|never|dismiss`: answer the active tab's "Save
    /// address?" bubble (announced as `lumen-address-bubble: …`).
    Address(crate::address_bubble::AddressAnswer),
    /// `address-field <token> <text>`: retype a field of its form.
    AddressField(String, String),
    /// `password save|never|dismiss`: answer the active tab's "Save
    /// password?" bubble (announced as `lumen-password-bubble: …`).
    Password(crate::autofill::BubbleAnswer),
    /// `password-username <text>`: replace the bubble's username field text
    /// (as typed by the user).
    PasswordUsername(String),
    /// `password-reveal`: click the bubble's Show/Hide toggle.
    PasswordReveal,
    /// `restore yes|no`: answer "Restore pages?" (announced as
    /// `lumen-restore: offered <windows>`).
    Restore(bool),
    /// `download <action> [N]`: a button of the `N`th newest download (`pause`,
    /// `resume`, `cancel`, `retry`, `keep`, `delete`).
    Download(crate::downloads::DownloadAction, usize),
    /// `quit`: exit the event loop.
    Quit,
}

/// A row of the autofill list named by index or value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Suggestion {
    Index(usize),
    Value(String),
}

/// Parse one command line. Blank lines and `#` comments are rejected as
/// empty (the reader skips them before calling this).
pub fn parse(line: &str) -> Result<Command, String> {
    let line = line.trim();
    let (name, raw) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = raw.trim_start();
    match name {
        "click" => {
            let (x, y) = pair(rest, "click")?;
            Ok(Command::Click { x, y })
        }
        "move" => {
            let (x, y) = pair(rest, "move")?;
            Ok(Command::Move { x, y })
        }
        "down" => {
            let (x, y) = pair(rest, "down")?;
            Ok(Command::Down { x, y })
        }
        "up" => {
            let (x, y) = pair(rest, "up")?;
            Ok(Command::Up { x, y })
        }
        "rclick" => {
            let (x, y) = pair(rest, "rclick")?;
            Ok(Command::RightClick { x, y })
        }
        "wheel" => {
            let dy = one(rest, "wheel")?;
            Ok(Command::Wheel(dy))
        }
        "key" => {
            let (key, modifiers) = chord(rest)?;
            Ok(Command::Key(key, modifiers))
        }
        // Text keeps its leading spaces (one separator after `text`).
        "text" => Ok(Command::Text(raw.to_owned())),
        "ime-preedit" => preedit(raw),
        "ime-commit" => Ok(Command::ImeCommit(raw.to_owned())),
        "pip" => Ok(Command::Pip(rest.trim().to_owned())),
        "ime-cancel" => Ok(Command::ImeCancel),
        "eval" => Ok(Command::Eval(rest.to_owned())),
        "wait-load" => Ok(Command::WaitLoad),
        "capture" => {
            if rest.is_empty() {
                return Err("capture needs a path".to_owned());
            }
            Ok(Command::Capture(rest.to_owned()))
        }
        "resize" => {
            let (w, h) = pair(rest, "resize")?;
            Ok(Command::Resize {
                w: uint(w, "resize")?,
                h: uint(h, "resize")?,
            })
        }
        "scale" => {
            let scale = one(rest, "scale")?;
            if !(0.5..=4.0).contains(&scale) {
                return Err(format!("scale: '{scale}' is not between 0.5 and 4"));
            }
            Ok(Command::Scale(f64::from(scale)))
        }
        "resize-drag" => {
            let mut it = rest.split_whitespace();
            let mut field = |name: &str| {
                it.next()
                    .ok_or_else(|| {
                        format!("resize-drag needs W0 H0 W1 H1 STEPS INTERVAL_MS ({name})")
                    })
                    .and_then(|s| uint(num(s, "resize-drag")?, name))
            };
            let from = (field("W0")?, field("H0")?);
            let to = (field("W1")?, field("H1")?);
            let steps = field("STEPS")?;
            let interval_ms = field("INTERVAL_MS")?;
            if it.next().is_some() {
                return Err("resize-drag takes exactly 6 values".to_owned());
            }
            Ok(Command::ResizeDrag {
                from,
                to,
                steps,
                interval_ms,
            })
        }
        "menu" => {
            if rest.is_empty() {
                return Err("menu needs an item label".to_owned());
            }
            Ok(Command::Menu(rest.to_owned()))
        }
        "picker-pick" => Ok(Command::PickerPick(rest.trim().to_owned())),
        "omnibox-list" => Ok(Command::OmniboxList),
        "memory" => Ok(Command::Memory),
        "picker-close" => Ok(Command::PickerClose),
        "choose-files" => Ok(Command::ChooseFiles(paths(rest))),
        "print" => {
            if rest.is_empty() {
                return Err("print needs a path".to_owned());
            }
            Ok(Command::Print(PathBuf::from(rest.trim_end())))
        }
        "drop-files" => {
            let mut it = rest.splitn(3, char::is_whitespace);
            let (Some(x), Some(y), Some(list)) = (it.next(), it.next(), it.next()) else {
                return Err("drop-files needs X Y <path>|<path>…".to_owned());
            };
            let paths = paths(list);
            if paths.is_empty() {
                return Err("drop-files needs at least one path".to_owned());
            }
            Ok(Command::DropFiles {
                x: num(x, "drop-files")?,
                y: num(y, "drop-files")?,
                paths,
            })
        }
        "save-page" => {
            if rest.is_empty() {
                return Err("save-page needs a path".to_owned());
            }
            Ok(Command::SavePage(PathBuf::from(rest.trim_end())))
        }
        "permission" => {
            use lumen_common::permissions::Answer;
            Ok(Command::Permission(match rest.trim() {
                "allow" => Answer::Allow,
                "allow-once" => Answer::AllowOnce,
                "block" => Answer::Block,
                "dismiss" => Answer::Dismiss,
                other => {
                    return Err(format!(
                        "permission needs allow|allow-once|block|dismiss, not '{other}'"
                    ));
                }
            }))
        }
        "share" => match rest.trim() {
            what @ ("audio" | "ok" | "cancel" | "stop" | "switch") => {
                Ok(Command::Share(what.to_owned()))
            }
            what if what.starts_with("choose ") => Ok(Command::Share(what.to_owned())),
            _ => Err("share needs choose <title>|audio|ok|cancel|stop|switch".to_owned()),
        },
        "notification" => match rest.trim() {
            "close" => Ok(Command::Notification(None)),
            other => match other.strip_prefix("click") {
                Some(button) if button.is_empty() || button.starts_with(' ') => {
                    Ok(Command::Notification(Some(button.trim().to_owned())))
                }
                _ => Err(format!("notification needs click|close, not '{other}'")),
            },
        },
        "suggest" => {
            let arg = rest.trim_end();
            if arg.is_empty() {
                return Err("suggest needs a row index or value".to_owned());
            }
            Ok(Command::Suggest(match arg.parse() {
                Ok(i) => Suggestion::Index(i),
                Err(_) => Suggestion::Value(arg.to_owned()),
            }))
        }
        "suggest-delete" => rest
            .trim()
            .parse()
            .map(Command::SuggestDelete)
            .map_err(|_| "suggest-delete needs a row index".to_owned()),
        "address" => {
            use crate::address_bubble::AddressAnswer;
            Ok(Command::Address(match rest.trim() {
                "save" => AddressAnswer::Save,
                "edit" => AddressAnswer::Edit,
                "no" => AddressAnswer::No,
                "never" => AddressAnswer::Never,
                "dismiss" => AddressAnswer::Dismiss,
                other => {
                    return Err(format!(
                        "address needs save|edit|no|never|dismiss, not '{other}'"
                    ));
                }
            }))
        }
        "address-field" => {
            let (token, text) = rest.split_once(' ').unwrap_or((rest, ""));
            if token.is_empty() {
                return Err("address-field needs a field and its text".to_owned());
            }
            Ok(Command::AddressField(token.to_owned(), text.to_owned()))
        }
        "password-username" => Ok(Command::PasswordUsername(raw.to_owned())),
        "password-reveal" => Ok(Command::PasswordReveal),
        "password" => {
            use crate::autofill::BubbleAnswer;
            Ok(Command::Password(match rest.trim() {
                "save" => BubbleAnswer::Save,
                "never" => BubbleAnswer::Never,
                "dismiss" => BubbleAnswer::Dismiss,
                other => {
                    return Err(format!("password needs save|never|dismiss, not '{other}'"));
                }
            }))
        }
        "window" => rest
            .trim()
            .parse()
            .map(Command::Window)
            .map_err(|_| "window needs a window index".to_owned()),
        "restore" => match rest.trim() {
            "yes" => Ok(Command::Restore(true)),
            "no" => Ok(Command::Restore(false)),
            other => Err(format!("restore needs yes|no, not '{other}'")),
        },
        "download" => {
            let (action, index) = rest.trim().split_once(' ').unwrap_or((rest.trim(), "0"));
            let action = crate::downloads::DownloadAction::parse(action)
                .ok_or_else(|| format!("no such button of a download: '{action}'"))?;
            let index = index.trim().parse();
            index
                .map(|i| Command::Download(action, i))
                .map_err(|_| "download needs a row index".to_owned())
        }
        "quit" => Ok(Command::Quit),
        "" => Err("missing command".to_owned()),
        other => Err(format!("unknown command '{other}'")),
    }
}

/// `ime-preedit` arguments: `[@N ]<text>`.
fn preedit(raw: &str) -> Result<Command, String> {
    let (chars, text) = match raw.strip_prefix('@').and_then(|r| r.split_once(' ')) {
        Some((n, text)) => (
            Some(
                n.parse::<usize>()
                    .map_err(|_| format!("ime-preedit: bad cursor '@{n}'"))?,
            ),
            text,
        ),
        None => (None, raw),
    };
    if text.is_empty() {
        return Err("ime-preedit needs text (ime-cancel ends it)".to_owned());
    }
    let cursor = match chars {
        Some(n) => text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .nth(n)
            .ok_or_else(|| format!("ime-preedit: cursor @{n} is past the text"))?,
        None => text.len(),
    };
    Ok(Command::ImePreedit {
        text: text.to_owned(),
        cursor,
    })
}

/// `a.txt|C:/dir/b c.png`: `|`-separated paths (spaces belong to them).
fn paths(list: &str) -> Vec<PathBuf> {
    list.split('|')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn num(s: &str, cmd: &str) -> Result<f32, String> {
    s.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("{cmd}: '{s}' is not a finite number"))
}

fn one(rest: &str, cmd: &str) -> Result<f32, String> {
    let mut it = rest.split_whitespace();
    let v = it.next().ok_or_else(|| format!("{cmd} needs a value"))?;
    if it.next().is_some() {
        return Err(format!("{cmd} takes one value"));
    }
    num(v, cmd)
}

fn pair(rest: &str, cmd: &str) -> Result<(f32, f32), String> {
    let mut it = rest.split_whitespace();
    let x = it.next().ok_or_else(|| format!("{cmd} needs X Y"))?;
    let y = it.next().ok_or_else(|| format!("{cmd} needs X Y"))?;
    if it.next().is_some() {
        return Err(format!("{cmd} takes exactly X Y"));
    }
    Ok((num(x, cmd)?, num(y, cmd)?))
}

/// A positive whole number (a window size, step count or interval).
fn uint(v: f32, cmd: &str) -> Result<u32, String> {
    if v >= 1.0 && v.fract() == 0.0 && v <= u32::MAX as f32 {
        Ok(v as u32)
    } else {
        Err(format!("{cmd}: '{v}' is not a positive whole number"))
    }
}

/// `key <KeyName>`: named DOM keys plus single printable characters.
/// `Ctrl+Shift+Home`: the modifiers before the last `+`, then the key (a
/// bare `+` is the plus key).
fn chord(spec: &str) -> Result<(Key, Modifiers), String> {
    let mut modifiers = Modifiers::default();
    let mut rest = spec;
    while let Some((head, tail)) = rest.split_once('+')
        && !tail.is_empty()
    {
        match head.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers.ctrl = true,
            "shift" => modifiers.shift = true,
            "alt" => modifiers.alt = true,
            "meta" | "cmd" | "win" => modifiers.meta = true,
            _ => break,
        }
        rest = tail;
    }
    Ok((key(rest)?, modifiers))
}

pub fn key(name: &str) -> Result<Key, String> {
    let lower = name.to_ascii_lowercase();
    let named = match lower.as_str() {
        "enter" | "return" => Some(NamedKey::Enter),
        "tab" => Some(NamedKey::Tab),
        "escape" | "esc" => Some(NamedKey::Escape),
        "backspace" => Some(NamedKey::Backspace),
        "delete" | "del" => Some(NamedKey::Delete),
        "arrowleft" | "left" => Some(NamedKey::ArrowLeft),
        "arrowright" | "right" => Some(NamedKey::ArrowRight),
        "arrowup" | "up" => Some(NamedKey::ArrowUp),
        "arrowdown" | "down" => Some(NamedKey::ArrowDown),
        "home" => Some(NamedKey::Home),
        "end" => Some(NamedKey::End),
        "pageup" => Some(NamedKey::PageUp),
        "pagedown" => Some(NamedKey::PageDown),
        "insert" => Some(NamedKey::Insert),
        "process" => Some(NamedKey::Process),
        "space" => return Ok(Key::Character(' ')),
        _ => None,
    };
    if let Some(k) = named {
        return Ok(Key::Named(k));
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
        && (1..=24).contains(&n)
    {
        return Ok(Key::Named(NamedKey::F(n)));
    }
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(Key::Character(c));
    }
    Err(format!("unknown key '{name}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_command() {
        assert_eq!(
            parse("click 640 641").unwrap(),
            Command::Click { x: 640.0, y: 641.0 }
        );
        assert_eq!(
            parse("move 1.5 2").unwrap(),
            Command::Move { x: 1.5, y: 2.0 }
        );
        assert_eq!(parse("down 3 4").unwrap(), Command::Down { x: 3.0, y: 4.0 });
        assert_eq!(parse("up 5 6").unwrap(), Command::Up { x: 5.0, y: 6.0 });
        assert_eq!(
            parse("rclick 7 8").unwrap(),
            Command::RightClick { x: 7.0, y: 8.0 }
        );
        assert_eq!(parse("wheel 300").unwrap(), Command::Wheel(300.0));
        assert_eq!(
            parse("save-page C:/out dir/page.html").unwrap(),
            Command::SavePage(PathBuf::from("C:/out dir/page.html"))
        );
        assert_eq!(parse("window 1").unwrap(), Command::Window(1));
        assert!(parse("window x").is_err() && parse("save-page").is_err());
        assert_eq!(
            parse("menu  Copy link address").unwrap(),
            Command::Menu("Copy link address".into())
        );
        assert_eq!(
            parse("picker-pick 2026-12-25").unwrap(),
            Command::PickerPick("2026-12-25".into())
        );
        assert_eq!(parse("picker-close").unwrap(), Command::PickerClose);
        assert_eq!(
            parse("key Enter").unwrap(),
            Command::Key(Key::Named(NamedKey::Enter), Modifiers::default())
        );
        assert_eq!(
            parse("key a").unwrap(),
            Command::Key(Key::Character('a'), Modifiers::default())
        );
        assert_eq!(
            parse("key F12").unwrap(),
            Command::Key(Key::Named(NamedKey::F(12)), Modifiers::default())
        );
        assert_eq!(
            parse("key Ctrl+Shift+Home").unwrap(),
            Command::Key(
                Key::Named(NamedKey::Home),
                Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Modifiers::default()
                }
            )
        );
        assert_eq!(
            parse("key +").unwrap(),
            Command::Key(Key::Character('+'), Modifiers::default())
        );
        assert_eq!(
            parse("text hello world").unwrap(),
            Command::Text("hello world".to_owned())
        );
        assert_eq!(
            parse("text  there").unwrap(),
            Command::Text(" there".to_owned())
        );
        assert_eq!(
            parse("ime-preedit にほ ん").unwrap(),
            Command::ImePreedit {
                text: "にほ ん".to_owned(),
                cursor: 10
            }
        );
        assert_eq!(
            parse("ime-preedit @1 にほん").unwrap(),
            Command::ImePreedit {
                text: "にほん".to_owned(),
                cursor: 3
            }
        );
        assert!(parse("ime-preedit").is_err());
        assert!(parse("ime-preedit @4 abc").is_err());
        assert!(parse("ime-preedit @x abc").is_err());
        assert_eq!(
            parse("ime-commit  日本").unwrap(),
            Command::ImeCommit(" 日本".to_owned())
        );
        assert_eq!(parse("ime-cancel").unwrap(), Command::ImeCancel);
        assert_eq!(
            parse("key Process").unwrap(),
            Command::Key(Key::Named(NamedKey::Process), Modifiers::default())
        );
        assert_eq!(
            parse("eval document.title").unwrap(),
            Command::Eval("document.title".to_owned())
        );
        assert_eq!(parse("wait-load").unwrap(), Command::WaitLoad);
        assert_eq!(
            parse("capture target/site.png").unwrap(),
            Command::Capture("target/site.png".to_owned())
        );
        assert_eq!(parse("quit").unwrap(), Command::Quit);
        assert_eq!(
            parse("choose-files C:/a b/x.txt|y.png").unwrap(),
            Command::ChooseFiles(vec![PathBuf::from("C:/a b/x.txt"), PathBuf::from("y.png")])
        );
        assert_eq!(
            parse("choose-files").unwrap(),
            Command::ChooseFiles(Vec::new())
        );
        assert_eq!(
            parse("print  C:/out dir/page.pdf").unwrap(),
            Command::Print(PathBuf::from("C:/out dir/page.pdf"))
        );
        assert!(parse("print").is_err());
        assert_eq!(
            parse("drop-files 10 20.5 C:/dir/one file.txt|two.json").unwrap(),
            Command::DropFiles {
                x: 10.0,
                y: 20.5,
                paths: vec![
                    PathBuf::from("C:/dir/one file.txt"),
                    PathBuf::from("two.json")
                ],
            }
        );
        assert_eq!(
            parse("resize 1600 900").unwrap(),
            Command::Resize { w: 1600, h: 900 }
        );
        assert_eq!(
            parse("resize-drag 1280 800 1900 1000 40 16").unwrap(),
            Command::ResizeDrag {
                from: (1280, 800),
                to: (1900, 1000),
                steps: 40,
                interval_ms: 16
            }
        );
    }

    #[test]
    fn rejects_bad_resize_lines() {
        assert_eq!(parse("scale 1.25"), Ok(Command::Scale(1.25)));
        assert!(parse("scale 0").is_err());
        assert!(parse("resize 0 800").is_err());
        assert!(parse("resize 1600").is_err());
        assert!(parse("resize 16.5 900").is_err());
        assert!(parse("resize-drag 1280 800 1900 1000 40").is_err());
        assert!(parse("resize-drag 1280 800 1900 1000 40 16 7").is_err());
        assert!(parse("resize-drag 1280 800 1900 1000 0 16").is_err());
    }

    #[test]
    fn rejects_bad_lines() {
        assert!(parse("").is_err());
        assert!(parse("nope").is_err());
        assert!(parse("click 1").is_err());
        assert!(parse("click 1 2 3").is_err());
        assert!(parse("menu").is_err());
        assert!(parse("click a b").is_err());
        assert!(parse("wheel").is_err());
        assert!(parse("capture").is_err());
        assert!(parse("key NotAKey").is_err());
        assert!(parse("drop-files 10 20").is_err());
        assert!(parse("drop-files 10 20 |").is_err());
        assert!(parse("drop-files x 20 a.txt").is_err());
    }

    #[test]
    fn parses_permission_and_notification_answers() {
        use lumen_common::permissions::Answer;
        for (line, answer) in [
            ("permission allow", Answer::Allow),
            ("permission allow-once", Answer::AllowOnce),
            ("permission block", Answer::Block),
            ("permission  dismiss ", Answer::Dismiss),
        ] {
            assert_eq!(parse(line), Ok(Command::Permission(answer)), "{line}");
        }
        assert!(parse("permission").is_err());
        assert!(parse("permission ignore").is_err(), "not a user answer");
        for (line, button) in [("notification click", ""), ("notification click go", "go")] {
            let command = Command::Notification(Some(button.to_owned()));
            assert_eq!(parse(line), Ok(command));
        }
        assert_eq!(parse("notification close"), Ok(Command::Notification(None)));
        assert!(parse("notification open").is_err());
    }

    #[test]
    fn parses_autofill_commands() {
        use crate::autofill::BubbleAnswer;
        assert_eq!(
            parse("suggest 2"),
            Ok(Command::Suggest(Suggestion::Index(2)))
        );
        assert_eq!(
            parse("suggest  New York "),
            Ok(Command::Suggest(Suggestion::Value("New York".into())))
        );
        assert!(parse("suggest").is_err());
        assert_eq!(parse("suggest-delete 0"), Ok(Command::SuggestDelete(0)));
        assert!(parse("suggest-delete x").is_err());
        for (line, answer) in [
            ("password save", BubbleAnswer::Save),
            ("password never", BubbleAnswer::Never),
            ("password  dismiss", BubbleAnswer::Dismiss),
        ] {
            assert_eq!(parse(line), Ok(Command::Password(answer)), "{line}");
        }
        assert!(parse("password update").is_err());
        use crate::address_bubble::AddressAnswer;
        assert_eq!(
            parse("address never"),
            Ok(Command::Address(AddressAnswer::Never))
        );
        assert!(parse("address maybe").is_err());
        assert_eq!(
            parse("address-field postal-code E1 6AN"),
            Ok(Command::AddressField("postal-code".into(), "E1 6AN".into()))
        );
        assert_eq!(
            parse("password-username bob@x.test"),
            Ok(Command::PasswordUsername("bob@x.test".into()))
        );
        assert_eq!(parse("password-reveal"), Ok(Command::PasswordReveal));
    }
}
