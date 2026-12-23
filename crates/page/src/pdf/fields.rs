//! Form fields: a control lies over every field on the pages shown. The
//! page's render shows its value; the control itself shows only while it
//! has the focus, so typing, choosing, the clipboard and the keyboard work
//! as in any form. A changed value goes to the worker, which writes it
//! into the file and renders the page again.

use lumen_common::display::{CornerRadii, DisplayItem};
use lumen_common::dom::NodeId;
use lumen_common::script::ScriptHost as _;
use lumen_common::style::Color;

use super::PdfView;
use super::panel::add;
use super::text::{Field, Kind, Value};
use crate::engine::Engine;
use crate::forms;
use crate::state::DocState;

/// CSS px per point at zoom 1.
const POINT: f32 = 4.0 / 3.0;
/// Chrome lays this over fields to show where they are.
const HIGHLIGHT: Color = Color::rgba(221, 228, 255, 100);

/// A control over a field.
pub(super) struct Control {
    page: usize,
    /// The field with the value the file has (or is about to have).
    field: Field,
    node: NodeId,
}

impl PdfView {
    pub(super) fn is_control(&self, node: NodeId) -> bool {
        self.controls.iter().any(|c| c.node == node)
    }

    /// Controls for the fields of the pages shown, where they are now;
    /// those of other pages go, but for the one in use.
    pub(super) fn place_fields(&mut self, st: &mut DocState) {
        let focused = st.doc.focused();
        let shown = &self.shown;
        self.controls.retain(|c| {
            let keep = shown.contains(&c.page) || focused == Some(c.node);
            if !keep {
                st.doc.detach(c.node);
            }
            keep
        });
        for page in self.shown.clone() {
            let Some(text) = self.text.page(page) else {
                continue;
            };
            for field in text.fields.iter().filter(|f| !f.read_only) {
                let known = self
                    .controls
                    .iter()
                    .position(|c| c.field.widget == field.widget);
                match known {
                    None => {
                        let node = create(st, self.panel.container, field);
                        self.controls.push(Control {
                            page,
                            field: field.clone(),
                            node,
                        });
                    }
                    // Changed through another widget of its field.
                    Some(i)
                        if self.controls[i].field.kind != field.kind
                            && focused != Some(self.controls[i].node)
                            && self.text.settled() =>
                    {
                        let c = &mut self.controls[i];
                        c.field = field.clone();
                        show(st, c.node, field);
                    }
                    Some(_) => {}
                }
            }
        }
        for c in &self.controls {
            let style = self.control_style(c);
            if st.doc.element(c.node).and_then(|e| e.attr("style")) != Some(&style) {
                st.doc.set_attribute(c.node, "style", style);
                if self.sideways(&c.field) {
                    st.doc.set_attribute(c.node, "data-turned", "");
                } else {
                    st.doc.remove_attribute(c.node, "data-turned");
                }
            }
        }
    }

    /// The text of `field` runs up or down as shown.
    fn sideways(&self, field: &Field) -> bool {
        (self.how.rotation % 180 == 90) != field.turned
    }

    fn control_style(&self, c: &Control) -> String {
        let f = &c.field;
        let r = self.page_box(c.page, (f.x0, f.x1, f.y0, f.y1));
        let unit = POINT * self.zoom;
        // Inside the field's border.
        let inset = match f.kind {
            Kind::Check { .. } => 0.0,
            _ => unit.min(r.width / 4.0).min(r.height / 4.0),
        };
        let mut style = format!(
            "left:{};top:{:.3}px;width:{:.3}px;height:{:.3}px",
            self.left(r.x + inset),
            r.y + inset,
            r.width - 2.0 * inset,
            r.height - 2.0 * inset
        );
        if self.sideways(f) {
            // Filled in upright, around the middle of the field: input and
            // carets do not follow rotated boxes.
            let (w, h) = (r.height - 2.0 * inset, r.width - 2.0 * inset);
            style += &format!(
                ";--left:{};--top:{:.3}px;--width:{w:.3}px;--height:{h:.3}px",
                self.left(r.x + (r.width - w) / 2.0),
                r.y + (r.height - h) / 2.0
            );
        }
        if !matches!(
            f.kind,
            Kind::Check { .. } | Kind::Choice { combo: true, .. }
        ) {
            let [red, green, blue] = f.style.color;
            style += &format!(
                ";padding:0 {inset:.3}px;color:rgb({red},{green},{blue});font-size:{:.3}px;\
                 line-height:1.156;text-align:{}",
                f.style.size * unit,
                ["left", "center", "right"][usize::from(f.style.align.min(2))],
            );
        }
        style
    }

