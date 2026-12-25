//! The "Save address?" / "Update address?" bubble (Chrome's address prompt)
//! without a window: which addresses wait for their form's navigation
//! ([`AddressFlow`]), what the bubble shows, its form for corrections and
//! where its parts are. `app_address` glues it to the window, `chrome`
//! draws it.

use lumen_common::address::{Address, AddressField};
use lumen_common::msg::TabId;
use lumen_common::{Point, Rect};

use crate::addresses::{self, AddressOffer};
use crate::omnibox::Omnibox;

/// Bubble width.
pub const WIDTH: f32 = 360.0;
const PAD: f32 = 16.0;
const TITLE_H: f32 = 44.0;
/// A line of the address, and the muted line below one that changes.
const LINE_H: f32 = 24.0;
const BEFORE_H: f32 = 18.0;
/// A field of the form with the gap below it.
const FIELD_H: f32 = 28.0;
const FIELD_STEP: f32 = 32.0;
const LABEL_W: f32 = 112.0;
const BUTTON_H: f32 = 32.0;
/// Room for the buttons, with the padding around them.
const FOOTER_H: f32 = BUTTON_H + 2.0 * PAD;
/// The line above the buttons saying what is missing.
const PROBLEM_H: f32 = 24.0;

/// The fields of the form, in the order an envelope has them.
pub const FORM: [(AddressField, &str); 10] = [
    (AddressField::FullName, "Name"),
    (AddressField::Organization, "Organization"),
    (AddressField::Line1, "Street address"),
    (AddressField::Line2, "Apt, suite, etc."),
    (AddressField::City, "City"),
    (AddressField::Region, "State or region"),
    (AddressField::PostalCode, "Postal code"),
    (AddressField::Country, "Country"),
    (AddressField::Tel, "Phone"),
    (AddressField::Email, "Email"),
];

/// Addresses submitted by tabs whose navigation is not finished: like the
/// password offer, the question comes when the next page is there, and not
/// at all when it fails.
#[derive(Debug, Default)]
pub struct AddressFlow {
    pending: Vec<Pending>,
}

#[derive(Debug)]
struct Pending {
    tab: TabId,
    origin: String,
    offer: AddressOffer,
    committed: bool,
    loaded: bool,
}

impl AddressFlow {
    pub fn submitted(&mut self, tab: TabId, origin: &str, offer: AddressOffer) {
        self.failed(tab);
        if !matches!(offer, AddressOffer::Nothing) {
            self.pending.push(Pending {
                tab,
                origin: origin.to_owned(),
                offer,
                committed: false,
                loaded: false,
            });
        }
    }

    #[cfg(test)]
    fn has(&self, tab: TabId) -> bool {
        self.pending.iter().any(|p| p.tab == tab)
    }

    /// `tab` shows a new document: the form's next page, or the one after
    /// it, which nothing is asked on any more.
    pub fn committed(&mut self, tab: TabId) {
        self.pending.retain(|p| p.tab != tab || !p.committed);
        for p in self.pending.iter_mut().filter(|p| p.tab == tab) {
            p.committed = true;
        }
    }

    pub fn load_finished(&mut self, tab: TabId) {
        for p in self.pending.iter_mut().filter(|p| p.tab == tab) {
            p.loaded = p.committed;
        }
    }

    pub fn failed(&mut self, tab: TabId) {
        self.pending.retain(|p| p.tab != tab);
    }

    pub fn sweep(&mut self, exists: impl Fn(TabId) -> bool) {
        self.pending.retain(|p| exists(p.tab));
    }

    /// The bubble to show in `tab` now.
    pub fn take(&mut self, tab: TabId) -> Option<AddressBubble> {
        let i = self.pending.iter().position(|p| p.tab == tab && p.loaded)?;
        let p = self.pending.remove(i);
        AddressBubble::new(tab, p.origin, p.offer)
    }
}

/// An answer to the bubble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressAnswer {
    /// Save or Update (also of the form).
    Save,
    /// Open the form.
    Edit,
    /// "No thanks".
    No,
    /// "Never for this site".
    Never,
    /// ✕ or a click elsewhere: back to the omnibox icon; the form's Cancel:
    /// back to the question.
    Dismiss,
}

