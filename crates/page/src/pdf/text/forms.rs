//! Form fields (AcroForm): what is on a page, and the update that stores
//! changed values with new appearances. Also the few annotations Windows'
//! renderer draws differently from Chrome, changed for its eyes only.

use std::collections::BTreeMap;
use std::rc::Rc;

use super::font::Font;
use super::object::{Dict, Lexer, Obj};
use super::update::{Update, number, text_object, with};
use super::{Reader, View, text_string};

/// Annotations read of one page.
const MAX_ANNOTATIONS: usize = 4096;
/// Widgets of one field, options of a choice.
const MAX_WIDGETS: usize = 1024;
const MAX_OPTIONS: usize = 10_000;
/// Characters of a value.
const MAX_VALUE: usize = 1 << 16;
/// Parents followed.
const MAX_PARENTS: usize = 16;
/// What an option takes besides its text, in the page's document too.
const OPTION: usize = 256;
/// Longest `/DA` read.
const MAX_STYLE: usize = 4096;
/// What writing one appearance counts as at least, in bytes of work.
const APPEARANCE_WORK: usize = 16 << 10;
/// The font sizes PDFium chooses from when a field leaves it open.
const SIZES: [f32; 25] = [
    4.0, 6.0, 8.0, 9.0, 10.0, 12.0, 14.0, 18.0, 20.0, 25.0, 30.0, 35.0, 40.0, 45.0, 50.0, 55.0,
    60.0, 70.0, 80.0, 90.0, 100.0, 110.0, 120.0, 130.0, 144.0,
];
/// Height of a line of text by its font size (Helvetica's in PDFium).
const LEADING: f64 = 1.156;
/// Width of a drop-down's button (points).
const ARROW: f64 = 13.0;

/// How a field's text looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Style {
    /// Font size in points.
    pub size: f32,
    pub color: [u8; 3],
    /// 0: left, 1: centered, 2: right.
    pub align: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    Text {
        value: String,
        multiline: bool,
        password: bool,
        max: Option<usize>,
        /// Every character has its own cell.
        comb: bool,
    },
    Check {
        /// The state that is this widget's.
        on: Box<[u8]>,
        checked: bool,
        /// A click on the set button leaves it set (radio buttons).
        keep: bool,
    },
    Choice {
        options: Vec<String>,
        selected: Vec<usize>,
        combo: bool,
        multiple: bool,
    },
}

/// A form field's widget on a page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Field {
    /// The widget's and the field's object numbers.
    pub widget: u32,
    pub field: u32,
    /// Where it is (units of [`super::Char`]).
    pub x0: u16,
    pub x1: u16,
    pub y0: u16,
    pub y1: u16,
    /// Its text runs up or down the page.
    pub turned: bool,
    pub label: String,
    pub read_only: bool,
    pub style: Style,
    pub kind: Kind,
}

impl Field {
    pub fn bytes(&self) -> usize {
        let own = match &self.kind {
            Kind::Text { value, .. } => value.len(),
            Kind::Check { on, .. } => on.len(),
            Kind::Choice {
                options, selected, ..
            } => {
                let text: usize = options.iter().map(String::len).sum();
                text + size_of_val(&**options) + size_of_val(&**selected)
            }
        };
        size_of::<Field>() + self.label.len() + own
    }
}

/// A value the user gave a field.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Text(String),
    /// The button state that is on (`Off`: none).
    State(Vec<u8>),
    /// Options by index.
    Selected(Vec<usize>),
}

/// Changed values by field number.
pub(crate) type Edits = BTreeMap<u32, Value>;

/// A widget's rectangle, border and colors.
struct Frame {
    width: f64,
    height: f64,
    /// `/MK /R`: the field's own turn.
    turn: i64,
    border: f64,
    stroke: Option<String>,
    fill: Option<String>,
}

/// Lines of text and where they go in a frame.
struct TextLayout {
    size: f64,
    /// (x, baseline, text)
    lines: Vec<(f64, f64, String)>,
}

/// The font a text is written with.
struct Writer {
    /// Its name and object in the appearance's resources.
    name: String,
    object: Obj,
    font: Font,
    /// The code of each character.
    codes: BTreeMap<char, u8>,
}

impl Writer {
    fn width(&self, text: &str) -> f64 {
        text.chars()
            .map(|c| {
                let code = self.codes.get(&c).copied().unwrap_or(b' ');
                f64::from(self.font.width(code.into())) / 1000.0
            })
            .sum()
    }

    fn hex(&self, text: &str) -> String {
        let codes = text.chars().filter_map(|c| self.codes.get(&c));
        codes.map(|b| format!("{b:02X}")).collect()
    }
}

