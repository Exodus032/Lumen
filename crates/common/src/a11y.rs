//! What assistive technology (screen readers, magnifiers, voice control)
//! gets to know of a page or a window: a tree of named things.
//!
//! The page engine makes one of its document only while someone asks
//! ([`crate::msg::EngineCommand::Accessibility`]); the shell adds its own
//! controls and hands both to the system.

use std::collections::HashMap;
use std::ops::Range;

use crate::geom::Rect;

/// What a [`Node`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Role {
    /// Something that only holds others together.
    #[default]
    Group,
    Window,
    Document,
    Text,
    /// Of the level in [`Node::level`].
    Heading,
    Paragraph,
    Link,
    Button,
    CheckBox,
    Switch,
    RadioButton,
    Edit,
    ComboBox,
    ListBox,
    Option,
    List,
    ListItem,
    Image,
    Table,
    Row,
    Cell,
    ColumnHeader,
    RowHeader,
    TabList,
    Tab,
    TabPanel,
    Menu,
    MenuBar,
    MenuItem,
    Tree,
    TreeItem,
    Slider,
    Spinner,
    ProgressBar,
    ScrollBar,
    Separator,
    ToolBar,
    ToolTip,
    Dialog,
    Alert,
    Status,
    /// A part of the page one can jump to.
    Landmark(Landmark),
}

/// The kinds of [`Role::Landmark`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Landmark {
    Banner,
    Complementary,
    ContentInfo,
    Form,
    Main,
    Navigation,
    Region,
    Search,
}

/// Facts about a [`Node`] that are true or not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct States(u32);

impl States {
    /// For another process: [`Self::from_bits`] reads it.
    pub fn bits(self) -> u32 {
        self.0
    }

    pub fn from_bits(bits: u32) -> States {
        States(bits)
    }

    pub const FOCUSABLE: States = States(1);
    pub const DISABLED: States = States(1 << 1);
    pub const READ_ONLY: States = States(1 << 2);
    pub const REQUIRED: States = States(1 << 3);
    pub const INVALID: States = States(1 << 4);
    pub const PASSWORD: States = States(1 << 5);
    pub const MULTILINE: States = States(1 << 6);
    /// It can be on or off; see [`States::ON`] and [`States::MIXED`].
    pub const TOGGLES: States = States(1 << 7);
    pub const ON: States = States(1 << 8);
    pub const MIXED: States = States(1 << 9);
    /// It shows or hides something; see [`States::EXPANDED`].
    pub const EXPANDS: States = States(1 << 10);
    pub const EXPANDED: States = States(1 << 11);
    pub const SELECTED: States = States(1 << 12);
    /// Of a list: several entries can be selected.
    pub const MULTIPLE: States = States(1 << 13);
    /// Nothing happens elsewhere before it is answered.
    pub const MODAL: States = States(1 << 14);
    /// A click does something.
    pub const CLICKABLE: States = States(1 << 15);
    /// It is there, but not in what one can see (scrolled away).
    pub const OFFSCREEN: States = States(1 << 16);
    /// New text in it is worth telling …
    pub const LIVE: States = States(1 << 17);
    /// … at once.
    pub const ASSERTIVE: States = States(1 << 18);

    pub fn has(self, other: States) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn set(&mut self, other: States, on: bool) {
        match on {
            true => self.0 |= other.0,
            false => self.0 &= !other.0,
        }
    }

    #[must_use]
    pub fn with(mut self, other: States) -> States {
        self.0 |= other.0;
        self
    }
}

/// The number a slider or a progress bar stands at.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meter {
    pub min: f64,
    pub max: f64,
    pub now: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    /// Stays the same as long as the thing is there; unique in the window
    /// ([`id`]).
    pub id: u64,
    pub role: Role,
    pub name: String,
    /// What a field holds.
    pub value: Option<String>,
    pub description: String,
    /// The keys that do the same as a click.
    pub shortcut: String,
    pub states: States,
    /// Heading or tree level from 1 on; 0: none.
    pub level: u8,
    /// Its place among its like and how many they are; zeros: not told.
    pub place: (u32, u32),
    pub meter: Option<Meter>,
    /// In px of the document (of the window for the shell's own).
    pub rect: Rect,
    /// Its part of [`Tree::text`].
    pub text: Range<usize>,
    /// Indices into [`Tree::nodes`].
    pub children: Vec<u32>,
    pub parent: Option<u32>,
}

