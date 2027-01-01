//! What assistive technology gets to know of the window around the page
//! ([`lumen_common::a11y`]), and of both together.

use std::sync::Arc;

use lumen_common::a11y::{Node, Role, Run, States, Tree, id};
use lumen_common::geom::{Point, Rect};

use crate::omnibox::Omnibox;

/// The part of the ids that are the shell's; pages have their browsing
/// context there.
const SHELL: u32 = u32::MAX;

/// The window itself.
pub const WINDOW: u64 = id_of(Part::Window, 0);
/// Where the page is; [`Shown`] puts the page's own tree there.
pub const PAGE: u64 = id_of(Part::Page, 0);

/// What belongs together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Window,
    Page,
    Tabs,
    Toolbar,
    Bookmarks,
    Sharing,
    Caption,
    Find,
    List,
    Menu,
    Dialog,
    Prompt,
    Bubble,
    Downloads,
    Print,
    Status,
    Search,
    Group,
}

pub const fn id_of(part: Part, n: u32) -> u64 {
    (SHELL as u64) << 32 | (part as u64) << 16 | n as u64
}

/// The shell's tree in the making.
pub struct Parts {
    pub tree: Tree,
}

impl Parts {
    pub fn new(title: &str, window: Rect) -> Parts {
        let mut parts = Parts {
            tree: Tree::default(),
        };
        let root = Node {
            id: WINDOW,
            role: Role::Window,
            name: title.to_owned(),
            rect: window,
            ..Node::default()
        };
        parts.tree.push(None, root);
        parts
    }

    /// Thing `n` of `part` below node `parent`; its place in the tree.
    pub fn add(
        &mut self,
        parent: u32,
        (part, n): (Part, usize),
        role: Role,
        name: impl Into<String>,
        rect: Rect,
    ) -> u32 {
        let name = name.into();
        self.tree.end_block();
        let start = self.tree.text.len();
        self.tree.text.push_str(&name);
        let text = start..self.tree.text.len();
        if !name.is_empty() {
            let text = text.clone();
            self.tree.runs.push(Run { text, rect });
        }
        let node = Node {
            id: id(SHELL, (part as u32) << 16 | n as u32),
            role,
            name,
            rect,
            text,
            ..Node::default()
        };
        self.tree.push(Some(parent), node)
    }

    /// The node at `at`, to say more about it.
    pub fn node(&mut self, at: u32) -> &mut Node {
        &mut self.tree.nodes[at as usize]
    }

    pub fn button(
        &mut self,
        parent: u32,
        which: (Part, usize),
        name: impl Into<String>,
        rect: Rect,
    ) -> u32 {
        let at = self.add(parent, which, Role::Button, name, rect);
        self.node(at).states.set(States::CLICKABLE, true);
        at
    }

    /// A card with a question; the keys go to it.
    pub fn dialog(&mut self, part: Part, name: &str, rect: Rect) -> u32 {
        let at = self.add(0, (part, 0), Role::Dialog, name, rect);
        self.node(at).states.set(States::MODAL, true);
        self.focus(at);
        at
    }

    /// A field that holds `text` (`focused`: it has the keys).
    pub fn field(
        &mut self,
        parent: u32,
        which: (Part, usize),
        name: &str,
        text: &Omnibox,
        focused: bool,
        rect: Rect,
    ) -> u32 {
        let at = self.value_field(parent, which, name, text.text(), rect);
        if focused {
            let from = self.node(at).text.start;
            let sel = text.selection();
            self.tree.selection = Some(from + sel.start..from + sel.end);
            self.focus(at);
        }
        at
    }

    /// A field that shows `value`.
    pub fn value_field(
        &mut self,
        parent: u32,
        which: (Part, usize),
        name: &str,
        value: &str,
        rect: Rect,
    ) -> u32 {
        let at = self.add(parent, which, Role::Edit, value, rect);
        let node = self.node(at);
        node.value = Some(std::mem::replace(&mut node.name, name.to_owned()));
        node.states.set(States::FOCUSABLE, true);
        self.tree.end_block();
        at
    }

    /// The keys go to the node at `at`.
    pub fn focus(&mut self, at: u32) {
        let node = &mut self.tree.nodes[at as usize];
        node.states.set(States::FOCUSABLE, true);
        self.tree.focus = Some(node.id);
    }
}

/// What the window shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub shell: Arc<Tree>,
    pub page: Option<Arc<Tree>>,
    /// Where the page can be seen, in window CSS px.
    pub view: Rect,
    /// Where the page's document begins, in window CSS px, and the size of
    /// one of its px there.
    pub origin: Point,
    pub zoom: f32,
    /// Physical px per window CSS px.
    pub scale: f32,
    /// The window has the keyboard.
    pub active: bool,
}

impl Default for Shown {
    fn default() -> Shown {
        Shown {
            shell: Arc::new(Parts::new("Lumen", Rect::ZERO).tree),
            page: None,
            view: Rect::ZERO,
            origin: Point::ZERO,
            zoom: 1.0,
            scale: 1.0,
            active: false,
        }
    }
}

impl Shown {
    fn page_root(&self) -> Option<&Node> {
        self.page.as_ref()?.nodes.first()
    }

    /// The tree node `id` is in, and the node.
    pub fn find(&self, id: u64) -> Option<(&Arc<Tree>, &Node)> {
        let page = self.page.as_ref();
        let of_page = page.and_then(|t| Some((t, t.get(id)?)));
        of_page.or_else(|| Some((&self.shell, self.shell.get(id)?)))
    }