/// A color array's operator.
fn color(components: &[f64], stroke: bool) -> Option<String> {
    let op = match (components.len(), stroke) {
        (1, true) => "G",
        (1, false) => "g",
        (3, true) => "RG",
        (3, false) => "rg",
        (4, true) => "K",
        (4, false) => "k",
        _ => return None,
    };
    let numbers: Vec<String> = components.iter().map(|&c| number(c)).collect();
    Some(format!("{} {op}", numbers.join(" ")))
}

fn rgb(components: &[f64]) -> [u8; 3] {
    let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    match *components {
        [g] => [byte(g); 3],
        [r, g, b] => [byte(r), byte(g), byte(b)],
        [c, m, y, k] => [c, m, y].map(|v| byte((1.0 - v) * (1.0 - k))),
        _ => [0; 3],
    }
}

impl Reader {
    /// `key` of a field: its own or a parent's.
    fn inherited(&self, dict: &Rc<Dict>, key: &str) -> Obj {
        let mut dict = dict.clone();
        for _ in 0..MAX_PARENTS {
            let own = self.file.value(&dict, key);
            if own != Obj::Null {
                return own;
            }
            let parent = self.file.value(&dict, "Parent");
            let Some(parent) = parent.dict() else {
                return Obj::Null;
            };
            dict = parent.clone();
        }
        Obj::Null
    }

    fn acro_form(&self) -> Option<Rc<Dict>> {
        let catalog = self.file.catalog()?;
        let form = self.file.value(&catalog, "AcroForm");
        form.dict().cloned()
    }

    /// The field widget `number` belongs to: the nearest with a name.
    fn field_of(&self, number: u32, dict: &Rc<Dict>) -> u32 {
        let (mut at, mut dict) = (number, dict.clone());
        for _ in 0..MAX_PARENTS {
            if *dict.get("T") != Obj::Null {
                return at;
            }
            let &Obj::Ref(parent) = dict.get("Parent") else {
                break;
            };
            let object = self.file.resolve(&Obj::Ref(parent));
            let Some(d) = object.dict() else { break };
            (at, dict) = (parent, d.clone());
        }
        number
    }

    /// The widgets of field `number`.
    fn widgets_of(&self, number: u32) -> Vec<u32> {
        let object = self.file.resolve(&Obj::Ref(number));
        let Some(dict) = object.dict() else {
            return Vec::new();
        };
        let kids = self.file.value(dict, "Kids");
        let kids: Vec<u32> = kids
            .array()
            .iter()
            .take(MAX_WIDGETS)
            .filter_map(|k| match k {
                Obj::Ref(n) => Some(*n),
                _ => None,
            })
            .collect();
        if kids.is_empty() { vec![number] } else { kids }
    }

    /// The state a button's widget is in when it is on.
    fn on_state(&self, widget: &Dict) -> Option<Rc<[u8]>> {
        let appearance = self.file.value(widget, "AP");
        let normal = self.file.value(appearance.dict()?, "N");
        let Obj::Dict(states) = normal else {
            return None;
        };
        let on = states.0.iter().find(|(k, _)| **k != *b"Off")?;
        Some(on.0.clone())
    }

    /// `/DA`: font name, size (0: automatic) and color components.
    fn default_appearance(&self, dict: &Rc<Dict>) -> (Vec<u8>, f64, Vec<f64>) {
        let own = self.inherited(dict, "DA");
        let own = match own {
            Obj::Str(s) => s,
            _ => {
                let form = self.acro_form();
                let da = form.map_or(Obj::Null, |f| self.file.value(&f, "DA"));
                da.string().unwrap_or(b"/Helv 0 Tf 0 g").into()
            }
        };
        let (mut font, mut size, mut color) = (b"Helv".to_vec(), 0.0, vec![0.0]);
        let mut lexer = Lexer::content(&own[..own.len().min(MAX_STYLE)]);
        let mut args: Vec<Obj> = Vec::new();
        while let Some(o) = lexer.object() {
            let Obj::Op(op) = &o else {
                args.push(o);
                continue;
            };
            let numbers: Vec<f64> = args.iter().filter_map(Obj::num).collect();
            match &**op {
                b"Tf" => {
                    if let Some(name) = args.iter().find_map(Obj::name) {
                        font = name.to_vec();
                    }
                    size = numbers.last().copied().unwrap_or(0.0).abs();
                }
                b"g" | b"rg" | b"k" if matches!(numbers.len(), 1 | 3 | 4) => color = numbers,
                _ => {}
            }
            args.clear();
        }
        (font, size.min(1000.0), color)
    }

