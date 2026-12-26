//! Tab-modal JavaScript dialogs (`alert`/`confirm`/`prompt`): per-tab state
//! and keyboard handling (window-free). A tab holds at most one pending
//! dialog (its engine blocks until answered); it is shown while that tab is
//! active and stays pending otherwise. [`crate::tabs::TabManager`] owns the
//! lifecycle (reply, cancel on close, drop on navigation); `chrome` draws it.

use lumen_common::msg::{DialogKind, DialogReply, DialogRequest, Key, Modifiers, NamedKey};

use crate::omnibox::{Edit, Omnibox};

/// Longest message kept (chars); longer messages are cut with "…".
const MAX_MESSAGE_CHARS: usize = 2_000;

/// What a key press in a dialog asks the shell to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogInput {
    /// Nothing visible changed.
    Ignored,
    /// The prompt field changed.
    Edited,
    /// Close the dialog with this answer.
    Reply(DialogReply),
    /// Put this text on the clipboard.
    Copy(String),
    /// Paste the clipboard into the prompt field.
    Paste,
}

/// One pending dialog.
#[derive(Clone, Debug)]
pub struct Dialog {
    kind: DialogKind,
    message: String,
    /// Heading: "example.com says" (the page's origin at the time of the
    /// request), or the shell's own title for its confirms.
    title: String,
    /// The label of the button that accepts.
    accept: &'static str,
    /// That of the other one, which Escape is not (it has none of its own).
    decline: Option<&'static str>,
    /// The prompt's input field (unused for alert/confirm).
    field: Omnibox,
}

impl Dialog {
    /// A dialog requested by the page at `origin` ("example.com").
    pub fn new(request: DialogRequest, origin: String) -> Dialog {
        let DialogRequest {
            kind,
            mut message,
            default_text,
        } = request;
        if let Some((cut, _)) = message.char_indices().nth(MAX_MESSAGE_CHARS) {
            message.truncate(cut);
            message.push('…');
        }
        let title = match kind {
            DialogKind::Leave { reload: false } => "Leave site?".to_owned(),
            DialogKind::Leave { reload: true } => "Reload site?".to_owned(),
            _ => format!("{origin} says"),
        };
        if matches!(kind, DialogKind::Leave { .. }) {
            // (Whatever the page would like to say.)
            message = "Changes you made may not be saved.".to_owned();
        }
        let accept = match kind {
            DialogKind::Leave { reload: false } => "Leave",
            DialogKind::Leave { reload: true } => "Reload",
            _ => "OK",
        };
        let mut field = Omnibox::new();
        if kind == DialogKind::Prompt {
            field.focus(&default_text);
        }
        Dialog {
            kind,
            message,
            title,
            accept,
            decline: None,
            field,
        }
    }

    /// The shell's "Resend form data?" confirm before reloading, or going
    /// back/forward onto, a page produced by a POST (PLAN.md §9.2).
    pub fn resend_form() -> Dialog {
        Dialog::own(
            "Resend form data?".into(),
            "The page that you're looking for used information that you \
             entered. Returning to that page might cause any action you \
             took to be repeated. Do you want to continue?"
                .into(),
            "OK",
        )
    }

    /// Whether to open an address in `program`, for the site at `host`
    /// (`None`: the user typed it, or the page has none).
    pub fn open_program(program: &str, host: Option<&str>) -> Dialog {
        Dialog::own(
            format!("Open {program}?"),
            match host {
                Some(host) => format!("{host} wants to open this application."),
                None => "This address opens in another application.".to_owned(),
            },
            "Open",
        )
    }

    /// The page has been busy for long.
    pub fn unresponsive() -> Dialog {
        Dialog {
            decline: Some("Exit page"),
            ..Dialog::own(
                "Page unresponsive".into(),
                "You can wait for it to become responsive or exit the page.".into(),
                "Wait",
            )
        }
    }

    /// A question of the shell's own.
    fn own(title: String, message: String, accept: &'static str) -> Dialog {
        let request = DialogRequest {
            kind: DialogKind::Confirm,
            message,
            default_text: String::new(),
        };
        Dialog {
            title,
            accept,
            ..Dialog::new(request, String::new())
        }
    }