/// A piece of [`Tree::text`] on one line.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub text: Range<usize>,
    pub rect: Rect,
}

/// The nodes of a document or a window, parents before their children.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    pub nodes: Vec<Node>,
    index: HashMap<u64, u32>,
    pub focus: Option<u64>,
    /// All text in reading order; blocks end in line feeds.
    pub text: String,
    /// Where it is, in the order of the text.
    pub runs: Vec<Run>,
    /// What is selected of the text (empty: where the caret is).
    pub selection: Option<Range<usize>>,
}

/// The id of thing `n` in browsing context (or part of the shell) `space`.
pub fn id(space: u32, n: u32) -> u64 {
    u64::from(space) << 32 | u64::from(n)
}

impl Tree {
    /// A tree from another process; `None` when its parts do not belong
    /// together.
    pub fn from_parts(
        nodes: Vec<Node>,
        focus: Option<u64>,
        text: String,
        runs: Vec<Run>,
        selection: Option<Range<usize>>,
    ) -> Option<Tree> {
        let len = nodes.len();
        let there = |i: &u32| (*i as usize) < len;
        let within = |r: &Range<usize>| text.get(r.clone()).is_some();
        // (A parent comes before its children: nobody goes round in circles.)
        let good = nodes.iter().enumerate().all(|(i, n)| {
            let after = |c: &u32| (*c as usize) > i && there(c);
            n.children.iter().all(after)
                && n.parent.is_none_or(|p| (p as usize) < i)
                && within(&n.text)
        }) && runs.iter().all(|r| within(&r.text))
            && selection.as_ref().is_none_or(within);
        let numbered = nodes.iter().enumerate();
        let index = numbered.map(|(i, n)| (n.id, i as u32)).collect();
        good.then_some(Tree {
            nodes,
            index,
            focus,
            text,
            runs,
            selection,
        })
    }

    /// Add `node` below `parent` as its last child.
    pub fn push(&mut self, parent: Option<u32>, mut node: Node) -> u32 {
        let at = self.nodes.len() as u32;
        node.parent = parent;
        self.index.insert(node.id, at);
        self.nodes.push(node);
        if let Some(p) = parent {
            self.nodes[p as usize].children.push(at);
        }
        at
    }

    pub fn get(&self, id: u64) -> Option<&Node> {
        Some(&self.nodes[*self.index.get(&id)? as usize])
    }

    /// The parent of `node`; `None` for the root.
    pub fn parent(&self, node: &Node) -> Option<&Node> {
        Some(&self.nodes[node.parent? as usize])
    }

    pub fn children<'a>(&'a self, node: &'a Node) -> impl DoubleEndedIterator<Item = &'a Node> {
        node.children.iter().map(|&c| &self.nodes[c as usize])
    }

    /// End the block of text before: what follows is on its own line.
    pub fn end_block(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
    }

    /// Put the tree of an embedded document below node `parent`, whose
    /// place on this document `map` finds (`focused`: the keys go to it).
    pub fn graft(&mut self, parent: u32, other: &Tree, focused: bool, map: impl Fn(Rect) -> Rect) {
        self.end_block();
        let nodes = self.nodes.len() as u32;
        let text = self.text.len();
        let moved = |r: &Range<usize>| r.start + text..r.end + text;
        self.text.push_str(&other.text);
        self.runs.extend(other.runs.iter().map(|run| Run {
            text: moved(&run.text),
            rect: map(run.rect),
        }));
        for (i, node) in other.nodes.iter().enumerate() {
            let mut node = node.clone();
            node.rect = map(node.rect);
            node.text = moved(&node.text);
            node.parent = Some(node.parent.map_or(parent, |p| p + nodes));
            for c in &mut node.children {
                *c += nodes;
            }
            self.index.insert(node.id, nodes + i as u32);
            self.nodes.push(node);
        }
        if !other.nodes.is_empty() {
            self.nodes[parent as usize].children.push(nodes);
        }
        if focused && let Some(root) = other.nodes.first() {
            self.focus = other.focus.or(Some(root.id));
            self.selection = other.selection.as_ref().map(moved);
        }
        self.end_block();
    }