    fn frame(&self, widget: &Dict) -> Option<Frame> {
        let rect = self.rect(widget)?;
        let mk = self.file.value(widget, "MK");
        let empty = Dict::default();
        let mk = mk.dict().map_or(&empty, |d| d);
        let components = |key: &str| -> Vec<f64> {
            let array = self.file.value(mk, key);
            let own = array.array().iter().take(4);
            own.filter_map(|o| self.file.resolve(o).num()).collect()
        };
        let (stroke, fill) = (
            color(&components("BC"), true),
            color(&components("BG"), false),
        );
        let style = self.file.value(widget, "BS");
        let border = style
            .dict()
            .and_then(|b| self.file.value(b, "W").num())
            .or_else(|| {
                let border = self.file.value(widget, "Border");
                self.file.resolve(border.array().get(2)?).num()
            })
            .unwrap_or(1.0);
        let turn = self.file.value(mk, "R").num().unwrap_or(0.0) as i64;
        let turn = turn.rem_euclid(360) / 90 * 90;
        let (mut width, mut height) = (rect[2] - rect[0], rect[3] - rect[1]);
        if turn % 180 == 90 {
            (width, height) = (height, width);
        }
        let sized = |v: &f64| (0.5..1e5).contains(v);
        ([width, height].iter().all(sized)).then_some(Frame {
            width,
            height,
            turn,
            border: if stroke.is_some() {
                border.clamp(0.0, 20.0)
            } else {
                0.0
            },
            stroke,
            fill,
        })
    }

    /// `/Rect`, its corners in order.
    pub(super) fn rect(&self, dict: &Dict) -> Option<[f64; 4]> {
        let rect = self.file.value(dict, "Rect");
        let mut r = [0.0; 4];
        for (i, v) in r.iter_mut().enumerate() {
            *v = self.file.resolve(rect.array().get(i)?).num()?;
        }
        Some([
            r[0].min(r[2]),
            r[1].min(r[3]),
            r[0].max(r[2]),
            r[1].max(r[3]),
        ])
    }

    /// The annotations of a page with their object numbers.
    fn annotations(&self, page: &Dict) -> Vec<(u32, Rc<Dict>)> {
        let annotations = self.file.value(page, "Annots");
        let listed = annotations.array().iter().take(MAX_ANNOTATIONS);
        listed
            .filter_map(|o| {
                let number = match o {
                    Obj::Ref(n) => *n,
                    _ => 0,
                };
                Some((number, self.file.resolve(o).dict()?.clone()))
            })
            .collect()
    }

    /// The form fields of a page shown as `view`, and whether the page has
    /// annotations to change for the renderer.
    pub(super) fn fields(&self, page: &Dict, view: &View) -> (Vec<Field>, bool) {
        let mut out = Vec::new();
        let mut fix = false;
        for (number, dict) in self.annotations(page) {
            let subtype = self.file.value(&dict, "Subtype");
            fix |= subtype.is_name("Text");
            if !subtype.is_name("Widget") || number == 0 {
                continue;
            }
            // Hidden, and not shown on screen.
            let flags = self.file.value(&dict, "F").index().unwrap_or(0);
            if flags & (2 | 32) != 0 || !self.file.charge(256) {
                continue;
            }
            let Some(field) = self.field(number, &dict, view, flags) else {
                continue;
            };
            fix |= matches!(field.kind, Kind::Choice { .. })
                && self.file.value(&dict, "AP") == Obj::Null;
            out.push(field);
        }
        (out, fix)
    }