    /// Hand changed values to the worker. The text being typed waits until
    /// the field loses the focus unless `all` is set.
    pub(super) fn sync_fields(&mut self, st: &mut DocState, all: bool) {
        let focused = st.doc.focused();
        for i in 0..self.controls.len() {
            let c = &self.controls[i];
            let node = c.node;
            if !all && focused == Some(node) && matches!(c.field.kind, Kind::Text { .. }) {
                continue;
            }
            let Some(value) = changed(st, node, &c.field.kind) else {
                continue;
            };
            let c = &mut self.controls[i];
            if let Some(value) = store(&mut c.field.kind, value) {
                self.text.edit(c.field.field, value);
                self.edited = true;
            } else {
                // A radio button that stays set.
                st.set_checked(node, true);
            }
        }
    }

    /// The highlights of the fields on the pages shown.
    pub(super) fn field_highlights(&self, focused: Option<NodeId>, items: &mut Vec<DisplayItem>) {
        for &page in &self.shown {
            let Some(text) = self.text.page(page) else {
                continue;
            };
            for f in text.fields.iter().filter(|f| !f.read_only) {
                let in_use = self
                    .controls
                    .iter()
                    .any(|c| c.field.widget == f.widget && focused == Some(c.node));
                if !in_use {
                    items.push(DisplayItem::Rect {
                        rect: self.page_box(page, (f.x0, f.x1, f.y0, f.y1)),
                        color: HIGHLIGHT,
                        radii: CornerRadii::ZERO,
                    });
                }
            }
        }
    }
}

/// What a control has that its field has not.
enum Changed {
    Text(String),
    Checked(bool),
    Selected(Vec<usize>),
}

fn changed(st: &DocState, node: NodeId, kind: &Kind) -> Option<Changed> {
    let doc = &st.doc;
    match kind {
        Kind::Text { value, .. } => {
            let own = forms::raw_value(doc, node).replace("\r\n", "\n");
            (own != *value).then_some(Changed::Text(own))
        }
        Kind::Check { checked, .. } => {
            let own = forms::is_checked(doc, node);
            (own != *checked).then_some(Changed::Checked(own))
        }
        Kind::Choice { selected, .. } => {
            let own: Vec<usize> = forms::options(doc, node)
                .into_iter()
                .filter(|&o| forms::is_selected(doc, o))
                .filter_map(|o| forms::option_value(doc, o).parse().ok())
                .collect();
            (own != *selected).then_some(Changed::Selected(own))
        }
    }
}

/// Take over the change; the field's new value, or none if it may not
/// change that way.
fn store(kind: &mut Kind, change: Changed) -> Option<Value> {
    Some(match (kind, change) {
        (Kind::Text { value, .. }, Changed::Text(own)) => {
            value.clone_from(&own);
            Value::Text(own)
        }
        (Kind::Check { checked, on, keep }, Changed::Checked(own)) => {
            if !own && *keep {
                return None;
            }
            *checked = own;
            Value::State(if own { on.to_vec() } else { b"Off".to_vec() })
        }
        (Kind::Choice { selected, .. }, Changed::Selected(own)) => {
            selected.clone_from(&own);
            Value::Selected(own)
        }
        _ => return None,
    })
}

/// A control for `field`.
fn create(st: &mut DocState, parent: NodeId, field: &Field) -> NodeId {
    let doc = &mut st.doc;
    let label = ("aria-label", field.label.as_str());
    let off = ("autocomplete", "off");
    let node = match &field.kind {
        Kind::Text {
            multiline,
            password,
            max,
            ..
        } => {
            let name = if *multiline { "textarea" } else { "input" };
            let node = add(doc, parent, name, &[("class", "field typed"), off, label]);
            if *password && !multiline {
                doc.set_attribute(node, "type", "password");
            }
            if let Some(max) = max {
                doc.set_attribute(node, "maxlength", max.to_string());
            }
            node
        }
        Kind::Check { .. } => add(
            doc,
            parent,
            "input",
            &[("class", "field box"), ("type", "checkbox"), off, label],
        ),
        Kind::Choice {
            options,
            selected,
            combo,
            multiple,
        } => {
            let class = if *combo { "field box" } else { "field typed" };
            let node = add(doc, parent, "select", &[("class", class), off, label]);
            if !combo {
                doc.set_attribute(node, "size", options.len().max(2).to_string());
            }
            if *multiple {
                doc.set_attribute(node, "multiple", "");
            }
            // Nothing chosen yet is not the first option.
            if *combo && selected.is_empty() {
                add(doc, node, "option", &[("value", ""), ("selected", "")]);
            }
            for (i, text) in options.iter().enumerate() {
                let value = i.to_string();
                let option = add(doc, node, "option", &[("value", &value)]);
                if selected.contains(&i) {
                    doc.set_attribute(option, "selected", "");
                }
                doc.append_text(option, text);
            }
            return node;
        }
    };
    show(st, node, field);
    node
}