/// A line of the address as the bubble shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    /// What the saved address has there, if that is something else.
    pub before: Option<String>,
}

pub struct AddressBubble {
    pub tab: TabId,
    pub origin: String,
    /// What Save stores.
    pub address: Address,
    /// The saved address it replaces.
    pub saved: Option<Address>,
    /// Shown open (else only the omnibox icon is left).
    pub open: bool,
    pub form: Option<Form>,
}

/// The form for corrections.
pub struct Form {
    pub fields: Vec<Omnibox>,
    pub focused: Option<usize>,
    /// First field shown (a low window does not have room for all).
    pub top: usize,
    /// Why it was not saved.
    pub problem: Option<&'static str>,
}

/// Every line of `address` that is not empty.
fn lines(address: &Address) -> Vec<(u8, String)> {
    use AddressField as F;
    let join = |fields: &[F], sep: &str| {
        let values: Vec<String> = fields.iter().filter_map(|&f| address.get(f)).collect();
        values.join(sep)
    };
    [
        join(&[F::FullName], ""),
        join(&[F::Organization], ""),
        join(&[F::Line1, F::Line2], ", "),
        join(&[F::City, F::Region, F::PostalCode], ", "),
        join(&[F::Country], ""),
        join(&[F::Tel], ""),
        join(&[F::Email], ""),
    ]
    .into_iter()
    .zip(0..)
    .filter(|(line, _)| !line.is_empty())
    .map(|(line, kind)| (kind, line))
    .collect()
}

impl AddressBubble {
    pub fn new(tab: TabId, origin: String, offer: AddressOffer) -> Option<AddressBubble> {
        let (address, saved) = match offer {
            AddressOffer::Nothing => return None,
            AddressOffer::Save(address) => (address, None),
            AddressOffer::Update { address, saved } => (address, Some(saved)),
        };
        Some(AddressBubble {
            tab,
            origin,
            address,
            saved,
            open: true,
            form: None,
        })
    }

    pub fn title(&self) -> &'static str {
        match (&self.form, &self.saved) {
            (Some(_), _) => "Edit address",
            (None, Some(_)) => "Update address?",
            (None, None) => "Save address?",
        }
    }

    /// The labels of the accepting and the declining button.
    pub fn buttons(&self) -> (&'static str, &'static str) {
        let accept = if self.saved.is_some() {
            "Update"
        } else {
            "Save"
        };
        (
            accept,
            if self.form.is_some() {
                "Cancel"
            } else {
                "No thanks"
            },
        )
    }

    pub fn lines(&self) -> Vec<Line> {
        let old = self.saved.as_ref().map(lines);
        lines(&self.address)
            .into_iter()
            .map(|(kind, text)| {
                let before = old
                    .iter()
                    .flatten()
                    .find(|(k, before)| *k == kind && *before != text)
                    .map(|(_, before)| before.clone());
                Line { text, before }
            })
            .collect()
    }

    /// Open the form with the caret in its first field.
    pub fn edit(&mut self) {
        let fields = FORM
            .iter()
            .map(|&(field, _)| {
                let mut f = Omnibox::new();
                f.focus(&self.address.get(field).unwrap_or_default());
                f.end(false);
                f
            })
            .collect();
        self.form = Some(Form {
            fields,
            focused: Some(0),
            top: 0,
            problem: None,
        });
    }

    /// Take the form's values over; `false` when they are no address (the
    /// form says why).
    pub fn commit_form(&mut self) -> bool {
        let Some(form) = &mut self.form else {
            return true;
        };
        let mut address = self.address.clone();
        for ((field, _), value) in FORM.iter().zip(&form.fields) {
            address.replace(*field, value.text().trim());
        }
        form.problem = addresses::problem(&address);
        if form.problem.is_some() {
            return false;
        }
        self.address = address;
        self.form = None;
        true
    }

    /// `lumen-address-bubble: save|update <origin>` (no values).
    pub fn marker(&self) -> String {
        format!(
            "lumen-address-bubble: {} {}",
            if self.saved.is_some() {
                "update"
            } else {
                "save"
            },
            self.origin
        )
    }
}