    fn field(&self, widget: u32, dict: &Rc<Dict>, view: &View, flags: usize) -> Option<Field> {
        let field = self.field_of(widget, dict);
        let kind = self.inherited(dict, "FT");
        let ff = self.inherited(dict, "Ff").index().unwrap_or(0);
        let has = |bit: usize| ff & 1 << (bit - 1) != 0;
        let edit = self.edits.get(&field);
        let value = self.inherited(dict, "V");
        // `None`: the page has too much already, the field is left out (one
        // with half its value would be saved like that).
        let text = |o: &Obj| -> Option<String> {
            let cut = |s: &[u8]| s.len().min(MAX_VALUE);
            let raw = match o {
                Obj::Str(s) => text_string(&s[..cut(s)]),
                Obj::Name(n) => String::from_utf8_lossy(&n[..cut(n)]).into_owned(),
                _ => return Some(String::new()),
            };
            let kept = self.keep(raw.len());
            kept.then(|| raw.replace("\r\n", "\n").replace('\r', "\n"))
        };
        let kind = match kind.name()? {
            b"Tx" => Kind::Text {
                value: match edit {
                    Some(Value::Text(t)) => t.clone(),
                    _ => text(&value)?,
                },
                multiline: has(13),
                password: has(14),
                max: self
                    .inherited(dict, "MaxLen")
                    .index()
                    .filter(|m| (1..MAX_VALUE).contains(m)),
                comb: has(25) && !has(13) && !has(14),
            },
            b"Btn" if !has(17) => {
                let on = self.on_state(dict)?;
                if !self.keep(on.len()) {
                    return None;
                }
                let state = match edit {
                    Some(Value::State(s)) => s.clone(),
                    _ => match self.file.value(dict, "AS") {
                        Obj::Name(n) => n.to_vec(),
                        _ => value.name().unwrap_or_default().to_vec(),
                    },
                };
                Kind::Check {
                    checked: *on == *state,
                    on: (*on).into(),
                    keep: has(16) && has(15),
                }
            }
            b"Ch" => {
                let options = self.options(dict)?;
                let selected = match edit {
                    Some(Value::Selected(s)) => s.clone(),
                    _ => {
                        let single = std::slice::from_ref(&value);
                        let values = match &value {
                            Obj::Array(a) => a.as_slice(),
                            _ => single,
                        };
                        let values: Vec<String> = values
                            .iter()
                            .take(MAX_WIDGETS)
                            .map(|v| text(&self.file.resolve(v)))
                            .collect::<Option<_>>()?;
                        let chosen = options.iter().enumerate();
                        chosen
                            .filter(|(_, (export, label))| {
                                values.iter().any(|v| v == export || v == label)
                            })
                            .map(|(i, _)| i)
                            .collect()
                    }
                };
                Kind::Choice {
                    options: options.into_iter().map(|o| o.1).collect(),
                    selected,
                    combo: has(18),
                    multiple: has(22) && !has(18),
                }
            }
            _ => return None,
        };
        let frame = self.frame(dict)?;
        let r = self.rect(dict)?;
        let (a, b) = (view.matrix.apply(r[0], r[1]), view.matrix.apply(r[2], r[3]));
        let across = |v: f64| super::links::fraction(v, view.width);
        let down = |v: f64| super::links::fraction(view.height - v, view.height);
        let label = ["TU", "T"]
            .iter()
            .filter_map(|k| text(&self.inherited(dict, k)))
            .find(|l| !l.is_empty())
            .unwrap_or_default();
        let (_, size, components) = self.default_appearance(dict);
        let lines = |kind: &Kind| {
            matches!(
                kind,
                Kind::Text {
                    multiline: true,
                    ..
                }
            )
        };
        let size = if size > 0.0 {
            size
        } else if lines(&kind) || matches!(kind, Kind::Choice { combo: false, .. }) {
            12.0
        } else {
            f64::from(automatic_size(frame.height - 2.0 * frame.border, 1.0))
        };
        Some(Field {
            widget,
            field,
            x0: across(a.0.min(b.0)),
            x1: across(a.0.max(b.0)),
            y0: down(a.1.max(b.1)),
            y1: down(a.1.min(b.1)),
            turned: (view.matrix.0[0] == 0.0) != (frame.turn % 180 == 90),
            label,
            read_only: has(1) || flags & 64 != 0,
            style: Style {
                size: size as f32,
                color: rgb(&components),
                align: self.alignment(dict),
            },
            kind,
        })
    }

    fn alignment(&self, dict: &Rc<Dict>) -> u8 {
        let own = self.inherited(dict, "Q").index();
        let default = || {
            let form = self.acro_form()?;
            self.file.value(&form, "Q").index()
        };
        own.or_else(default).filter(|q| *q <= 2).unwrap_or(0) as u8
    }

    /// A choice's options: export values and labels; `None`: too much.
    fn options(&self, dict: &Rc<Dict>) -> Option<Vec<(String, String)>> {
        let options = self.inherited(dict, "Opt");
        let options = options.array().iter().take(MAX_OPTIONS);
        let text = |o: &Obj| {
            let o = self.file.resolve(o);
            o.string()
                .map(|s| text_string(&s[..s.len().min(MAX_VALUE)]))
                .unwrap_or_default()
        };
        options
            .map(|o| {
                let (export, label) = match self.file.resolve(o) {
                    Obj::Array(pair) if pair.len() >= 2 => (text(&pair[0]), text(&pair[1])),
                    o => {
                        let label = text(&o);
                        (label.clone(), label)
                    }
                };
                self.keep(OPTION + export.len() + label.len())
                    .then_some((export, label))
            })
            .collect()
    }

    // --- changes ---------------------------------------------------------------

    /// The update that stores the changed values, and the one Windows'
    /// renderer gets: with the changes only it needs, and without
    /// annotations when `hide` is set. The flag says whether the password
    /// has to go with it.
    pub fn updates(&self, hide: bool, fix: bool) -> (Vec<u8>, Vec<u8>, bool) {
        self.begin();
        let whole = !self.file.sound();
        let mut saved = Update::new(&self.file);
        self.store(&mut saved);
        let saved = if saved.is_empty() {
            Vec::new()
        } else {
            saved.finish(whole)
        };
        let mut shown = Update::new(&self.file);
        self.store(&mut shown);
        if hide || fix {
            self.adjust(&mut shown, hide);
        }
        let own_key = self.own_key(&mut shown);
        let shown = if shown.is_empty() && !whole {
            Vec::new()
        } else {
            shown.finish(whole)
        };
        (saved, shown, !own_key)
    }

