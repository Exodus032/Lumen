//! Address autofill on the engine side (Chrome's `AutofillAgent` for
//! address profiles): which part of an address a field stands for, by its
//! `autocomplete` token or, in a form with at least three such fields, by
//! its type, name, id, placeholder and label; what a submitted form says
//! about an address; and which fields a chosen address fills. Payment
//! fields are recognised only to leave them alone.

use lumen_common::address::{Address, AddressField};
use lumen_common::autofill::is_sensitive_number;
use lumen_common::dom::{Document, NodeId};
use lumen_common::forms::InputType;

use crate::autofill::{autocomplete_off, autocomplete_tokens};
use crate::forms::{self, Kind};

/// Kinds of address fields a form needs before fields without an
/// `autocomplete` token count, and before a submission is worth saving
/// (Chrome's `kMinRequiredFieldsForHeuristics` and `…ForUpload`).
const MIN_FIELDS: usize = 3;

/// Longest value saved.
const MAX_VALUE_LEN: usize = 200;

/// Words (lower case, letters and digits only) that name a field, most
/// specific first; `None`: not an address field although a later word would
/// match.
const WORDS: &[(&[&str], Option<AddressField>)] = &[
    (
        &[
            "cardholder",
            "cardname",
            "cardnumber",
            "creditcard",
            "nameoncard",
            "ccname",
            "ccnumber",
            "cvc",
            "cvv",
            "iban",
            "username",
            "userid",
            "nickname",
            "displayname",
            "filename",
            "hostname",
            "domainname",
            "password",
            "coupon",
            "search",
            "ipaddress",
            "webaddress",
            "statement",
            "capacity",
        ],
        None,
    ),
    (&["email", "mailaddress"], Some(AddressField::Email)),
    // (Before the words `fname` and `lname`, which are in it.)
    (&["fullname", "yourname"], Some(AddressField::FullName)),
    (
        &["phone", "telefon", "mobilenumber", "telnumber"],
        Some(AddressField::Tel),
    ),
    (
        &["firstname", "givenname", "fname", "forename", "vorname"],
        Some(AddressField::GivenName),
    ),
    (
        &["lastname", "familyname", "lname", "surname", "nachname"],
        Some(AddressField::FamilyName),
    ),
    (
        &["company", "organization", "organisation"],
        Some(AddressField::Organization),
    ),
    (
        &[
            "address2",
            "addressline2",
            "addr2",
            "street2",
            "line2",
            "apartment",
            "aptsuite",
        ],
        Some(AddressField::Line2),
    ),
    (
        &["zip", "postal", "postcode", "plz"],
        Some(AddressField::PostalCode),
    ),
    (&["city", "town", "locality"], Some(AddressField::City)),
    (&["country"], Some(AddressField::Country)),
    (&["state", "province", "region"], Some(AddressField::Region)),
    (
        &[
            "street",
            "address1",
            "addressline1",
            "addr1",
            "line1",
            "address",
        ],
        Some(AddressField::Line1),
    ),
];