impl Form {
    /// The next (or previous) field takes the keys, round and round.
    pub fn step(&mut self, back: bool) {
        let n = self.fields.len();
        self.focused = Some(match self.focused {
            None => 0,
            Some(i) if back => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
        });
        if let Some(field) = self.focused.and_then(|i| self.fields.get_mut(i)) {
            field.select_all();
        }
    }
}

// Personal data stays out of debug output.

impl std::fmt::Debug for AddressBubble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddressBubble")
            .field("tab", &self.tab)
            .field("origin", &self.origin)
            .field("update", &self.saved.is_some())
            .field("open", &self.open)
            .field("form", &self.form.is_some())
            .finish_non_exhaustive()
    }
}

/// Parts of the open bubble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressHit {
    Close,
    Accept,
    Decline,
    /// "Never for this site".
    Never,
    Edit,
    Field(usize),
    Body,
}

/// Where the parts of the bubble are (window CSS px).
#[derive(Clone, Debug, PartialEq)]
pub struct AddressLayout {
    pub rect: Rect,
    pub title: Rect,
    pub close: Rect,
    /// The address, or no lines while its form is open.
    pub lines: Vec<Rect>,
    /// The "Edit" button (none while the form is open).
    pub edit: Option<Rect>,
    /// The form's fields in view: which one, its label and its box.
    pub fields: Vec<(usize, Rect, Rect)>,
    pub problem: Rect,
    /// Only for an address that is not saved yet.
    pub never: Option<Rect>,
    pub accept: Rect,
    pub decline: Rect,
}

impl AddressLayout {
    /// Under `icon`, right-aligned with it, in a window of `width` times
    /// `height`; `widths` are those of the accepting and declining button's
    /// and the "Never" link's labels.
    pub fn new(
        bubble: &mut AddressBubble,
        icon: Rect,
        (width, height): (f32, f32),
        widths: (f32, f32, f32),
    ) -> AddressLayout {
        let w = WIDTH.min(width - 16.0).max(200.0);
        let x = (icon.max_x() + 8.0 - w).min(width - w - 8.0).max(8.0);
        let y = icon.max_y() + 8.0;
        let left = x + PAD;
        let inner = w - 2.0 * PAD;
        let mut lines = Vec::new();
        let mut fields = Vec::new();
        let mut bottom = y + TITLE_H;
        let mut edit = None;
        if let Some(form) = &mut bubble.form {
            let problem = if form.problem.is_some() {
                PROBLEM_H
            } else {
                0.0
            };
            let room = height - 8.0 - bottom - problem - FOOTER_H;
            let shown = ((room / FIELD_STEP) as usize).clamp(1, form.fields.len());
            if let Some(i) = form.focused {
                form.top = form.top.clamp((i + 1).saturating_sub(shown), i);
            }
            form.top = form.top.min(form.fields.len() - shown);
            for i in form.top..form.top + shown {
                fields.push((
                    i,
                    Rect::new(left, bottom, LABEL_W, FIELD_H),
                    Rect::new(left + LABEL_W, bottom, inner - LABEL_W, FIELD_H),
                ));
                bottom += FIELD_STEP;
            }
        } else {
            for line in bubble.lines() {
                let h = if line.before.is_some() {
                    LINE_H + BEFORE_H
                } else {
                    LINE_H
                };
                lines.push(Rect::new(left, bottom, inner - 56.0, h));
                bottom += h;
            }
            edit = Some(Rect::new(
                // (Its label ends where the buttons do.)
                x + w - PAD - 34.0,
                y + TITLE_H - 2.0,
                48.0,
                FIELD_H,
            ));
        }
        let problem = Rect::new(left, bottom, inner, PROBLEM_H);
        if bubble.form.as_ref().is_some_and(|f| f.problem.is_some()) {
            bottom += PROBLEM_H;
        }
        let button = |right: f32, label: f32| {
            let bw = (label + 32.0).max(72.0);
            Rect::new(right - bw, bottom + PAD, bw, BUTTON_H)
        };
        let accept = button(x + w - PAD, widths.0);
        let decline = button(accept.x - 8.0, widths.1);
        let never = (bubble.form.is_none() && bubble.saved.is_none()).then(|| {
            // (Its text starts where the address does.)
            Rect::new(left - 8.0, bottom + PAD, widths.2 + 16.0, BUTTON_H)
        });
        AddressLayout {
            rect: Rect::new(x, y, w, bottom + FOOTER_H - y),
            title: Rect::new(left, y + 12.0, inner - 32.0, 28.0),
            close: Rect::new(x + w - 40.0, y + 12.0, 28.0, 28.0),
            lines,
            edit,
            fields,
            problem,
            never,
            accept,
            decline,
        }
    }