    fn store(&self, update: &mut Update) {
        for (&number, value) in &self.edits {
            let object = self.file.resolve(&Obj::Ref(number));
            let Some(field) = object.dict().cloned() else {
                continue;
            };
            let widgets = self.widgets_of(number);
            let mut changes: Vec<(&str, Obj)> = vec![("RV", Obj::Null)];
            match value {
                Value::Text(t) => changes.push(("V", text_object(&t.replace('\n', "\r")))),
                Value::State(s) => changes.push(("V", Obj::Name(s.as_slice().into()))),
                Value::Selected(chosen) => {
                    self.kept.set(0);
                    let options = self.options(&field).unwrap_or_default();
                    let mut values: Vec<Obj> = chosen
                        .iter()
                        .filter_map(|&i| Some(text_object(&options.get(i)?.0)))
                        .collect();
                    let value = match values.len() {
                        0 => Obj::Null,
                        1 => values.remove(0),
                        _ => Obj::Array(Rc::new(values)),
                    };
                    let indices = chosen.iter().map(|&i| Obj::Num(i as f64)).collect();
                    changes.push(("V", value));
                    changes.push(("I", Obj::Array(Rc::new(indices))));
                }
            }
            update.set(number, with(&field, &changes));
            for widget in widgets {
                let object = update.get(widget);
                let Some(dict) = object.dict().cloned() else {
                    continue;
                };
                let change = match value {
                    Value::State(s) => {
                        let on = self.on_state(&dict).is_some_and(|on| *on == **s);
                        let state: &[u8] = if on { s } else { b"Off" };
                        ("AS", Obj::Name(state.into()))
                    }
                    _ => match self.appearance(update, widget) {
                        Some(ap) => ("AP", ap),
                        None => continue,
                    },
                };
                update.set(widget, with(&dict, &[change]));
            }
        }
    }

    /// Annotations as Chrome shows them.
    fn adjust(&self, update: &mut Update, hide: bool) {
        for page in &self.pages {
            if !self.file.charge(64) {
                break;
            }
            let dict = self.file.page_dict(page);
            if *dict.get("Annots") == Obj::Null {
                continue;
            }
            if hide && page.number != 0 {
                let listed = self.file.value(&dict, "Annots");
                let is_widget = |o: &&Obj| {
                    let o = self.file.resolve(o);
                    o.dict()
                        .is_some_and(|d| self.file.value(d, "Subtype").is_name("Widget"))
                };
                let kept = listed
                    .array()
                    .iter()
                    .take(MAX_ANNOTATIONS)
                    .filter(is_widget);
                let kept: Vec<Obj> = kept.cloned().collect();
                // Written once for every page that lists them.
                if !self.file.charge(16 * (kept.len() + dict.0.len())) {
                    break;
                }
                let kept = Obj::Array(Rc::new(kept));
                update.set(page.number, with(&dict, &[("Annots", kept)]));
            }
            for (number, dict) in self.annotations(&dict) {
                if number == 0 || !self.file.charge(256) {
                    continue;
                }
                let subtype = self.file.value(&dict, "Subtype");
                let bare = self.file.value(&dict, "AP") == Obj::Null;
                if subtype.is_name("Text") && !hide {
                    // Windows draws its own icon: as a stamp it has to use
                    // the file's.
                    let mut changes = vec![("Subtype", Obj::Name(b"Stamp"[..].into()))];
                    if bare && let Some((ap, rect)) = self.note(update, &dict) {
                        changes.push(("AP", ap));
                        changes.push(("Rect", rect));
                    }
                    update.set(number, with(&dict, &changes));
                } else if subtype.is_name("Widget")
                    && bare
                    && self.inherited(&dict, "FT").is_name("Ch")
                    && !self.edits.contains_key(&self.field_of(number, &dict))
                    && let Some(ap) = self.appearance(update, number)
                {
                    update.set(number, with(&dict, &[("AP", ap)]));
                }
            }
        }
    }

