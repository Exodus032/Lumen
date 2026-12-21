//! Form autofill protocol (Chrome's datalist dropdown, "Autocomplete
//! entries" and the password manager): what the engine reports about the
//! focused text field and submitted forms ([`AutofillEvent`]), and how the
//! shell fills fields ([`AutofillCommand`]). The engine knows the DOM
//! (field kind, datalist options, login forms); the shell owns the profile
//! stores (entries, credentials) and draws the suggestion list.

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
    /// The current value (the typed prefix).
    pub value: String,
    /// Autocomplete entries may be offered (a text-like field with a name,
    /// not a password, no `autocomplete=off` on it or its form).
    pub entries: bool,
    /// Datalist options, already filtered the way Chrome filters them.
    pub datalist: Vec<DatalistOption>,
    /// The field belongs to a login form.
    pub login: Option<LoginRole>,
    pub trigger: Trigger,
}

/// A credential typed into a submitted login form.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// The document has a login form (first seen after `DOMContentLoaded`
    /// or `load`): the shell may answer [`AutofillCommand::FillLogin`].
    LoginForm {
        origin: String,
    },
}

/// Shell → engine.
#[derive(Clone, Debug, PartialEq)]
pub enum AutofillCommand {
    /// The user chose a suggestion for the field of query `token`: fill it
    /// with `value` (`keydown`, `input`, `change`, `keyup` as plain events,
    /// like Chrome's `SetAutofillValue`).
    Accept {
        token: u64,
        value: String,
        fill: Fill,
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fill {
    /// A datalist option: the field is not marked autofilled.
    Datalist,
    /// An autocomplete entry: the field shows the autofill highlight.
    Entry,
    /// A saved credential: `value` is the username, filled into the form's
    /// username field, and this into its password field (both highlighted).
    Credential { password: String },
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