/// Give a control its field's value.
fn show(st: &mut DocState, node: NodeId, field: &Field) {
    match &field.kind {
        Kind::Text { value, .. } => {
            st.script_set_value(node, value);
        }
        Kind::Check { checked, .. } => st.set_checked(node, *checked),
        Kind::Choice { selected, .. } => {
            for option in forms::options(&st.doc, node) {
                let index = forms::option_value(&st.doc, option).parse::<usize>();
                let on = index.map_or(selected.is_empty(), |i| selected.contains(&i));
                st.set_checked(option, on);
            }
        }
    }
}

impl Engine {
    /// Values changed since the last turn.
    pub(super) fn pdf_sync_fields(&mut self, all: bool) {
        let Some(state) = self.state() else { return };
        state.borrow_mut().with_pdf(|view, st| {
            if !view.controls.is_empty() {
                view.sync_fields(st, all);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::text::forms::Style;
    use super::super::{Opened, viewer};
    use super::*;
    use lumen_common::fakes::NoMedia;
    use lumen_common::geom::{Rect, Size};
    use std::sync::Arc;

    /// Controls lie where their fields show, also on turned pages (input
    /// does not follow rotated boxes); there they are typed in upright.
    #[test]
    fn controls_cover_the_fields_of_turned_pages() {
        let opened = Opened {
            doc: None,
            bytes: Arc::default(),
            filename: String::new(),
        };
        let url = lumen_common::Url::parse("https://example.com/a.pdf").unwrap();
        let (doc, _, mut view) = viewer(
            &url,
            opened,
            Size::new(900.0, 700.0),
            false,
            Arc::new(NoMedia),
            Arc::new(|| {}),
        );
        view.layout.pages = vec![Rect::new(0.0, 0.0, 655.35, 655.35)];
        let mut control = Control {
            page: 0,
            field: Field {
                widget: 1,
                field: 1,
                x0: 10_000,
                x1: 30_000,
                y0: 5_000,
                y1: 7_000,
                turned: false,
                label: String::new(),
                read_only: false,
                style: Style {
                    size: 10.0,
                    color: [0; 3],
                    align: 0,
                },
                kind: Kind::Text {
                    value: String::new(),
                    multiline: false,
                    password: false,
                    max: None,
                    comb: false,
                },
            },
            node: doc.root(),
        };
        view.zoom = 0.75;
        let px = |style: &str, name: &str| -> f32 {
            let mut parts = style.split(';').filter_map(|d| d.split_once(':'));
            let value = parts.find(|p| p.0 == name).unwrap().1;
            value.trim_end_matches("px").parse().unwrap()
        };
        let flat = view.control_style(&control);
        assert!(!flat.contains("--"));
        assert_eq!((px(&flat, "width"), px(&flat, "height")), (198.0, 18.0));
        view.how.rotation = 270;
        let turned = view.control_style(&control);
        assert!(!turned.contains("transform"));
        // x 10,000–30,000 of 65,535 is y 355.35–555.35 now.
        assert_eq!((px(&turned, "width"), px(&turned, "height")), (18.0, 198.0));
        assert!((px(&turned, "top") - 356.35).abs() < 0.1);
        assert_eq!(
            (px(&turned, "--width"), px(&turned, "--height")),
            (198.0, 18.0)
        );
        assert!((px(&turned, "--top") - 446.35).abs() < 0.1);
        // Turned by the file and turned back by the user.
        control.field.turned = true;
        assert!(!view.control_style(&control).contains("--"));
        view.how.rotation = 0;
        assert!(view.control_style(&control).contains("--width"));
    }
}