    /// The deepest node at `(x, y)` in the tree's px.
    pub fn at(&self, x: f32, y: f32) -> Option<&Node> {
        // (Later siblings are above earlier ones; a node may reach out of
        // its parent.)
        let mut best: Option<(&Node, u32)> = None;
        let mut depth = vec![0u32; self.nodes.len()];
        for (i, node) in self.nodes.iter().enumerate() {
            depth[i] = node.parent.map_or(0, |p| depth[p as usize] + 1);
            if node.rect.contains(crate::geom::Point::new(x, y))
                && best.is_none_or(|(_, d)| depth[i] >= d)
            {
                best = Some((node, depth[i]));
            }
        }
        best.map(|(node, _)| node)
    }
}

/// What text is read by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Character,
    Word,
    Line,
    Paragraph,
    All,
}

impl Tree {
    /// Whether a `unit` begins at byte `pos` of the text.
    fn begins(&self, unit: Unit, pos: usize) -> bool {
        let before = self.text[..pos].chars().next_back();
        let Some(before) = before else { return true };
        match unit {
            Unit::Character => true,
            Unit::Word => {
                let after = self.text[pos..].chars().next();
                before == '\n'
                    || (before.is_whitespace() && after.is_some_and(|c| !c.is_whitespace()))
            }
            Unit::Line => {
                let i = self.runs.partition_point(|r| r.text.start < pos);
                let below = |a: &Run, b: &Run| b.rect.y >= a.rect.y + a.rect.height / 2.0;
                before == '\n'
                    || self.runs.get(i).is_some_and(|run| {
                        let last = i.checked_sub(1).map(|i| &self.runs[i]);
                        run.text.start == pos && last.is_some_and(|last| below(last, run))
                    })
            }
            Unit::Paragraph => before == '\n',
            Unit::All => false,
        }
    }

    /// Where the `unit` after byte `pos` begins, at most the end of `within`.
    pub fn next_unit(&self, unit: Unit, pos: usize, within: &Range<usize>) -> usize {
        if unit == Unit::All || pos >= within.end {
            return within.end;
        }
        let ends = self.text[pos..within.end]
            .char_indices()
            .map(|(i, c)| pos + i + c.len_utf8());
        ends.into_iter()
            .find(|&p| p >= within.end || self.begins(unit, p))
            .unwrap_or(within.end)
    }

    /// Where the `unit` that holds byte `pos` begins (`here`: it may be
    /// `pos` itself), at least the start of `within`.
    pub fn unit_start(&self, unit: Unit, pos: usize, here: bool, within: &Range<usize>) -> usize {
        if unit == Unit::All || pos <= within.start {
            return within.start;
        }
        if here && self.begins(unit, pos) {
            return pos;
        }
        self.text[within.start..pos]
            .char_indices()
            .rev()
            .map(|(i, _)| within.start + i)
            .find(|&p| self.begins(unit, p))
            .unwrap_or(within.start)
    }

    /// The places of the text in `range`, a rectangle for each line of it.
    pub fn places(&self, range: &Range<usize>) -> Vec<Rect> {
        let from = self.runs.partition_point(|r| r.text.end <= range.start);
        let mut out: Vec<Rect> = Vec::new();
        for run in &self.runs[from..] {
            if run.text.start >= range.end {
                break;
            }
            // (Characters of about the same width.)
            let len = run.text.len().max(1) as f32;
            let part = |at: usize| (at.saturating_sub(run.text.start) as f32 / len).min(1.0);
            let (a, b) = (part(range.start), part(range.end));
            let rect = Rect::new(
                run.rect.x + run.rect.width * a,
                run.rect.y,
                run.rect.width * (b - a),
                run.rect.height,
            );
            match out.last_mut() {
                Some(last) if (last.y - rect.y).abs() < last.height / 2.0 => {
                    *last = last.union(&rect);
                }
                _ => out.push(rect),
            }
        }
        out
    }