    /// PDFium's icon of a note that has none, 20 points high.
    fn note(&self, update: &mut Update, dict: &Dict) -> Option<(Obj, Obj)> {
        let r = self.rect(dict)?;
        let fill: Vec<f64> = self
            .file
            .value(dict, "C")
            .array()
            .iter()
            .filter_map(|o| self.file.resolve(o).num())
            .collect();
        let fill = color(&fill, false).unwrap_or_else(|| "1 1 0 rg".to_owned());
        let content = format!(
            "{fill} 0 G 1 w 0.5 5.5 m 19.5 5.5 l 19.5 19.5 l 0.5 19.5 l 0.5 5.5 l h \
             5 5.5 m 7 1 l 9 5.5 l B 3 16 m 17 16 l 3 12.5 m 17 12.5 l 3 9 m 17 9 l S"
        );
        let stream = update.add_stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 20 20]".to_owned(),
            content.into_bytes(),
        );
        let rect = [r[0], r[3] - 20.0, r[0] + 20.0, r[3]].map(Obj::Num);
        Some((normal(stream), Obj::Array(Rc::new(rect.to_vec()))))
    }

    /// An appearance for the text or choice field widget `number`.
    fn appearance(&self, update: &mut Update, widget: u32) -> Option<Obj> {
        if !self.file.charge(APPEARANCE_WORK) {
            return None;
        }
        let object = self.file.resolve(&Obj::Ref(widget));
        let dict = object.dict()?;
        let frame = self.frame(dict)?;
        let view = View::unit();
        self.kept.set(0);
        let field = self.field(widget, dict, &view, 0)?;
        let (name, size, components) = self.default_appearance(dict);
        let inset = 2.0 * frame.border.max(1.0);
        let mut width = frame.width - 2.0 * inset;
        let ink = color(&components, false).unwrap_or_else(|| "0 g".to_owned());
        let mut out = String::new();
        let (w, h) = (number(frame.width), number(frame.height));
        if let Some(fill) = &frame.fill {
            out += &format!("q {fill} 0 0 {w} {h} re f Q ");
        }
        if let Some(stroke) = frame.stroke.as_ref().filter(|_| frame.border > 0.0) {
            out += &format!(
                "q {stroke} {} w {b} {b} {} {} re S Q ",
                number(frame.border),
                number(frame.width - frame.border),
                number(frame.height - frame.border),
                b = number(frame.border / 2.0),
            );
        }
        let (mut selected, mut lines) = (Vec::new(), Vec::new());
        let (mut multiline, mut comb) = (false, None);
        match &field.kind {
            Kind::Text {
                value,
                multiline: many,
                password,
                max,
                comb: cells,
            } => {
                multiline = *many;
                comb = max.filter(|_| *cells);
                let text = if *password {
                    "*".repeat(value.chars().count())
                } else {
                    value.clone()
                };
                lines.extend(text.split('\n').map(str::to_owned));
                if !multiline {
                    lines = vec![lines.join(" ")];
                }
            }
            Kind::Choice {
                options,
                selected: chosen,
                combo,
                ..
            } => {
                if *combo {
                    width -= ARROW;
                    lines.extend(chosen.first().and_then(|&i| options.get(i)).cloned());
                } else {
                    multiline = true;
                    let top = self.inherited(dict, "TI").index().unwrap_or(0);
                    let shown = options.iter().enumerate().skip(top).take(200);
                    for (row, (i, label)) in shown.enumerate() {
                        lines.push(label.clone());
                        if chosen.contains(&i) {
                            selected.push(row);
                        }
                    }
                }
            }
            Kind::Check { .. } => return None,
        }
        let writer = self.writer(update, dict, &name, &lines.concat());
        let wrap = multiline && matches!(field.kind, Kind::Text { .. });
        let layout = Setting {
            writer: &writer,
            width: width.max(1.0),
            height: frame.height - 2.0 * frame.border,
            size,
            align: field.style.align,
            wrap,
            multiline,
        }
        .lay_out(&lines);
        let line = LEADING * layout.size;
        out += &format!(
            "/Tx BMC q {b} {b} {} {} re W n ",
            number(frame.width - 2.0 * frame.border),
            number(frame.height - 2.0 * frame.border),
            b = number(frame.border),
        );
        let middle = f64::from(writer.font.ascent + writer.font.descent) / 2000.0 * layout.size;
        for &row in &selected {
            if let Some((_, y, _)) = layout.lines.get(row) {
                out += &format!(
                    "q 0 0.2 0.4431 rg {} {} {} {} re f Q ",
                    number(frame.border),
                    number(frame.border + y + middle - line / 2.0),
                    number(frame.width - 2.0 * frame.border),
                    number(line),
                );
            }
        }
        let font = &writer.name;
        out += &format!("BT {ink} /{font} {} Tf ", number(layout.size));
        for (row, (x, y, text)) in layout.lines.iter().enumerate() {
            let y = y + frame.border;
            if selected.contains(&row) {
                out += "1 g ";
            }
            if let Some(cells) = comb {
                let cell = frame.width / cells as f64;
                for (i, c) in text.chars().take(cells).enumerate() {
                    let c = c.to_string();
                    let own = writer.width(&c) * layout.size;
                    let x = cell * i as f64 + (cell - own) / 2.0;
                    out += &format!(
                        "1 0 0 1 {} {} Tm <{}> Tj ",
                        number(x),
                        number(y),
                        writer.hex(&c)
                    );
                }
            } else if !text.is_empty() {
                out += &format!(
                    "1 0 0 1 {} {} Tm <{}> Tj ",
                    number(x + inset),
                    number(y),
                    writer.hex(text)
                );
            }
            if selected.contains(&row) {
                out += &format!("{ink} ");
            }
        }
        out += "ET Q EMC ";
        if let (Some(cells), Some(stroke)) = (comb, &frame.stroke) {
            out += &format!("q {stroke} {} w ", number(frame.border));
            for i in 1..cells.min(500) {
                let x = number(frame.width / cells as f64 * i as f64);
                out += &format!("{x} 0 m {x} {h} l S ");
            }
            out += "Q ";
        }
        if matches!(field.kind, Kind::Choice { combo: true, .. }) {
            let (x, middle) = (frame.width - ARROW - frame.border, frame.height / 2.0);
            out += &format!(
                "q 0.8627 g {} {b} {ARROW} {} re f 0 G 0.5 w {} {b} {ARROW} {} re S 0 g \
                 {} {} m {} {} l {} {} l f Q",
                number(x),
                number(frame.height - 2.0 * frame.border),
                number(x),
                number(frame.height - 2.0 * frame.border),
                number(x + 3.5),
                number(middle + 1.5),
                number(x + 9.5),
                number(middle + 1.5),
                number(x + 6.5),
                number(middle - 1.5),
                b = number(frame.border),
            );
        }
        let fonts = Dict(vec![(font.as_bytes().into(), writer.object)]);
        let Obj::Ref(fonts) = update.add_object(Obj::Dict(Rc::new(fonts))) else {
            return None;
        };
        let matrix = match frame.turn {
            90 => format!("/Matrix [0 1 -1 0 {h} 0]"),
            180 => format!("/Matrix [-1 0 0 -1 {w} {h}]"),
            270 => format!("/Matrix [0 -1 1 0 0 {w}]"),
            _ => String::new(),
        };
        if !self.file.charge(out.len()) {
            return None;
        }
        let stream = update.add_stream(
            format!(
                "/Type /XObject /Subtype /Form /BBox [0 0 {w} {h}] {matrix} \
                 /Resources << /Font {fonts} 0 R >>"
            ),
            out.into_bytes(),
        );
        Some(normal(stream))
    }

    /// The font called `name` in the form if it has every character of
    /// `text`, else one that does.
    fn writer(&self, update: &mut Update, widget: &Dict, name: &[u8], text: &str) -> Writer {
        let plain = name
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+' | b'.'));
        let name = std::str::from_utf8(name)
            .ok()
            .filter(|_| plain && !name.is_empty());
        let own = name.and_then(|name| {
            let form = self.acro_form();
            let resources = form.map(|f| self.file.value(&f, "DR"));
            let appearance = self.file.value(widget, "AP");
            let normal = appearance.dict().map(|a| self.file.value(a, "N"));
            let used = normal.and_then(|n| Some(self.file.value(n.dict()?, "Resources")));
            [resources, used].into_iter().flatten().find_map(|r| {
                let fonts = self.file.value(r.dict()?, "Font");
                let object = fonts.dict()?.get(name).clone();
                self.file.resolve(&object).dict()?;
                Some((name.to_owned(), object))
            })
        });
        if let Some((name, object)) = own
            && let Some(dict) = self.file.resolve(&object).dict()
        {
            let font = Font::load(&self.file, dict);
            if !font.composite()
                && let Some(codes) = encode(&font, text)
            {
                return Writer {
                    name,
                    object,
                    font,
                    codes,
                };
            }
        }
        let font = Font::fallback();
        let helvetica = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica \
                         /Encoding /WinAnsiEncoding >>";
        let parse = |s: &str| Lexer::new(s.as_bytes(), 0).object().unwrap_or_default();
        let latin = parse(helvetica);
        if let Some(dict) = latin.dict() {
            let font = Font::load(&self.file, dict);
            if let Some(codes) = encode(&font, text) {
                let object = Obj::Ref(update.add_raw(helvetica.to_owned()));
                return Writer {
                    name: "LumenHelv".to_owned(),
                    object,
                    font,
                    codes,
                };
            }
        }
        // Other scripts: a Windows font by its glyphs' names.
        let mut codes = BTreeMap::new();
        for c in text.chars() {
            let next = codes.len() as u8 + 33;
            if codes.len() < 222 && !c.is_control() {
                codes.entry(c).or_insert(next);
            }
        }
        let mut chars: Vec<(u8, char)> = codes.iter().map(|(&c, &code)| (code, c)).collect();
        chars.sort_unstable();
        let wide = |c: char| c >= '\u{1100}' && !('\u{1D00}'..'\u{2E80}').contains(&c);
        let family = match text.chars().find(|&c| wide(c)) {
            Some('\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7AF}') => {
                "MalgunGothic"
            }
            Some(_) if text.chars().any(|c| ('\u{3040}'..'\u{3100}').contains(&c)) => "MS-Gothic",
            Some(_) => "SimSun",
            None => "Arial",
        };
        let names: String = chars
            .iter()
            .map(|(_, c)| match u32::from(*c) {
                c @ 0..=0xFFFF => format!("/uni{c:04X}"),
                c => format!("/u{c:X}"),
            })
            .collect();
        let widths: Vec<&str> = chars
            .iter()
            .map(|&(_, c)| match c {
                ' ' => "278",
                c if wide(c) => "1000",
                c if c.is_uppercase() => "722",
                _ => "556",
            })
            .collect();
        let last = 32 + chars.len();
        let body = format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /{family} /FirstChar 33 /LastChar {last} \
             /Widths [{}] /Encoding << /Type /Encoding /Differences [33 {names}] >> \
             /FontDescriptor << /Type /FontDescriptor /FontName /{family} /Flags 32 \
             /FontBBox [-200 -250 1200 1000] /ItalicAngle 0 /Ascent 905 /Descent -212 \
             /CapHeight 716 /StemV 80 >> >>",
            widths.join(" ")
        );
        let loaded = parse(&body);
        let font = match loaded.dict() {
            Some(dict) => Font::load(&self.file, dict),
            None => font,
        };
        Writer {
            name: "LumenText".to_owned(),
            object: Obj::Ref(update.add_raw(body)),
            font,
            codes,
        }
    }
}

