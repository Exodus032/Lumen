//! Editing in `contenteditable` hosts: the page selection is the caret
//! and selection; typed text and editing keys become commands the script
//! realm applies through the DOM (`ScriptContext::edit_command`, which
//! fires `beforeinput`/`input`); caret moves are computed here from the
//! layout; the shell draws the caret from `EngineEvent::TextInput`.

use lumen_common::dom::NodeId;
use lumen_common::geom::Rect;
use lumen_common::msg::{Key, KeyEvent, NamedKey, TextInputState};
use lumen_common::script::{DomEvent, EventDetail, EventTarget, ScriptContext};
use lumen_common::style::Color;

use crate::engine::Engine;
use crate::selection::{Boundary, PageSelection};
use crate::state::DocState;

impl DocState {
    /// The focused element when it is an editing host (`contenteditable`
    /// other than `false`, not a form control).
    pub(crate) fn editing_host(&self) -> Option<NodeId> {
        let f = self.doc.focused()?;
        let el = self.doc.element(f)?;
        let editable = el
            .attr("contenteditable")
            .is_some_and(|v| !v.eq_ignore_ascii_case("false"));
        (editable && crate::forms::kind(&self.doc, f) == Some(crate::forms::Kind::Editable))
            .then_some(f)
    }

    /// The selection is inside `host`.
    fn selection_in(&self, host: NodeId) -> bool {
        self.selection.is_some_and(|s| {
            [s.anchor.node, s.focus.node]
                .iter()
                .all(|&n| n == host || self.doc.ancestors(n).any(|a| a == host))
        })
    }

    /// The caret of the focused editing host for the shell (`None` when no
    /// host is focused); layout must be up to date.
    pub(crate) fn editing_caret_state(&self) -> Option<TextInputState> {
        let host = self.editing_host()?;
        let clip = self.raw_rect(host)?;
        let sel = self.selection.filter(|_| self.selection_in(host));
        let style = self.styles.style_for(&self.doc, host);
        let color = style.map_or(Color::rgb(0, 0, 0), |s| s.caret_color.unwrap_or(s.color));
        let color = self.shown_color(host, color).0;
        let caret = sel
            .and_then(|s| {
                self.caret_point(s.focus)
                    .or_else(|| self.line_box_of(s.focus))
            })
            .map(|(x, y, h)| Rect::new(x, y, 1.0, h))
            .unwrap_or_else(|| {
                // No text around the caret (an empty host or line): the
                // start of the element it is in.
                let h = style.map_or(16.0, |s| s.font_size * 1.2);
                let at = sel.map_or(host, |s| s.focus.node);
                let el = std::iter::once(at)
                    .chain(self.doc.ancestors(at))
                    .find(|&n| self.doc.element(n).is_some() && self.raw_rect(n).is_some())
                    .unwrap_or(host);
                let r = self.raw_rect(el).unwrap_or(clip);
                let pad = self.layout_edges_of(el);
                Rect::new(r.x + pad.0, r.y + pad.1, 1.0, h)
            });
        Some(TextInputState {
            caret,
            color,
            clip,
            show_caret: sel.is_none_or(|s| s.is_collapsed()),
            password: false,
        })
    }

    /// Left and top border + padding of `node`'s first box.
    fn layout_edges_of(&self, node: NodeId) -> (f32, f32) {
        self.layout
            .fragments
            .iter()
            .find(|f| f.node == Some(node))
            .map_or((0.0, 0.0), |f| {
                (f.border.left + f.padding.left, f.border.top + f.padding.top)
            })
    }
}

impl Engine {
    /// Run an editing command in the focused editing host (placing the
    /// caret at its start first when the selection is elsewhere).
    pub(crate) fn rich_edit(&mut self, host: NodeId, command: &str, data: Option<&str>) -> bool {
        self.rich_run(host, |ctx| ctx.edit_command(command, data))
    }