fn words(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// What `text` (a name, id, placeholder or label) names: the outer `None`
/// means nothing known.
fn named(text: &str) -> Option<Option<AddressField>> {
    let w = words(text);
    match w.as_str() {
        "" => return None,
        "name" => return Some(Some(AddressField::FullName)),
        "tel" | "mobile" => return Some(Some(AddressField::Tel)),
        _ => {}
    }
    WORDS
        .iter()
        .find(|(list, _)| list.iter().any(|k| w.contains(k)))
        .map(|&(_, f)| f)
}

/// Whether `el` asks for a payment card: nothing typed there is remembered,
/// also not what does not look like a card number (security code, expiry).
pub(crate) fn is_payment(doc: &Document, el: NodeId) -> bool {
    const CARD: [&str; 12] = [
        "cardholder",
        "cardname",
        "cardnumber",
        "cardno",
        "cardexp",
        "creditcard",
        "nameoncard",
        "ccnumber",
        "ccexp",
        "cvc",
        "cvv",
        "securitycode",
    ];
    if autocomplete_tokens(doc, el)
        .iter()
        .any(|t| t.starts_with("cc-"))
    {
        return true;
    }
    doc.element(el).is_some_and(|e| {
        ["name", "id"]
            .into_iter()
            .filter_map(|a| e.attr(a))
            .map(words)
            .any(|w| CARD.iter().any(|c| w.contains(c)))
    })
}

/// Whether the user can edit `el` and it may hold an address value.
fn eligible(doc: &Document, el: NodeId) -> bool {
    let kind = matches!(
        forms::kind(doc, el),
        Some(
            Kind::Select
                | Kind::Textarea
                | Kind::Input(InputType::Text | InputType::Tel | InputType::Email)
        )
    );
    kind && !forms::is_disabled(doc, el)
        && !doc
            .element(el)
            .is_none_or(|e| e.has_attr("readonly") || e.has_attr("multiple"))
}

/// The field by its own `autocomplete` token.
fn declared(doc: &Document, el: NodeId) -> Option<AddressField> {
    AddressField::from_token(autocomplete_tokens(doc, el).last()?)
}

fn guessed(doc: &Document, el: NodeId) -> Option<AddressField> {
    let tokens = autocomplete_tokens(doc, el);
    if tokens.iter().any(|t| t != "on") {
        // Another purpose (`cc-number`, `one-time-code`, `username`).
        return None;
    }
    match forms::kind(doc, el) {
        Some(Kind::Input(InputType::Email)) => return Some(AddressField::Email),
        Some(Kind::Input(InputType::Tel)) => return Some(AddressField::Tel),
        _ => {}
    }
    let e = doc.element(el)?;
    let label = || {
        let id = e.id();
        doc.ancestors(el)
            .find(|&n| doc.element(n).is_some_and(|x| x.is("label")))
            .or_else(|| {
                let id = id?;
                doc.elements_by_tag("label")
                    .find(|&l| doc.element(l).and_then(|x| x.attr("for")) == Some(id))
            })
            .map(|l| doc.text_content(l))
    };
    ["name", "id", "placeholder", "aria-label"]
        .into_iter()
        .filter_map(|a| e.attr(a))
        .find_map(named)
        .or_else(|| label().and_then(|l| named(&l)))
        .flatten()
}

/// The address fields among the controls of the form around `anchor` (or
/// among the document's form-less ones).
pub(crate) fn fields(doc: &Document, anchor: NodeId) -> Vec<(NodeId, AddressField)> {
    let controls: Vec<NodeId> = match forms::form_owner(doc, anchor) {
        Some(form) => forms::form_elements(doc, form),
        None => ["input", "select", "textarea"]
            .iter()
            .flat_map(|t| doc.elements_by_tag(t))
            .filter(|&n| forms::form_owner(doc, n).is_none())
            .collect(),
    };
    let controls: Vec<NodeId> = controls
        .into_iter()
        .filter(|&n| eligible(doc, n) && !autocomplete_off(doc, n))
        .collect();
    let mut found: Vec<(NodeId, AddressField)> = Vec::new();
    let mut kinds: Vec<AddressField> = Vec::new();
    for &n in &controls {
        if let Some(f) = declared(doc, n).or_else(|| guessed(doc, n)) {
            found.push((n, f));
            if !kinds.contains(&f) {
                kinds.push(f);
            }
        }
    }
    if kinds.len() < MIN_FIELDS {
        found.retain(|&(n, _)| declared(doc, n).is_some());
    }
    found
}

/// The address a submitted `form` holds; empty when it is too little to
/// save.
pub(crate) fn submitted(doc: &Document, form: NodeId) -> Address {
    let mut address = Address::default();
    // `anchor` is any control of the form.
    let Some(&first) = forms::form_elements(doc, form).first() else {
        return address;
    };
    if forms::form_owner(doc, first) != Some(form) {
        return address;
    }
    for (n, field) in fields(doc, first) {
        let value = if forms::kind(doc, n) == Some(Kind::Select) {
            forms::options(doc, n)
                .into_iter()
                .find(|&o| forms::is_selected(doc, o))
                .filter(|&o| !forms::option_value(doc, o).is_empty())
                .map(|o| forms::option_label(doc, o))
                .unwrap_or_default()
        } else {
            forms::raw_value(doc, n).into_owned()
        };
        let value = value.trim();
        if value.len() <= MAX_VALUE_LEN && !is_sensitive_number(value) {
            address.add(field, value.to_owned());
        }
    }
    if address.len() < MIN_FIELDS {
        return Address::default();
    }
    address
}

/// What a chosen address puts into one field.
pub(crate) enum Put {
    Text(String),
    Option(NodeId),
}

/// What `address` puts into field `el`, which stands for `field`.
pub(crate) fn put(
    doc: &Document,
    el: NodeId,
    field: AddressField,
    address: &Address,
) -> Option<Put> {
    let value = address.get(field)?;
    match forms::kind(doc, el)? {
        Kind::Select => {
            let want = words(&value);
            forms::options(doc, el)
                .into_iter()
                .find(|&o| {
                    !forms::is_disabled(doc, o)
                        && (words(&forms::option_label(doc, o)) == want
                            || words(&forms::option_value(doc, o)) == want)
                })
                .map(Put::Option)
        }
        Kind::Textarea => Some(Put::Text(value)),
        _ => Some(Put::Text(value.replace('\n', ", "))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_address_fields_are_recognised() {
        let field = |s| named(s).flatten();
        assert_eq!(field("billing_first-name"), Some(AddressField::GivenName));
        assert_eq!(field("shipping[address_2]"), Some(AddressField::Line2));
        assert_eq!(field("Street address"), Some(AddressField::Line1));
        assert_eq!(field("ZIP / Postal code"), Some(AddressField::PostalCode));
        assert_eq!(field("e-mail"), Some(AddressField::Email));
        assert_eq!(field("email_address"), Some(AddressField::Email));
        assert_eq!(field("name"), Some(AddressField::FullName));
        assert_eq!(field("fullname"), Some(AddressField::FullName));
        for other in ["username", "name on card", "cc-number", "q", "comment"] {
            assert_eq!(field(other), None, "{other}");
        }
    }
}