/// `<< /N stream 0 R >>`.
fn normal(stream: u32) -> Obj {
    Obj::Dict(Rc::new(Dict(vec![(b"N"[..].into(), Obj::Ref(stream))])))
}

/// The code of every character of `text`, if the font has them all.
fn encode(font: &Font, text: &str) -> Option<BTreeMap<char, u8>> {
    let mut all = BTreeMap::new();
    let mut own = Vec::new();
    for code in (0..=255u8).rev() {
        own.clear();
        font.text(code.into(), &mut own);
        if let [c] = own[..] {
            all.insert(c, code);
        }
    }
    let wanted = text.chars().filter(|c| !c.is_control());
    wanted
        .map(|c| Some((c, *all.get(&c)?)))
        .collect::<Option<BTreeMap<_, _>>>()
}

/// The largest size `lines` lines fit `height` with.
fn automatic_size(height: f64, lines: f64) -> f32 {
    let fits = |s: &&f32| f64::from(**s) * LEADING * lines <= height;
    SIZES.iter().rev().find(fits).copied().unwrap_or(SIZES[0])
}

/// What a text is laid out by.
struct Setting<'a> {
    writer: &'a Writer,
    width: f64,
    height: f64,
    /// 0: as large as fits.
    size: f64,
    align: u8,
    wrap: bool,
    multiline: bool,
}