    /// The label of the button that accepts.
    pub fn accept_label(&self) -> &'static str {
        self.accept
    }

    /// The label of the other one.
    pub fn decline_label(&self) -> &'static str {
        self.decline.unwrap_or("Cancel")
    }

    #[cfg(test)]
    pub fn kind(&self) -> DialogKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// The prompt's input field.
    pub fn field(&self) -> Option<&Omnibox> {
        (self.kind == DialogKind::Prompt).then_some(&self.field)
    }

    pub fn field_mut(&mut self) -> Option<&mut Omnibox> {
        (self.kind == DialogKind::Prompt).then_some(&mut self.field)
    }

    /// Whether the dialog has a Cancel button.
    pub fn can_cancel(&self) -> bool {
        self.kind != DialogKind::Alert
    }

    /// OK / Enter.
    pub fn accept(&self) -> DialogReply {
        DialogReply {
            accepted: true,
            text: (self.kind == DialogKind::Prompt).then(|| self.field.text().to_owned()),
        }
    }

    /// Cancel / Escape / tab closed.
    pub fn cancel() -> DialogReply {
        DialogReply {
            accepted: false,
            text: None,
        }
    }

    /// Keyboard input while the dialog has focus: Enter accepts, Escape
    /// cancels (an alert is just dismissed), other keys edit the prompt field.
    pub fn key(&mut self, key: Key, m: Modifiers, text: Option<&str>) -> DialogInput {
        match key {
            Key::Named(NamedKey::Enter) => DialogInput::Reply(self.accept()),
            Key::Named(NamedKey::Escape) => {
                DialogInput::Reply(if self.can_cancel() && self.decline.is_none() {
                    Dialog::cancel()
                } else {
                    self.accept()
                })
            }
            _ => match self.field_mut().map(|f| f.edit_key(key, m, text, None)) {
                Some(Edit::Handled) => DialogInput::Edited,
                Some(Edit::Copy(s)) => DialogInput::Copy(s),
                Some(Edit::Paste) => DialogInput::Paste,
                Some(Edit::Unhandled) | None => DialogInput::Ignored,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(kind: DialogKind, message: &str, default_text: &str) -> DialogRequest {
        DialogRequest {
            kind,
            message: message.into(),
            default_text: default_text.into(),
        }
    }

    const NONE: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
    };

    fn enter() -> Key {
        Key::Named(NamedKey::Enter)
    }

    fn escape() -> Key {
        Key::Named(NamedKey::Escape)
    }

    #[test]
    fn alert_and_confirm_replies() {
        let mut a = Dialog::new(req(DialogKind::Alert, "hi", ""), "a.test".into());
        assert!(a.field().is_none() && !a.can_cancel());
        assert_eq!(
            a.key(Key::Character('x'), NONE, Some("x")),
            DialogInput::Ignored
        );
        let ok = DialogInput::Reply(DialogReply {
            accepted: true,
            text: None,
        });
        assert_eq!(a.key(enter(), NONE, None), ok);
        assert_eq!(
            a.key(escape(), NONE, None),
            ok,
            "an alert is only dismissed"
        );

        let mut c = Dialog::new(req(DialogKind::Confirm, "sure?", ""), "a.test".into());
        assert_eq!(c.key(enter(), NONE, None), ok);
        assert_eq!(
            c.key(escape(), NONE, None),
            DialogInput::Reply(Dialog::cancel())
        );
    }

    #[test]
    fn prompt_edits_its_field() {
        let mut p = Dialog::new(req(DialogKind::Prompt, "name?", "anon"), "a.test".into());
        assert_eq!(
            p.field().unwrap().selected_text(),
            "anon",
            "default selected"
        );
        assert_eq!(
            p.key(Key::Character('B'), NONE, Some("B")),
            DialogInput::Edited
        );
        assert_eq!(
            p.key(Key::Character('o'), NONE, Some("o")),
            DialogInput::Edited
        );
        p.key(Key::Named(NamedKey::Backspace), NONE, None);
        p.key(Key::Character('b'), NONE, Some("b"));
        let ctrl = Modifiers { ctrl: true, ..NONE };
        p.key(Key::Character('a'), ctrl, None);
        assert_eq!(
            p.key(Key::Character('c'), ctrl, None),
            DialogInput::Copy("Bb".into())
        );
        assert_eq!(p.key(Key::Character('v'), ctrl, None), DialogInput::Paste);
        assert_eq!(
            p.key(enter(), NONE, None),
            DialogInput::Reply(DialogReply {
                accepted: true,
                text: Some("Bb".into())
            })
        );
        assert_eq!(
            p.key(escape(), NONE, None),
            DialogInput::Reply(Dialog::cancel()),
            "a cancelled prompt returns null"
        );
    }

    #[test]
    fn leaving_asks_in_the_browsers_words() {
        let leave = |reload| req(DialogKind::Leave { reload }, "Free money!", "");
        let mut d = Dialog::new(leave(false), "a.test".into());
        assert_eq!((d.title(), d.accept_label()), ("Leave site?", "Leave"));
        assert_eq!(d.message(), "Changes you made may not be saved.");
        assert!(d.can_cancel() && d.field().is_none());
        assert_eq!(
            d.key(escape(), NONE, None),
            DialogInput::Reply(Dialog::cancel())
        );
        let d = Dialog::new(leave(true), "a.test".into());
        assert_eq!((d.title(), d.accept_label()), ("Reload site?", "Reload"));
    }

    #[test]
    fn long_messages_are_cut() {
        let d = Dialog::new(
            req(DialogKind::Alert, &"x".repeat(5_000), ""),
            "a.test".into(),
        );
        assert_eq!(d.message().chars().count(), MAX_MESSAGE_CHARS + 1);
        assert!(d.message().ends_with('…'));
    }
}
