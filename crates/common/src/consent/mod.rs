//! What stands in a cookie window, and what of it refuses. Lumen only ever
//! refuses: what rejects, or the window's choices with every optional one
//! turned off. Where neither is there, and where a site offers paying as the
//! other way, the window is the user's.
//!
//! [`families`] knows the tools many sites share, [`words`] what buttons say.
//! When to look, and what follows, is the page engine's.

mod families;
mod words;

use crate::dom::{Document, ElementData, ElementState, NodeId};
use crate::forms::InputType;
use crate::geom::{Rect, Size};
use crate::style::{ComputedStyle, Cursor, Display, Position, StyleMap, Visibility};

pub use families::{Family, whole_page};
use words::{Says, fold};

/// More text than this is a page, not a window.
const PAGE: usize = 20_000;
/// Things in a window at most (the longest lists of vendors have some
/// thousand rows).
const NODES: usize = 30_000;
/// Candidates in a document at most.
pub const WINDOWS: usize = 64;
/// Switches at most: a window with more on is left alone.
const SWITCHES: usize = 400;

/// What to do with a window.
#[derive(Debug)]
pub enum Act {
    /// This refuses everything.
    Refuse(NodeId),
    /// The tool's own interface does.
    Script(&'static Family),
    /// This opens the choices.
    Settings(NodeId),
    /// These are on and can be turned off.
    TurnOff(Vec<NodeId>),
    /// Everything optional is off; here is the other list, …
    Interests(NodeId),
    /// … and this keeps it so.
    Save(NodeId),
    Close(NodeId),
}

#[derive(Debug)]
pub enum Verdict {
    /// Nothing here is about cookies, or not yet.
    Nothing,
    /// A cookie window without a safe way to refuse: the user's.
    Leave(&'static str),
    Do {
        window: NodeId,
        act: Act,
    },
}

/// How far an answer has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// The choices were opened.
    pub choices: bool,
    /// The refusal was pressed.
    pub refused: bool,
    /// The list of "legitimate interests" was opened.
    pub interests: bool,
}

struct Control {
    node: NodeId,
    says: Says,
    /// Which part of the family's window it is.
    refuses: bool,
    opens: bool,
    saves: bool,
    label: String,
}

struct Switch {
    node: NodeId,
    on: bool,
    /// What the site says it cannot do without, or cannot be changed.
    fixed: bool,
    /// One of several: what it stands for is not known.
    radio: bool,
}

#[derive(Default)]
struct Window {
    text: String,
    controls: Vec<Control>,
    switches: Vec<Switch>,
    frames: Vec<NodeId>,
    /// It asks for an address or a password.
    asks: bool,
    family: Option<&'static Family>,
}

fn shown(style: Option<&ComputedStyle>) -> bool {
    style.is_some_and(|s| s.display != Display::None && s.opacity > 0.01 && !s.inert)
}

fn is_dialog(el: &ElementData) -> bool {
    el.is("dialog") || matches!(el.attr("role"), Some("dialog" | "alertdialog"))
}

/// An element that may be a window by what it is, before anyone looks at what
/// is in it. `style` is its own.
pub fn may_be_window(el: &ElementData, style: &ComputedStyle) -> bool {
    if style.display == Display::None || matches!(el.name.as_str(), "html" | "body") {
        return false;
    }
    match style.position {
        Position::Fixed | Position::Sticky => return true,
        Position::Absolute if style.z_index.is_some_and(|z| z >= 100) => return true,
        _ => {}
    }
    if is_dialog(el) {
        return true;
    }
    let about = |name: &str| {
        let about = |v: &str| {
            let has = |word: &[u8]| {
                v.as_bytes()
                    .windows(word.len())
                    .any(|w| w.eq_ignore_ascii_case(word))
            };
            has(b"cookie") || has(b"consent")
        };
        el.attr(name).is_some_and(about)
    };
    about("id") || about("class") || about("aria-label") || families::of(el).is_some()
}

fn input(el: &ElementData) -> Option<InputType> {
    InputType::of(el)
}

fn is_disabled(doc: &Document, node: NodeId) -> bool {
    let off = |n: NodeId| doc.element(n).is_some_and(|e| e.has_attr("disabled"));
    off(node)
        || doc
            .ancestors(node)
            .any(|n| doc.element(n).is_some_and(|e| e.is("fieldset")) && off(n))
}

/// `node` and what is around it, slots and hosts included.
fn path(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(Some(node), |&n| doc.flat_parent(n))
}

/// A document to look at.
pub struct Look<'a> {
    pub doc: &'a Document,
    pub styles: &'a StyleMap,
    /// The part of the window the page is seen through.
    pub size: Size,
    /// Where an element is in it, if it has a box.
    pub place: &'a dyn Fn(NodeId) -> Option<Rect>,
}