impl Setting<'_> {
    fn lay_out(&self, lines: &[String]) -> TextLayout {
        let sizes: Vec<f64> = if self.size > 0.0 {
            vec![self.size]
        } else if self.multiline {
            SIZES[..6].iter().rev().map(|&s| s.into()).collect()
        } else {
            SIZES.iter().rev().map(|&s| s.into()).collect()
        };
        let (ascent, descent) = (
            f64::from(self.writer.font.ascent) / 1000.0,
            f64::from(self.writer.font.descent) / 1000.0,
        );
        let mut broken = Vec::new();
        let mut size = 0.0;
        for s in sizes {
            size = s;
            broken = if self.wrap {
                lines.iter().flat_map(|l| self.wrapped(l, s)).collect()
            } else {
                lines.to_vec()
            };
            let high = LEADING * s * broken.len().max(1) as f64;
            let wide = |l: &String| self.writer.width(l) * s <= self.width;
            if high <= self.height && (self.multiline || broken.iter().all(wide)) {
                break;
            }
        }
        let line = LEADING * size;
        let mut y = if self.multiline {
            // The space between lines is above and below them.
            self.height - (LEADING + ascent + descent) / 2.0 * size
        } else {
            self.height / 2.0 - (ascent + descent) / 2.0 * size
        };
        let placed = broken.into_iter().map(|text| {
            let free = (self.width - self.writer.width(&text) * size).max(0.0);
            let x = free * f64::from(self.align) / 2.0;
            let at = y;
            y -= line;
            (x, at, text)
        });
        TextLayout {
            size,
            lines: placed.collect(),
        }
    }

    /// `line` broken between words where it gets too long.
    fn wrapped(&self, line: &str, size: f64) -> Vec<String> {
        let mut out = Vec::new();
        let mut current = String::new();
        let mut used = 0.0;
        for word in line.split_inclusive(' ') {
            let own = self.writer.width(word) * size;
            let ink = self.writer.width(word.trim_end()) * size;
            if used + ink > self.width && !current.is_empty() {
                out.push(std::mem::take(&mut current));
                used = 0.0;
            }
            if ink <= self.width {
                current += word;
                used += own;
                continue;
            }
            for c in word.chars() {
                let own = self.writer.width(c.encode_utf8(&mut [0; 4])) * size;
                if used + own > self.width && !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                    used = 0.0;
                }
                current.push(c);
                used += own;
            }
        }
        out.push(current);
        out
    }
}