    pub fn hit(&self, p: Point) -> Option<AddressHit> {
        if !self.rect.contains(p) {
            return None;
        }
        let in_part = |r: &Option<Rect>| r.is_some_and(|r| r.contains(p));
        Some(if self.close.contains(p) {
            AddressHit::Close
        } else if self.accept.contains(p) {
            AddressHit::Accept
        } else if self.decline.contains(p) {
            AddressHit::Decline
        } else if in_part(&self.never) {
            AddressHit::Never
        } else if in_part(&self.edit) {
            AddressHit::Edit
        } else {
            let field = self.fields.iter().find(|(_, _, r)| r.contains(p));
            field.map_or(AddressHit::Body, |&(i, _, _)| AddressHit::Field(i))
        })
    }

    /// The text area inside a field's box.
    pub fn field_area(r: Rect) -> Rect {
        Rect::new(
            r.x + 8.0,
            r.y + 1.0,
            (r.width - 16.0).max(1.0),
            r.height - 2.0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(values: &[(&str, &str)]) -> Address {
        let mut a = Address::default();
        for (token, value) in values {
            a.add(AddressField::from_token(token).unwrap(), (*value).into());
        }
        a
    }

    fn ada() -> Address {
        address(&[
            ("given-name", "Ada"),
            ("family-name", "Lovelace"),
            ("address-line1", "12 Dock St"),
            ("address-line2", "Flat 3"),
            ("address-level2", "London"),
            ("postal-code", "E1 6AN"),
            ("tel", "020 7946 0958"),
        ])
    }

    fn bubble(offer: AddressOffer) -> AddressBubble {
        AddressBubble::new(TabId(1), "https://shop.test".into(), offer).unwrap()
    }

    #[test]
    fn the_question_waits_for_the_next_page() {
        let (a, b) = (TabId(1), TabId(2));
        let offer = || AddressOffer::Save(ada());
        let mut flow = AddressFlow::default();
        flow.submitted(a, "https://shop.test", offer());
        flow.load_finished(a);
        assert!(flow.take(a).is_none(), "the old page's load");
        flow.committed(a);
        assert!(flow.take(a).is_none(), "not before it is loaded");
        flow.load_finished(a);
        assert!(flow.take(b).is_none());
        let shown = flow.take(a).expect("the question");
        assert_eq!(
            shown.marker(),
            "lumen-address-bubble: save https://shop.test"
        );
        assert!(flow.take(a).is_none(), "asked once");
        // The page did not come, went on to another, or the tab is gone.
        flow.submitted(a, "https://shop.test", offer());
        flow.failed(a);
        assert!(!flow.has(a));
        flow.submitted(a, "https://shop.test", offer());
        flow.committed(a);
        flow.committed(a);
        assert!(!flow.has(a));
        flow.submitted(a, "https://shop.test", offer());
        flow.submitted(b, "https://shop.test", offer());
        flow.sweep(|t| t == b);
        assert!(!flow.has(a) && flow.has(b));
        flow.submitted(b, "https://shop.test", AddressOffer::Nothing);
        assert!(!flow.has(b), "the last form counts");
    }

    #[test]
    fn an_update_shows_what_changes() {
        let mut new = ada();
        new.replace(AddressField::Tel, "020 7946 0000");
        let b = bubble(AddressOffer::Update {
            address: new,
            saved: ada(),
        });
        assert_eq!(b.title(), "Update address?");
        assert_eq!(b.buttons(), ("Update", "No thanks"));
        let lines: Vec<(String, Option<String>)> =
            b.lines().into_iter().map(|l| (l.text, l.before)).collect();
        let same = |s: &str| (s.to_owned(), None);
        assert_eq!(
            lines,
            [
                same("Ada Lovelace"),
                same("12 Dock St, Flat 3"),
                same("London, E1 6AN"),
                ("020 7946 0000".into(), Some("020 7946 0958".into())),
            ]
        );
        assert!(!format!("{b:?}").contains("Ada"));
    }

    #[test]
    fn the_form_corrects_the_address_and_names_what_is_missing() {
        let mut b = bubble(AddressOffer::Save(ada()));
        b.edit();
        assert_eq!(b.buttons(), ("Save", "Cancel"));
        let form = b.form.as_mut().unwrap();
        let city = FORM
            .iter()
            .position(|(f, _)| *f == AddressField::City)
            .unwrap();
        form.fields[city].focus(" ");
        assert!(!b.commit_form());
        let form = b.form.as_mut().unwrap();
        assert_eq!(form.problem, Some("Enter a city"));
        form.fields[city].focus("Bristol");
        form.fields[0].focus("Ada King");
        assert!(b.commit_form() && b.form.is_none());
        assert_eq!(b.address.get(AddressField::City).unwrap(), "Bristol");
        assert_eq!(b.address.get(AddressField::FamilyName).unwrap(), "King");
        // Tab goes round.
        b.edit();
        let form = b.form.as_mut().unwrap();
        form.step(true);
        assert_eq!(form.focused, Some(FORM.len() - 1));
        form.step(false);
        assert_eq!(form.focused, Some(0));
    }

    #[test]
    fn parts_are_hit_where_they_are_and_stay_in_the_window() {
        let icon = Rect::new(900.0, 44.0, 28.0, 28.0);
        let mut b = bubble(AddressOffer::Save(ada()));
        let place =
            |b: &mut AddressBubble, size| AddressLayout::new(b, icon, size, (30., 65., 105.));
        let mid = |r: Rect| Point::new(r.x + r.width / 2.0, r.y + r.height / 2.0);
        let l = place(&mut b, (1000.0, 700.0));
        assert_eq!(l.hit(mid(l.accept)), Some(AddressHit::Accept));
        assert_eq!(l.hit(mid(l.decline)), Some(AddressHit::Decline));
        assert_eq!(l.hit(mid(l.never.unwrap())), Some(AddressHit::Never));
        assert_eq!(l.hit(mid(l.edit.unwrap())), Some(AddressHit::Edit));
        assert_eq!(l.hit(mid(l.close)), Some(AddressHit::Close));
        assert_eq!(l.hit(mid(l.lines[0])), Some(AddressHit::Body));
        assert_eq!(l.hit(Point::new(1.0, 1.0)), None);
        assert!(l.never.unwrap().max_x() <= l.decline.x, "no overlap");
        assert_eq!(l.lines.len(), 4);

        b.edit();
        let l = place(&mut b, (1000.0, 700.0));
        assert_eq!(l.fields.len(), FORM.len());
        assert_eq!(l.hit(mid(l.fields[3].2)), Some(AddressHit::Field(3)));
        assert!(l.edit.is_none() && l.never.is_none());
        // A low, narrow window: the focused field and the buttons are in it.
        b.form.as_mut().unwrap().focused = Some(8);
        let l = place(&mut b, (340.0, 360.0));
        assert!(l.rect.max_y() <= 360.0 && l.rect.x >= 0.0 && l.rect.max_x() <= 340.0);
        assert!(l.fields.iter().any(|f| f.0 == 8));
        assert!(l.accept.max_y() < l.rect.max_y());
    }
}
