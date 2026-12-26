//! Form autofill protocol (Chrome's datalist dropdown, "Autocomplete
//! entries" and the password manager): what the engine reports about the
//! focused text field and submitted forms ([`AutofillEvent`]), and how the
//! shell fills fields ([`AutofillCommand`]). The engine knows the DOM
//! (field kind, datalist options, login forms); the shell owns the profile
//! stores (entries, credentials) and draws the suggestion list.

use crate::address::{Address, AddressField};
use crate::geom::Rect;

/// One `<datalist>` option offered for the focused field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatalistOption {
    pub value: String,
    /// The option's label when it differs from the value (Chrome's second
    /// line), else empty.
    pub label: String,
}

/// The part a field plays in a login form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginRole {
    Username,
    /// A current (`autocomplete=current-password` or unmarked) password.
    Password,
    /// `autocomplete=new-password` (sign-up / change forms): never filled
    /// from saved credentials.
    NewPassword,
}

/// What made the engine ask for suggestions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// A press on the focused field (or the press that focused it).
    Click,
    /// The user edited the value.
    Typing,
    /// ↓/↑ or Alt+↓ in the field while no list was shown.
    Key,
    /// The datalist changed while a list is open: update it only (never
    /// reopens a list the shell closed).
    Refresh,
}

/// The focused text field wants suggestions (Chrome's
/// `AutofillAgent::ShowSuggestions`).
#[derive(Clone, Debug, PartialEq)]
pub struct AutofillQuery {
    /// Names this field's focus session; [`AutofillCommand::Accept`] echoes
    /// it (stale answers are ignored).
    pub token: u64,
    /// The field's border box, document px; the list opens below it.
    pub anchor: Rect,
    /// The document's origin (`https://example.com`), credential key.
    pub origin: String,
    /// The field's name (`name`, else `id`): the autocomplete-entry key.
    pub name: String,
    /// The current value (the typed prefix); always empty for password
    /// fields, whose text never leaves the engine this way.
    pub value: String,
    /// Autocomplete entries may be offered (a text-like field with a name,
    /// not a password, no `autocomplete=off` on it or its form).
    pub entries: bool,
    /// Datalist options, already filtered the way Chrome filters them.
    pub datalist: Vec<DatalistOption>,
    /// The field belongs to a login form.
    pub login: Option<LoginRole>,
    /// The part of an address the field stands for.
    pub address: Option<AddressField>,
    pub trigger: Trigger,
}

/// A credential typed into a submitted login form.
#[derive(Clone, PartialEq, Eq)]
pub struct SubmittedCredential {
    /// May be empty (password-only forms).
    pub username: String,
    pub password: String,
    /// The password came from a `new-password` field (sign-up/change).
    pub new_password: bool,
}

/// A form was submitted (by the user or `form.submit()`) towards a
/// navigation.
#[derive(Clone, Debug, PartialEq)]
pub struct SubmittedForm {
    pub origin: String,
    /// `(field name, value)` pairs worth remembering as autocomplete
    /// entries: text-like fields with a name and a non-empty value, not
    /// passwords, not `autocomplete=off`, nothing that looks like a card or
    /// social security number.
    pub entries: Vec<(String, String)>,
    pub credential: Option<SubmittedCredential>,
    /// The address or contact details the user submitted (empty: none, or
    /// too little to save).
    pub address: Address,
}

/// Engine → shell.
#[derive(Clone, Debug, PartialEq)]
pub enum AutofillEvent {
    /// Show (or update) suggestions for the focused field.
    Query(AutofillQuery),
    /// Hide the list (blur, field removed, Escape in the page's own
    /// handling, document gone).
    Hide,
    Submitted(SubmittedForm),
    /// A sign-in done by script without a navigation (fetch/XHR, then the
    /// password form went away or the URL changed by `pushState`), after
    /// the user submitted it: offer to save at once.
    ScriptLogin {
        origin: String,
        credential: SubmittedCredential,
    },
    /// The document has a login form (first seen after `DOMContentLoaded`
    /// or `load`): the shell may answer [`AutofillCommand::FillLogin`].
    LoginForm {
        origin: String,
    },
}

/// Shell → engine.
#[derive(Clone, PartialEq)]
pub enum AutofillCommand {
    /// The user chose a suggestion for the field of query `token`: fill it
    /// with `value` (`keydown`, `input`, `change`, `keyup` as plain events,
    /// like Chrome's `SetAutofillValue`). `origin` is the query's: a
    /// document of another origin (tokens are per document) ignores it.
    Accept {
        origin: String,
        token: u64,
        value: String,
        fill: Fill,
    },
    /// Show what `Accept` of `value` and `fill` would do without doing it
    /// (a suggestion under the pointer or the highlight): the fields draw
    /// the values, script cannot read them. `None`: end the preview.
    Preview {
        origin: String,
        token: u64,
        fill: Option<(String, Fill)>,
    },
    /// Fill the login forms of a document of `origin` with the one saved
    /// credential (Chrome's fill on page load). Until the user interacts
    /// with the page, script reads `""` for the filled values.
    FillLogin {
        origin: String,
        username: String,
        password: String,
    },
}