    /// Run `edit` (an editing command of the realm) in the focused editing
    /// host, placing the caret at its start first when the selection is
    /// elsewhere.
    pub(crate) fn rich_run(
        &mut self,
        host: NodeId,
        edit: impl FnOnce(&mut dyn ScriptContext) -> bool,
    ) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let outside = !state.borrow().selection_in(host);
        if outside {
            self.apply_user_selection(Some(PageSelection::caret(Boundary {
                node: host,
                offset: 0,
            })));
        }
        let applied = self.with_script(edit).unwrap_or(false);
        if applied {
            self.note_entry();
        }
        if applied {
            state.borrow_mut().repaint_all();
        }
        applied
    }

    /// Typed text in a focused editing host; `false` when none is focused.
    pub(crate) fn rich_text_input(&mut self, ch: char) -> bool {
        let Some(host) = self.state().and_then(|s| s.borrow().editing_host()) else {
            return false;
        };
        let mut buf = [0u8; 4];
        self.rich_edit(host, "insertText", Some(ch.encode_utf8(&mut buf)));
        true
    }

    /// Editing keys in a focused editing host (after an uncanceled
    /// `keydown`): deletion, paragraphs/line breaks, formatting, select all,
    /// cut/paste, undo/redo (left to the page via `beforeinput`) and caret
    /// moves. `None` when no host is focused or the key is not an editing
    /// key.
    pub(crate) fn rich_key(&mut self, key: KeyEvent) -> Option<bool> {
        let host = self.state().and_then(|s| s.borrow().editing_host())?;
        if crate::input::browser_chord(key) {
            return None;
        }
        let m = key.modifiers;
        let ctrl = m.ctrl || m.meta;
        let command = match key.key {
            Key::Named(NamedKey::Backspace) if ctrl => "deleteWordBackward",
            Key::Named(NamedKey::Backspace) => "deleteContentBackward",
            Key::Named(NamedKey::Delete) if ctrl => "deleteWordForward",
            Key::Named(NamedKey::Delete) => "deleteContentForward",
            Key::Named(NamedKey::Enter) if m.shift => "insertLineBreak",
            Key::Named(NamedKey::Enter) => "insertParagraph",
            Key::Character(c) if ctrl && !m.alt => match c.to_ascii_lowercase() {
                'b' => "formatBold",
                'i' => "formatItalic",
                'u' => "formatUnderline",
                'a' => "selectAll",
                'z' if m.shift => "historyRedo",
                'z' => "historyUndo",
                'y' => "historyRedo",
                'x' => {
                    if self.copy_page_selection() {
                        self.rich_edit(host, "deleteByCut", None);
                    }
                    return Some(true);
                }
                'v' => {
                    if let Some(state) = self.state() {
                        state.borrow_mut().forms.paste = Some(host);
                    }
                    self.emit(lumen_common::msg::EngineEvent::RequestPaste);
                    return Some(true);
                }
                _ => return None,
            },
            Key::Named(
                NamedKey::ArrowLeft
                | NamedKey::ArrowRight
                | NamedKey::ArrowUp
                | NamedKey::ArrowDown
                | NamedKey::Home
                | NamedKey::End,
            ) => {
                self.move_caret(host, key);
                return Some(true);
            }
            _ => return None,
        };
        self.rich_edit(host, command, None);
        Some(true)
    }

    /// Arrow/Home/End in an editing host: move the caret (Shift extends,
    /// Ctrl moves by word or to the host's start/end); a plain Left/Right
    /// on a selection collapses it to that side.
    fn move_caret(&mut self, host: NodeId, key: KeyEvent) {
        let Some(state) = self.state() else { return };
        let next = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let inside = st.selection.filter(|_| st.selection_in(host));
            let sel = inside.unwrap_or_else(|| {
                PageSelection::caret(Boundary {
                    node: host,
                    offset: 0,
                })
            });
            let m = key.modifiers;
            let collapse_to = |forward: bool| {
                let (start, end) = sel.ordered(&st.doc);
                if forward { end } else { start }
            };
            let focus = match key.key {
                Key::Named(NamedKey::ArrowLeft) if !m.shift && !m.ctrl && !sel.is_collapsed() => {
                    Some(collapse_to(false))
                }
                Key::Named(NamedKey::ArrowRight) if !m.shift && !m.ctrl && !sel.is_collapsed() => {
                    Some(collapse_to(true))
                }
                Key::Named(NamedKey::ArrowRight) => st.step_caret(sel.focus, true, m.ctrl),
                Key::Named(NamedKey::ArrowLeft) => st.step_caret(sel.focus, false, m.ctrl),
                Key::Named(NamedKey::ArrowDown) => st.caret_on_adjacent_line(sel.focus, true),
                Key::Named(NamedKey::ArrowUp) => st.caret_on_adjacent_line(sel.focus, false),
                Key::Named(NamedKey::Home) if m.ctrl => Some(Boundary {
                    node: host,
                    offset: 0,
                }),
                Key::Named(NamedKey::End) if m.ctrl => Some(Boundary {
                    node: host,
                    offset: st.doc.children(host).count() as u32,
                }),
                Key::Named(NamedKey::Home) => st.line_edge(sel.focus, false),
                Key::Named(NamedKey::End) => st.line_edge(sel.focus, true),
                _ => None,
            };
            // Stay inside the host.
            let focus =
                focus.filter(|f| f.node == host || st.doc.ancestors(f.node).any(|a| a == host));
            focus.map(|f| PageSelection {
                anchor: if m.shift { sel.anchor } else { f },
                focus: f,
            })
        };
        if next.is_some() {
            self.apply_user_selection(next);
        }
    }

    /// `EngineCommand::Paste` for a focused editing host: `paste` event
    /// (the text in `clipboardData`), then `insertFromPaste`. `false` when
    /// the paste was not for an editing host.
    pub(crate) fn rich_paste(&mut self, text: &str) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let host = {
            let mut st = state.borrow_mut();
            let host = st.editing_host();
            match (st.forms.paste, host) {
                (Some(target), Some(h)) if target == h => {
                    st.forms.paste = None;
                    st.forms.clipboard = Some(text.to_owned());
                    h
                }
                _ => return false,
            }
        };
        let prevented = self.dispatch(
            EventTarget::Node(host),
            DomEvent {
                event_type: "paste",
                bubbles: true,
                cancelable: true,
                detail: EventDetail::Clipboard,
            },
        );
        if !prevented {
            self.rich_edit(host, "insertFromPaste", Some(text));
        }
        state.borrow_mut().forms.clipboard = None;
        true
    }
}