impl Look<'_> {
    fn style_of(&self, node: NodeId) -> Option<&ComputedStyle> {
        self.styles.get(node).map(|s| &**s)
    }

    /// Where `node` is in the window, if anything of it is.
    pub fn in_sight(&self, node: NodeId) -> Option<Rect> {
        let size = self.size;
        let rect = (self.place)(node)?;
        let seen = rect.max_x().min(size.width) - rect.x.max(0.0) > 4.0
            && rect.max_y().min(size.height) - rect.y.max(0.0) > 4.0;
        seen.then_some(rect)
    }

    /// Nothing around `node` hides it.
    fn displayed(&self, node: NodeId) -> bool {
        let mut elements = path(self.doc, node).filter(|&n| self.doc.element(n).is_some());
        self.style_of(node)
            .is_some_and(|s| s.visibility == Visibility::Visible)
            && elements.all(|n| shown(self.style_of(n)))
    }

    /// `window` still asks.
    pub fn asks_still(&self, window: NodeId) -> bool {
        if !self.doc.is_connected(window) || !self.displayed(window) {
            return false;
        }
        let read = self.read(window);
        // (Some say in the same place that they heard.)
        let asks = |c: &&Control| {
            matches!(c.says, Says::Refuse | Says::No | Says::Accept | Says::Save) || c.refuses
        };
        let asking = read.controls.iter().filter(asks).map(|c| c.node);
        asking
            .chain(read.frames)
            .take(40)
            .any(|n| self.in_sight(n).is_some())
    }

    fn family_around(&self, node: NodeId) -> Option<&'static Family> {
        let around = path(self.doc, node).filter_map(|n| self.doc.element(n));
        { around }.find_map(families::of)
    }

    /// What `window` says, as a number: another one when that changed.
    pub fn words_in(&self, window: NodeId) -> u64 {
        let read = self.read(window);
        let mut hasher = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&read.text, &mut hasher);
        std::hash::Hasher::finish(&hasher)
    }

    /// Whether `window` may be about cookies: a quick look at its text, which
    /// is all that headers and menus cost.
    fn may_ask(&self, window: NodeId) -> bool {
        if self.family_around(window).is_some() {
            return true;
        }
        let (mut text, mut stack, mut left) = (String::new(), vec![(window, 0)], NODES);
        while let Some((node, depth)) = stack.pop() {
            left -= 1;
            if left == 0 || text.len() > PAGE {
                // (The page itself: whether it says so anywhere is not worth
                // more.)
                return true;
            }
            if let Some(own) = self.doc.text(node) {
                text.push_str(own);
                text.push(' ');
                continue;
            }
            let Some(el) = self.doc.element(node) else {
                continue;
            };
            if matches!(el.name.as_str(), "script" | "style" | "svg") || !shown(self.style_of(node))
            {
                continue;
            }
            if depth < 4 && families::of(el).is_some() {
                return true;
            }
            stack.extend(self.doc.flat_children(node).map(|n| (n, depth + 1)));
        }
        words::is_about_cookies(&fold(&text))
    }

    /// What `window` shows.
    fn read(&self, window: NodeId) -> Window {
        let mut out = Window {
            family: self.family_around(window),
            ..Window::default()
        };
        let mut left = NODES;
        self.read_into(window, true, 0, &mut left, &mut out);
        out
    }

    fn read_into(&self, node: NodeId, seen: bool, depth: u32, left: &mut usize, out: &mut Window) {
        *left = left.saturating_sub(1);
        if *left == 0 || depth > 400 {
            return;
        }
        let doc = self.doc;
        if let Some(text) = doc.text(node) {
            if seen && out.text.len() <= PAGE && !text.trim().is_empty() {
                out.text.push_str(text);
                out.text.push(' ');
            }
            return;
        }
        let Some(el) = doc.element(node) else { return };
        if matches!(
            el.name.as_str(),
            "script" | "style" | "noscript" | "template" | "svg"
        ) {
            return;
        }
        let style = self.style_of(node);
        let seen = seen && shown(style);
        if out.family.is_none() {
            out.family = families::of(el);
        }
        self.note_switch(node, el, out);
        if seen && style.is_some_and(|s| s.visibility == Visibility::Visible) {
            if el.is_frame() {
                out.frames.push(node);
                return;
            }
            out.asks |= el.is("textarea")
                || matches!(
                    input(el),
                    Some(InputType::Email | InputType::Password | InputType::Tel)
                );
            if let Some(control) = self.control(node, el, style, out.family) {
                out.text.push_str(&control.label);
                out.text.push(' ');
                out.controls.push(control);
                return;
            }
        }
        for child in doc.flat_children(node) {
            self.read_into(child, seen, depth + 1, left, out);
        }
    }

    fn note_switch(&self, node: NodeId, el: &ElementData, out: &mut Window) {
        let doc = self.doc;
        let role = el.attr("role");
        let input = input(el).filter(|t| matches!(t, InputType::Checkbox | InputType::Radio));
        let own =
            matches!(role, Some("switch" | "checkbox" | "radio")) || el.has_attr("aria-pressed");
        if (input.is_none() && !own) || out.switches.len() > SWITCHES {
            return;
        }
        let told = |name: &str| el.attr(name).map(|v| v == "true");
        let on = match input {
            Some(_) => doc.element_state(node).contains(ElementState::CHECKED),
            None => told("aria-checked")
                .or(told("aria-pressed"))
                .unwrap_or(false),
        };
        let fixed = on
            && (is_disabled(doc, node)
                || told("aria-disabled") == Some(true)
                || words::is_necessary(&self.switch_name(node, el)));
        out.switches.push(Switch {
            node,
            on,
            fixed,
            radio: input == Some(InputType::Radio) || role == Some("radio"),
        });
    }

    /// What a switch is for: its label, or the text of the row it is in.
    fn switch_name(&self, node: NodeId, el: &ElementData) -> String {
        let doc = self.doc;
        if let Some(name) = el.attr("aria-label").filter(|n| !n.trim().is_empty()) {
            return name.to_owned();
        }
        if let Some(ids) = el.attr("aria-labelledby") {
            let named = ids
                .split_ascii_whitespace()
                .filter_map(|id| doc.element_by_id(id));
            let name = named
                .map(|n| doc.text_content(n))
                .collect::<Vec<_>>()
                .join(" ");
            if !name.trim().is_empty() {
                return name;
            }
        }
        // (The row: as far up as no other switch is in it.)
        let mut name = String::new();
        let mut at = node;
        for _ in 0..5 {
            let Some(up) = doc.flat_parent(at) else { break };
            let switches = doc.flat_descendants(up).filter(|&n| {
                doc.element(n).is_some_and(|e| {
                    input(e) == Some(InputType::Checkbox)
                        || matches!(e.attr("role"), Some("switch" | "checkbox"))
                })
            });
            if switches.take(2).count() > 1 {
                break;
            }
            let text = doc.text_content(up);
            if text.len() > 400 {
                break;
            }
            name = text;
            if name.trim().len() > 2 {
                break;
            }
            at = up;
        }
        name
    }

    /// `node` as something to press.
    fn control(
        &self,
        node: NodeId,
        el: &ElementData,
        style: Option<&ComputedStyle>,
        family: Option<&Family>,
    ) -> Option<Control> {
        let doc = self.doc;
        let kind = input(el);
        let button = el.is("button")
            || matches!(
                kind,
                Some(InputType::Submit | InputType::Button | InputType::Reset)
            );
        let role = matches!(el.attr("role"), Some("button" | "link" | "tab"));
        let link = el.is("a");
        let pointed = style.is_some_and(|s| s.cursor == Cursor::Pointer);
        if !(button || role || link || pointed || el.has_attr("onclick") || el.has_attr("tabindex"))
        {
            return None;
        }
        if matches!(kind, Some(InputType::Checkbox | InputType::Radio)) || el.is("label") {
            return None;
        }
        let mut label = String::new();
        self.label(node, 0, &mut label);
        let spoken = el.attr("aria-label").or(el.attr("title"));
        if label.trim().is_empty() {
            let value = button.then(|| el.attr("value")).flatten();
            label = value.or(spoken).unwrap_or_default().to_owned();
        }
        let mut says = words::says(&label);
        // (What it says and what it is called must not be at odds.)
        if matches!(says, Says::Refuse | Says::No)
            && spoken
                .is_some_and(|s| matches!(words::says(s), Says::Accept) || words::sells(&fold(s)))
        {
            says = Says::Unclear;
        }
        let sure = button || role || link;
        if !sure && says == Says::Unclear {
            return None;
        }
        if link && self.leads_away(node, el)
            || is_disabled(doc, node)
            || el.attr("aria-disabled") == Some("true")
        {
            says = Says::Unclear;
            return Some(Control {
                node,
                says,
                refuses: false,
                opens: false,
                saves: false,
                label,
            });
        }
        let part = |parts: fn(&Family) -> &'static [&'static str]| {
            family.is_some_and(|f| families::is(el, parts(f)))
        };
        Some(Control {
            node,
            refuses: part(|f| f.refuse),
            opens: part(|f| f.settings),
            saves: part(|f| f.save),
            says,
            label,
        })
    }

    /// The text `node` shows.
    fn label(&self, node: NodeId, depth: u32, out: &mut String) {
        for child in self.doc.flat_children(node) {
            if out.len() > 200 || depth > 24 {
                return;
            }
            if let Some(text) = self.doc.text(child) {
                let style = self.style_of(node);
                if style.is_none_or(|s| s.visibility == Visibility::Visible) {
                    out.push_str(text);
                }
                continue;
            }
            let Some(el) = self.doc.element(child) else {
                continue;
            };
            if matches!(el.name.as_str(), "svg" | "style" | "script")
                || !shown(self.style_of(child))
            {
                continue;
            }
            let apart = self
                .style_of(child)
                .is_some_and(|s| s.display != Display::Inline);
            if apart {
                out.push(' ');
            }
            self.label(child, depth + 1, out);
            if apart {
                out.push(' ');
            }
        }
    }

    /// The link `el` goes to another page.
    fn leads_away(&self, node: NodeId, el: &ElementData) -> bool {
        let Some(href) = el.attr("href").map(str::trim) else {
            return false;
        };
        if href.is_empty() || href.starts_with('#') || self.doc.element(node).is_none() {
            return false;
        }
        if href
            .get(..11)
            .is_some_and(|s| s.eq_ignore_ascii_case("javascript:"))
        {
            return false;
        }
        let Some(to) = self.doc.resolve_url(href) else {
            return true;
        };
        let without = |url: &crate::Url| {
            let mut url = url.clone();
            url.set_fragment(None);
            url
        };
        to.fragment().is_none() || without(&to) != without(&self.doc.url)
    }

    /// Nothing around the control follows a link when it is pressed.
    pub fn can_press(&self, node: NodeId) -> bool {
        let doc = self.doc;
        let mut links = path(doc, node)
            .filter_map(|n| doc.element(n).map(|e| (n, e)))
            .filter(|(_, e)| e.is("a"));
        doc.is_connected(node) && links.all(|(n, e)| !self.leads_away(n, e))
    }

    /// The frames in `windows` that are big enough to be one.
    pub fn window_frames(&self, windows: &[NodeId]) -> Vec<(NodeId, NodeId)> {
        let mut out: Vec<(NodeId, NodeId)> = Vec::new();
        for &window in windows {
            if !self.doc.is_connected(window) || !self.displayed(window) {
                continue;
            }
            let frames = self.doc.flat_descendants(window);
            let frames = frames.chain([window]).take(2_000);
            for frame in frames.filter(|&n| self.doc.element(n).is_some_and(|e| e.is_frame())) {
                let big = |r: Rect| r.width >= 200.0 && r.height >= 60.0;
                if !out.iter().any(|(_, f)| *f == frame)
                    && self.displayed(frame)
                    && self.in_sight(frame).is_some_and(big)
                {
                    out.push((window, frame));
                }
            }
        }
        out
    }

    /// What to do next with the first of `windows` that asks for consent.
    /// `whole`: the document is such a window and nothing else. (What a page
    /// says of a frame: it can be a lie, so the frame has to be about cookies
    /// by its own words, or its buttons could be pressed by any other site.)
    pub fn judge(&self, windows: &[NodeId], whole: bool, done: Progress) -> Verdict {
        let mut verdict = Verdict::Nothing;
        for &window in windows {
            if !self.doc.is_connected(window) || !self.displayed(window) {
                continue;
            }
            match self.judge_one(window, whole, done) {
                Verdict::Nothing => {}
                // (What sells may stand beside the part with the buttons.)
                Verdict::Do { window, .. }
                    if done == Progress::default()
                        && self.lies_in_a_wall(window, windows, whole) =>
                {
                    verdict = Verdict::Leave("what it lies in sells something");
                }
                found @ Verdict::Do { .. } => return found,
                leave => verdict = leave,
            }
        }
        verdict
    }

    /// `window` is a part of one that sells something. (One that lies over the
    /// page by itself stands for itself.)
    fn lies_in_a_wall(&self, window: NodeId, windows: &[NodeId], whole: bool) -> bool {
        let over = |n: &NodeId| {
            let el = self.doc.element(*n).zip(self.style_of(*n));
            el.is_some_and(|(el, style)| {
                matches!(style.position, Position::Fixed | Position::Absolute)
                    || is_dialog(el)
                    || el.is("body")
            })
        };
        if over(&window) {
            return false;
        }
        for n in path(self.doc, window)
            .skip(1)
            .filter(|n| windows.contains(n))
        {
            let text = self.read(n).text;
            if (whole || text.len() <= PAGE) && words::sells(&fold(&text)) {
                return true;
            }
            if over(&n) {
                break;
            }
        }
        false
    }

    fn judge_one(&self, window: NodeId, whole: bool, done: Progress) -> Verdict {
        if !whole && !self.may_ask(window) {
            return Verdict::Nothing;
        }
        let mut window = window;
        let mut read = self.read(window);
        if read.text.len() > PAGE && !whole {
            // The page itself lies in a fixed box: the window is what is
            // around the button and says what it is for.
            let refuses =
                |c: &&Control| matches!(c.says, Says::Refuse) && self.in_sight(c.node).is_some();
            let Some(button) = read.controls.iter().find(refuses) else {
                return Verdict::Nothing;
            };
            let around = std::iter::successors(self.doc.flat_parent(button.node), |&n| {
                self.doc.flat_parent(n)
            });
            let around = around.take(12).take_while(|&n| n != window);
            let about = |n: &NodeId| {
                let inner = self.read(*n);
                inner.text.len() < PAGE && words::is_about_cookies(&fold(&inner.text))
            };
            let Some(inner) = { around }.find(about) else {
                return Verdict::Nothing;
            };
            window = inner;
            read = self.read(window);
        }
        let folded = fold(&read.text);
        let begun = whole && done != Progress::default();
        if read.family.is_none() && !begun && !words::is_about_cookies(&folded) {
            return Verdict::Nothing;
        }
        let found = |act| Verdict::Do { window, act };
        // (A page that is nothing but the window may be longer than what shows.)
        let in_sight = |c: &&Control| {
            let there = match whole {
                true => (self.place)(c.node).is_some(),
                false => self.in_sight(c.node).is_some(),
            };
            there && self.can_press(c.node)
        };
        let has = |say: Says| read.controls.iter().any(|c| c.says == say);

        if !done.choices && !done.refused {
            if words::sells(&folded) {
                return Verdict::Leave("it sells something");
            }
            if read.asks {
                return Verdict::Leave("it asks for an address");
            }
        }
        // (A tool's button in a language unknown here: none of its words may
        // be known.)
        let foreign = |c: &Control| {
            c.says == Says::Unclear && !c.label.trim().is_empty() && words::is_foreign(&c.label)
        };
        let refuses = |c: &&Control| match c.says {
            Says::Refuse => true,
            _ => c.refuses && read.family.is_some() && foreign(c),
        };
        let all_off = || read.switches.iter().all(|s| !s.on || s.fixed);
        let saves =
            |c: &&Control| c.says == Says::Save || (c.saves && read.family.is_some() && foreign(c));
        if !done.refused {
            // (In the choices some tools have one for every purpose: the one
            // for all stands at the end.)
            let mut all = read.controls.iter().filter(refuses).filter(in_sight);
            if let Some(c) = all.clone().find(|c| c.refuses).or(all.next()) {
                return found(Act::Refuse(c.node));
            }
            let mut no = read
                .controls
                .iter()
                .filter(|c| c.says == Says::No)
                .filter(in_sight);
            if has(Says::Accept)
                && !words::asks_to_refuse(&folded)
                && let Some(c) = no.next()
            {
                return found(Act::Refuse(c.node));
            }
        }
        if !done.choices && !done.refused {
            let asks = has(Says::Accept) || has(Says::Settings);
            if let Some(family) = read.family.filter(|f| !f.script.is_empty() && asks) {
                return found(Act::Script(family));
            }
            let opens = |c: &&Control| {
                c.says == Says::Settings || (c.opens && read.family.is_some() && foreign(c))
            };
            let mut ways = read.controls.iter().filter(opens).filter(in_sight);
            if has(Says::Accept)
                && let Some(c) = ways.next()
            {
                return found(Act::Settings(c.node));
            }
            // (Without anything to press it may still be on its way.)
            return match read.controls.is_empty() {
                true => Verdict::Nothing,
                false => Verdict::Leave("nothing in it refuses"),
            };
        }
        // The choices, or what a refusal left open.
        let mut save = read.controls.iter().filter(saves).filter(in_sight);
        let save = save.next().map(|c| c.node);
        if read.switches.len() > SWITCHES
            || read.switches.iter().any(|s| s.radio && s.on && !s.fixed)
        {
            return match done.refused {
                true => Verdict::Nothing,
                false => Verdict::Leave("choices unknown here"),
            };
        }
        if !all_off() && save.is_some() {
            let on = read.switches.iter().filter(|s| s.on && !s.fixed);
            return found(Act::TurnOff(on.map(|s| s.node).collect()));
        }
        if !done.interests && save.is_some() {
            let mut lists = read
                .controls
                .iter()
                .filter(|c| c.says == Says::Interests)
                .filter(in_sight);
            if let Some(c) = lists.next() {
                return found(Act::Interests(c.node));
            }
        }
        if let Some(save) = save {
            return match done.refused || !read.switches.is_empty() {
                true => found(Act::Save(save)),
                false => Verdict::Leave("choices unknown here"),
            };
        }
        if done.refused && !read.controls.iter().any(|c| refuses(&c)) {
            let mut close = read
                .controls
                .iter()
                .filter(|c| c.says == Says::Close)
                .filter(in_sight);
            if let Some(c) = close.next() {
                return found(Act::Close(c.node));
            }
        }
        Verdict::Nothing
    }

    /// Everything in the document that may be a window.
    pub fn windows_now(&self) -> Vec<NodeId> {
        let may = |&n: &NodeId| {
            let el = self.doc.element(n);
            el.zip(self.style_of(n))
                .is_some_and(|(el, s)| may_be_window(el, s))
        };
        let all = self.doc.shadow_including_descendants(NodeId::ROOT);
        all.filter(may).take(WINDOWS).collect()
    }

    /// The names of `node` and what is around it, as far as they are short.
    pub fn leads_to_cookies(&self, node: NodeId) -> bool {
        let around = path(self.doc, node).take(6);
        around
            .filter_map(|n| self.doc.element(n).map(|e| (n, e)))
            .any(|(n, e)| {
                let named = ["id", "class", "href", "aria-label"];
                let named = named.iter().filter_map(|a| e.attr(a));
                if matches!(e.name.as_str(), "body" | "html") {
                    return false;
                }
                let mut text = String::new();
                if e.is("a") || e.is("button") {
                    self.label(n, 0, &mut text);
                }
                named
                    .chain([&*text])
                    .any(|t| t.len() < 300 && words::leads_to_cookies(t))
            })
    }

    /// `node` is in one of `windows`.
    pub fn is_within(&self, node: NodeId, windows: &[NodeId]) -> bool {
        path(self.doc, node).any(|n| windows.contains(&n))
    }
}

/// What a `Document` calls the thing to press, for the trace.
pub fn name_of(doc: &Document, node: NodeId) -> String {
    let text = doc.text_content(node);
    let words: Vec<&str> = text.split_whitespace().take(8).collect();
    let id = doc.element(node).and_then(|e| e.id()).unwrap_or_default();
    format!("{:?} #{id}", words.join(" "))
}
