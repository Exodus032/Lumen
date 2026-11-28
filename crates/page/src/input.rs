//! Pointer input: link hover, cursor and link activation.

use lumen_common::Url;
use lumen_common::dom::{Document, NodeId};
use lumen_common::geom::Point;
use lumen_common::msg::{Disposition, EngineEvent, InputEvent, Modifiers, MouseButton};
use lumen_common::style::Cursor;

use crate::engine::{Content, Engine, Page};

/// Pointer state of a tab, used to emit events only on change.
#[derive(Debug)]
pub(crate) struct Hover {
    /// Last reported `LinkHovered` target.
    pub link: Option<Url>,
    /// Last reported cursor.
    pub cursor: Cursor,
    /// Link and button of the last `MouseDown` on a link.
    pub pressed: Option<(Url, MouseButton)>,
}

impl Default for Hover {
    fn default() -> Hover {
        Hover {
            link: None,
            cursor: Cursor::Default,
            pressed: None,
        }
    }
}

/// What is under the pointer.
struct Target {
    link: Option<Link>,
    cursor: Cursor,
}

struct Link {
    url: Url,
    /// `target="_blank"`.
    blank: bool,
}

impl Engine {
    pub(crate) fn input(&mut self, event: InputEvent) {
        match event {
            InputEvent::MouseMove { pos } => {
                let target = self.target_at(pos);
                self.set_hover(target.link.map(|l| l.url), target.cursor);
            }
            InputEvent::MouseLeave => {
                self.hover.pressed = None;
                self.set_hover(None, Cursor::Default);
            }
            InputEvent::MouseDown { pos, button, .. } => {
                let target = self.target_at(pos);
                self.hover.pressed = match button {
                    MouseButton::Left | MouseButton::Middle => {
                        target.link.as_ref().map(|l| (l.url.clone(), button))
                    }
                    _ => None,
                };
                self.set_hover(target.link.map(|l| l.url), target.cursor);
            }
            InputEvent::MouseUp {
                pos,
                button,
                modifiers,
            } => {
                let pressed = self.hover.pressed.take();
                let target = self.target_at(pos);
                if let (Some((url, pressed_button)), Some(link)) = (pressed, &target.link)
                    && pressed_button == button
                    && link.url == url
                    && url.scheme() != "javascript"
                {
                    let disposition = disposition(button, modifiers, link.blank);
                    self.emit(EngineEvent::OpenUrl { url, disposition });
                }
                self.set_hover(target.link.map(|l| l.url), target.cursor);
            }
            // Nothing on the page consumes keys yet: the shell keeps its defaults.
            InputEvent::KeyDown(key) => self.emit(EngineEvent::KeyUnhandled(key)),
            InputEvent::KeyUp(_) | InputEvent::Text(_) => {}
        }
    }

    /// Emit `LinkHovered` / `CursorChanged` for whatever changed.
    pub(crate) fn set_hover(&mut self, link: Option<Url>, cursor: Cursor) {
        if self.hover.link != link {
            self.hover.link = link.clone();
            self.emit(EngineEvent::LinkHovered(link));
        }
        if self.hover.cursor != cursor {
            self.hover.cursor = cursor;
            self.emit(EngineEvent::CursorChanged(cursor));
        }
    }

    fn target_at(&self, pos: Point) -> Target {
        match &self.content {
            Content::Page(page) => page_target(page, pos),
            Content::Blank | Content::Crashed(_) => Target {
                link: None,
                cursor: Cursor::Default,
            },
        }
    }
}

fn page_target(page: &Page, pos: Point) -> Target {
    let Some(hit) = page.layout.hit_test(pos) else {
        return Target {
            link: None,
            cursor: Cursor::Default,
        };
    };
    let link = enclosing_link(&page.doc, hit);
    let style_cursor = page
        .styles
        .style_for(&page.doc, hit)
        .map_or(Cursor::Auto, |s| s.cursor);
    let cursor = match style_cursor {
        Cursor::Auto if link.is_some() => Cursor::Pointer,
        Cursor::Auto if page.doc.node(hit).is_text() => Cursor::Text,
        Cursor::Auto => Cursor::Default,
        explicit => explicit,
    };
    Target { link, cursor }
}

/// The nearest `<a href>`/`<area href>` at or above `node`, resolved.
fn enclosing_link(doc: &Document, node: NodeId) -> Option<Link> {
    std::iter::once(node)
        .chain(doc.ancestors(node))
        .find_map(|id| {
            let el = doc.element(id)?;
            if !(el.is("a") || el.is("area")) {
                return None;
            }
            let url = doc.resolve_url(el.attr("href")?)?;
            let blank = el
                .attr("target")
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("_blank"));
            Some(Link { url, blank })
        })
}

/// Ctrl/Cmd or middle click → background tab; with Shift → foreground tab;
/// a plain click on a `target="_blank"` link → foreground tab.
fn disposition(button: MouseButton, modifiers: Modifiers, blank: bool) -> Disposition {
    let new_tab = button == MouseButton::Middle || modifiers.ctrl || modifiers.meta;
    if new_tab {
        if modifiers.shift {
            Disposition::NewForegroundTab
        } else {
            Disposition::NewBackgroundTab
        }
    } else if blank {
        Disposition::NewForegroundTab
    } else {
        Disposition::CurrentTab
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispositions() {
        let none = Modifiers::default();
        let ctrl = Modifiers { ctrl: true, ..none };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..none
        };
        assert_eq!(
            disposition(MouseButton::Left, none, false),
            Disposition::CurrentTab
        );
        assert_eq!(
            disposition(MouseButton::Left, ctrl, false),
            Disposition::NewBackgroundTab
        );
        assert_eq!(
            disposition(MouseButton::Left, ctrl_shift, false),
            Disposition::NewForegroundTab
        );
        assert_eq!(
            disposition(MouseButton::Middle, none, false),
            Disposition::NewBackgroundTab
        );
        assert_eq!(
            disposition(MouseButton::Left, none, true),
            Disposition::NewForegroundTab
        );
        assert_eq!(
            disposition(MouseButton::Left, ctrl, true),
            Disposition::NewBackgroundTab
        );
    }
}