    pub fn is_page(&self, id: u64) -> bool {
        self.page.as_ref().is_some_and(|t| t.get(id).is_some())
    }

    /// The page's root for its place in the window.
    fn resolved(&self, id: u64) -> u64 {
        match self.page_root() {
            Some(root) if id == PAGE => root.id,
            _ => id,
        }
    }

    pub fn children(&self, id: u64) -> Vec<u64> {
        let Some((tree, node)) = self.find(id) else {
            return Vec::new();
        };
        tree.children(node).map(|c| self.resolved(c.id)).collect()
    }

    pub fn parent(&self, id: u64) -> Option<u64> {
        if self.page_root().is_some_and(|r| r.id == id) {
            return Some(WINDOW);
        }
        let (tree, node) = self.find(id)?;
        Some(tree.parent(node)?.id)
    }

    /// The sibling after or before.
    pub fn sibling(&self, id: u64, after: bool) -> Option<u64> {
        let all = self.children(self.parent(id)?);
        let at = all.iter().position(|&c| c == id)?;
        let to = if after { at + 1 } else { at.checked_sub(1)? };
        all.get(to).copied()
    }

    /// What has the keyboard.
    pub fn focus(&self) -> u64 {
        let of_page = || {
            let page = self.page.as_ref()?;
            page.focus.or_else(|| Some(page.nodes.first()?.id))
        };
        self.shell.focus.or_else(of_page).unwrap_or(WINDOW)
    }

    /// A rectangle of the page (or of the shell) in physical px of the
    /// window.
    pub fn place(&self, rect: Rect, page: bool) -> Rect {
        let r = match page {
            true => Rect::new(
                self.origin.x + rect.x * self.zoom,
                self.origin.y + rect.y * self.zoom,
                rect.width * self.zoom,
                rect.height * self.zoom,
            ),
            false => rect,
        };
        let s = self.scale;
        Rect::new(r.x * s, r.y * s, r.width * s, r.height * s)
    }

    /// Whether nothing of `rect` can be seen.
    pub fn hidden(&self, rect: Rect, page: bool) -> bool {
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return true;
        }
        let area = match page {
            true => self.view,
            false => self.shell.nodes[0].rect,
        };
        let (r, area) = (self.place(rect, page), self.place(area, false));
        r.x >= area.max_x() || r.y >= area.max_y() || r.max_x() <= area.x || r.max_y() <= area.y
    }

    /// `p`, in physical px of the window, in px of the page's document.
    pub fn in_page(&self, p: Point) -> Point {
        Point::new(
            (p.x / self.scale - self.origin.x) / self.zoom,
            (p.y / self.scale - self.origin.y) / self.zoom,
        )
    }

    /// The thing at `p`, in physical px of the window.
    pub fn at(&self, p: Point) -> u64 {
        let found = self.shell.at(p.x / self.scale, p.y / self.scale);
        let found = found.map_or(WINDOW, |n| n.id);
        match &self.page {
            Some(page) if found == PAGE => {
                let p = self.in_page(p);
                page.at(p.x, p.y).map_or(self.resolved(PAGE), |n| n.id)
            }
            _ => found,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_is_a_part_of_the_window() {
        let window = Rect::new(0.0, 0.0, 400.0, 300.0);
        let mut parts = Parts::new("A page", window);
        parts.button(
            0,
            (Part::Toolbar, 0),
            "Back",
            Rect::new(0.0, 40.0, 30.0, 30.0),
        );
        let view = Rect::new(0.0, 80.0, 400.0, 220.0);
        parts.add(0, (Part::Page, 0), Role::Document, "", view);
        parts.add(0, (Part::Status, 0), Role::Status, "Saved", Rect::ZERO);
        let mut page = Tree::default();
        let node = |n, y| Node {
            id: id(3, n),
            rect: Rect::new(0.0, y, 100.0, 1000.0),
            ..Node::default()
        };
        let root = page.push(None, node(0, 0.0));
        page.push(Some(root), node(1, 100.0));
        page.focus = Some(id(3, 1));
        let shown = Shown {
            shell: Arc::new(parts.tree),
            page: Some(Arc::new(page)),
            view,
            origin: Point::new(0.0, -20.0),
            zoom: 2.0,
            scale: 1.5,
            active: true,
        };
        let all = shown.children(WINDOW);
        assert_eq!(all[1], id(3, 0));
        assert_eq!(shown.sibling(all[0], true), Some(id(3, 0)));
        assert_eq!(shown.sibling(id(3, 0), true), Some(all[2]));
        assert_eq!(shown.sibling(all[0], false), None);
        assert_eq!(shown.parent(id(3, 0)), Some(WINDOW));
        assert_eq!(shown.parent(id(3, 1)), Some(id(3, 0)));
        assert_eq!(shown.focus(), id(3, 1));
        let placed = shown.place(Rect::new(0.0, 100.0, 10.0, 10.0), true);
        assert_eq!(placed, Rect::new(0.0, 270.0, 30.0, 30.0));
        assert_eq!(shown.at(Point::new(15.0, 280.0)), id(3, 1));
        assert_eq!(shown.at(Point::new(15.0, 75.0)), all[0]);
        assert!(shown.hidden(Rect::new(0.0, 0.0, 10.0, 10.0), true));
    }
}