/// Where an accepted suggestion came from.
#[derive(Clone, PartialEq, Eq)]
pub enum Fill {
    /// A datalist option: the field is not marked autofilled.
    Datalist,
    /// An autocomplete entry: the field shows the autofill highlight.
    Entry,
    /// A saved credential: `value` is the username, filled into the form's
    /// username field, and this into its password field (both highlighted).
    Credential { password: String },
    /// A saved address: every empty address field of the form is filled.
    Address(Address),
    /// A password made up for a new account: `value` goes into every field for
    /// the new password.
    NewPassword,
}

/// Credentials never reach debug output.
const REDACTED: &str = "<redacted>";

impl std::fmt::Debug for SubmittedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmittedCredential")
            .field("username", &REDACTED)
            .field("password", &REDACTED)
            .field("new_password", &self.new_password)
            .finish()
    }
}

impl std::fmt::Debug for Fill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fill::Datalist => f.write_str("Datalist"),
            Fill::Entry => f.write_str("Entry"),
            Fill::Credential { .. } => f.write_str("Credential"),
            Fill::Address(_) => f.write_str("Address"),
            Fill::NewPassword => f.write_str("NewPassword"),
        }
    }
}

impl std::fmt::Debug for AutofillCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AutofillCommand::Accept {
                origin,
                token,
                value,
                fill,
            } => {
                let shown = match fill {
                    Fill::Credential { .. } | Fill::Address(_) | Fill::NewPassword => REDACTED,
                    Fill::Datalist | Fill::Entry => value,
                };
                f.debug_struct("Accept")
                    .field("origin", origin)
                    .field("token", token)
                    .field("value", &shown)
                    .field("fill", fill)
                    .finish()
            }
            AutofillCommand::Preview { origin, fill, .. } => f
                .debug_struct("Preview")
                .field("origin", origin)
                .field("shown", &fill.is_some())
                .finish_non_exhaustive(),
            AutofillCommand::FillLogin { origin, .. } => f
                .debug_struct("FillLogin")
                .field("origin", origin)
                .finish_non_exhaustive(),
        }
    }
}

/// Whether `value` looks like a payment card number (12–19 digits, spaces
/// or dashes allowed, Luhn-valid) or a US social security number: never
/// stored as an autocomplete entry (Chrome's `IsValidCreditCardNumber` /
/// `IsSSN` checks).
pub fn is_sensitive_number(value: &str) -> bool {
    let digits: Vec<u32> = value
        .chars()
        .filter(|c| !matches!(c, ' ' | '-'))
        .map(|c| c.to_digit(10))
        .collect::<Option<_>>()
        .unwrap_or_default();
    if digits.is_empty() {
        return false;
    }
    if digits.len() == 9 && value.trim().len() <= 11 {
        // NNN-NN-NNNN / NNNNNNNNN with a valid area and group.
        let area = digits[0] * 100 + digits[1] * 10 + digits[2];
        let group = digits[3] * 10 + digits[4];
        let serial = digits[5..].iter().fold(0, |a, d| a * 10 + d);
        return area != 0 && area != 666 && area < 900 && group != 0 && serial != 0;
    }
    if !(12..=19).contains(&digits.len()) {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| {
            if i % 2 == 1 {
                let x = d * 2;
                if x > 9 { x - 9 } else { x }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_hides_credentials() {
        let (username, password) = ("alice".to_owned(), "hunter2".to_owned());
        let submitted = SubmittedCredential {
            username: username.clone(),
            password: password.clone(),
            new_password: false,
        };
        let state = crate::forms::ControlState {
            value: Some(password.clone()),
            suggested: Some(password.as_str().into()),
            ..Default::default()
        };
        for s in [
            format!("{submitted:?}"),
            format!("{state:?}"),
            format!(
                "{:?}",
                AutofillEvent::ScriptLogin {
                    origin: "https://a.test".into(),
                    credential: submitted.clone(),
                }
            ),
            format!(
                "{:?}",
                AutofillCommand::Accept {
                    origin: "https://a.test".into(),
                    token: 1,
                    value: username.clone(),
                    fill: Fill::Credential {
                        password: password.clone(),
                    },
                }
            ),
            format!(
                "{:?}",
                AutofillCommand::FillLogin {
                    origin: "https://a.test".into(),
                    username: username.clone(),
                    password: password.clone(),
                }
            ),
        ] {
            assert!(!s.contains("hunter2") && !s.contains("alice"), "{s}");
        }
    }

    #[test]
    fn card_and_ssn_numbers_are_sensitive() {
        assert!(is_sensitive_number("4111 1111 1111 1111"));
        assert!(is_sensitive_number("4111-1111-1111-1111"));
        assert!(!is_sensitive_number("4111 1111 1111 1112"), "Luhn fails");
        assert!(is_sensitive_number("123-45-6789"));
        assert!(!is_sensitive_number("000-45-6789"));
        assert!(!is_sensitive_number("12345"));
        assert!(!is_sensitive_number("alice@example.com"));
        assert!(!is_sensitive_number(""));
    }
}