    /// The byte of the text nearest to `(x, y)`, on a character's boundary.
    pub fn text_at(&self, x: f32, y: f32) -> usize {
        let away = |r: &Rect| {
            let dx = (r.x - x).max(x - r.max_x()).max(0.0);
            let dy = (r.y - y).max(y - r.max_y()).max(0.0);
            dx + dy * 4.0
        };
        let near = self
            .runs
            .iter()
            .min_by(|a, b| away(&a.rect).total_cmp(&away(&b.rect)));
        let Some(run) = near else { return 0 };
        let part = ((x - run.rect.x) / run.rect.width.max(1.0)).clamp(0.0, 1.0);
        let at = run.text.start + (run.text.len() as f32 * part) as usize;
        (run.text.start..=at.min(self.text.len()))
            .rev()
            .find(|&p| self.text.is_char_boundary(p))
            .unwrap_or(run.text.start)
    }
}

/// What a user of assistive technology does with a node.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Focus,
    /// Press, toggle, open, choose: what a click does.
    Click,
    SetValue(String),
    ScrollIntoView,
    /// Select these bytes of the text of a field.
    Select(usize, usize),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_documents_become_part_of_the_tree() {
        let node = |id, text, rect| Node {
            id,
            text,
            rect,
            ..Node::default()
        };
        let mut inner = Tree::default();
        let r = |y| Rect::new(0.0, y, 10.0, 10.0);
        let root = inner.push(None, node(id(2, 0), 0..3, r(0.0)));
        inner.push(Some(root), node(id(2, 1), 0..3, r(5.0)));
        inner.text = "abc".into();
        inner.runs.push(Run {
            text: 0..3,
            rect: r(5.0),
        });
        inner.focus = Some(id(2, 1));
        inner.selection = Some(1..1);
        let mut outer = Tree::default();
        let root = outer.push(
            None,
            node(id(1, 0), 0..0, Rect::new(0.0, 0.0, 100.0, 300.0)),
        );
        outer.text = "before".into();
        let frame = outer.push(Some(root), node(id(1, 7), 0..0, Rect::ZERO));
        outer.graft(frame, &inner, true, |r| r.translate(0.0, 100.0));
        assert_eq!(outer.text, "before\nabc\n");
        let leaf = outer.get(id(2, 1)).unwrap();
        assert_eq!(&outer.text[leaf.text.clone()], "abc");
        assert_eq!(leaf.rect.y, 105.0);
        assert_eq!(outer.parent(leaf).unwrap().id, id(2, 0));
        assert_eq!(outer.at(5.0, 107.0).unwrap().id, id(2, 1));
        assert_eq!((outer.focus, outer.selection), (Some(id(2, 1)), Some(8..8)));
    }

    #[test]
    fn text_is_read_by_words_lines_and_paragraphs() {
        let mut tree = Tree {
            text: "One two three\nVier\n".into(),
            ..Tree::default()
        };
        for (text, y) in [(0..8, 0.0), (8..13, 20.0), (14..18, 40.0)] {
            let rect = Rect::new(0.0, y, text.len() as f32 * 10.0, 16.0);
            tree.runs.push(Run { text, rect });
        }
        let all = 0..tree.text.len();
        let walk = |unit| {
            let mut stops = vec![0];
            while *stops.last().unwrap() < all.end {
                stops.push(tree.next_unit(unit, *stops.last().unwrap(), &all));
            }
            stops
        };
        assert_eq!(walk(Unit::Word), [0, 4, 8, 14, 19]);
        assert_eq!(walk(Unit::Line), [0, 8, 14, 19]);
        assert_eq!(walk(Unit::Paragraph), [0, 14, 19]);
        assert_eq!(tree.unit_start(Unit::Line, 10, true, &all), 8);
        assert_eq!(tree.unit_start(Unit::Line, 8, true, &all), 8);
        assert_eq!(tree.unit_start(Unit::Line, 8, false, &all), 0);
        assert_eq!(
            tree.places(&(4..13)),
            [
                Rect::new(40.0, 0.0, 40.0, 16.0),
                Rect::new(0.0, 20.0, 50.0, 16.0)
            ]
        );
        assert_eq!(tree.text_at(21.0, 45.0), 16);
    }
}
