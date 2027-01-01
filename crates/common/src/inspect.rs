//! The developer tools' messages and what the engine crates offer them.
//!
//! The tools speak the Chrome DevTools Protocol, as far as their page uses
//! it: JSON objects with `id`, `method` and `params`, answered by `id` and
//! `result` or `error`; events have no `id`. Every document (a frame's too) is
//! a session of its own, numbered by its browsing context
//! ([`crate::script::ScriptHost::context`]); the tab's is [`TAB`] for who does
//! not know the number. No port is opened: the messages travel as
//! [`crate::msg::EngineCommand::Inspect`] and
//! [`crate::msg::EngineEvent::Inspect`] between the tab that is looked at and
//! the shell, which hands them to the tools' own page.
//!
//! A tab without tools has no inspector: nothing here is built for it.

use std::ops::Range;
use std::sync::Arc;

use crate::dom::NodeId;
use crate::json::Json;
use crate::obj;
use crate::style::{StyleInput, StyleMap};

/// The session of a tab's own document.
pub const TAB: u32 = 0;

/// Whoever gets the message is meant.
pub const HERE: u32 = u32::MAX;

/// Shell → the engine of a tab that is looked at.
#[derive(Clone, Debug, PartialEq)]
pub enum InspectCommand {
    /// The tools open: this document and those in it answer from now on.
    Attach,
    /// They are gone: everything they held goes.
    Detach,
    /// One message for the session `to`.
    Message { to: u32, json: Arc<str> },
}

/// A message of the session `from`.
#[derive(Clone, Debug, PartialEq)]
pub struct InspectEvent {
    pub from: u32,
    pub json: String,
}

/// Where the tools are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolsPlace {
    #[default]
    Right,
    Bottom,
}

impl ToolsPlace {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolsPlace::Right => "right",
            ToolsPlace::Bottom => "bottom",
        }
    }

    pub fn parse(text: &str) -> Option<ToolsPlace> {
        [ToolsPlace::Right, ToolsPlace::Bottom]
            .into_iter()
            .find(|p| p.as_str() == text)
    }
}

/// The page of the tools → shell.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolsRequest {
    /// It runs and wants to hear of the tab.
    Ready,
    /// For the session `to` of the tab that is looked at.
    Send {
        to: u32,
        json: String,
    },
    Place(ToolsPlace),
    Close,
    /// Put this on the clipboard.
    Copy(String),
}

impl ToolsRequest {
    /// `{"do": "ready" | "close"}`, `{"do": "send", "to": …, "message": {…}}`,
    /// `{"do": "place", "place": …}`, `{"do": "copy", "text": …}`.
    pub fn parse(text: &str) -> Option<ToolsRequest> {
        let json = Json::parse(text)?;
        Some(match json.str("do")? {
            "ready" => ToolsRequest::Ready,
            "close" => ToolsRequest::Close,
            "send" => ToolsRequest::Send {
                to: json.num("to")? as u32,
                json: json.get("message")?.to_string(),
            },
            "place" => ToolsRequest::Place(ToolsPlace::parse(json.str("place")?)?),
            "copy" => ToolsRequest::Copy(json.str("text")?.to_owned()),
            _ => return None,
        })
    }
}

/// Shell → the page of the tools ([`crate::msg::EngineCommand::Tools`]).
#[derive(Clone, Debug, PartialEq)]
pub enum ToolsMessage {
    /// The documents at `about:devtools` in this tab are the tools (sent
    /// before the first one loads).
    Grant,
    /// From the session `from`.
    Message {
        from: u32,
        json: String,
    },
    /// Where the tools are now.
    Place(ToolsPlace),
    Command(ToolsCommand),
}

/// The user pressed a key for the tools, or something else happened to them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolsCommand {
    /// Pick an element with the pointer.
    Pick,
    Console,
    Elements,
    /// The tab has another engine now.
    Reset,
}

impl ToolsMessage {
    /// As the page gets it.
    pub fn to_json(&self) -> Option<String> {
        Some(match self {
            ToolsMessage::Grant => return None,
            ToolsMessage::Message { from, json } => {
                format!("{{\"from\":{from},\"message\":{json}}}")
            }
            ToolsMessage::Place(place) => obj! { "place": place.as_str() }.to_string(),
            ToolsMessage::Command(command) => {
                let name = match command {
                    ToolsCommand::Pick => "pick",
                    ToolsCommand::Console => "console",
                    ToolsCommand::Elements => "elements",
                    ToolsCommand::Reset => "reset",
                };
                obj! { "command": name }.to_string()
            }
        })
    }
}

/// The answer to a message, or an event.
pub fn answer(id: Option<f64>, result: Result<Json, String>) -> String {
    let mut out = Json::Obj(vec![("id".to_owned(), id.into())]);
    match result {
        Ok(result) => out.set("result", result),
        Err(message) => out.set("error", obj! { "code": -32000, "message": message }),
    }
    out.to_string()
}

pub fn event(method: &str, params: Json) -> String {
    obj! { "method": method, "params": params }.to_string()
}

/// A declaration as written in a sheet.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceDecl {
    pub name: String,
    pub value: String,
    pub important: bool,
    /// Its bytes, with the `;` behind it.
    pub range: Range<usize>,
    /// It is a comment that holds one declaration: the tools' way to turn one
    /// off.
    pub disabled: bool,
    /// The engine takes the value.
    pub valid: bool,
    /// The longhands a shorthand sets.
    pub longhands: Vec<(String, String)>,
}

/// What a rule is in: the at-rules around it, innermost first.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceCondition {
    /// `media`, `supports`, `container`, `layer`, `scope`, `starting-style`.
    pub name: String,
    pub text: String,
    /// Whether it holds, as far as that is known.
    pub active: bool,
}

/// A style rule as written.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceRule {
    pub selectors: Vec<String>,
    pub selector_range: Range<usize>,
    /// Between the braces.
    pub body: Range<usize>,
    pub decls: Vec<SourceDecl>,
    pub conditions: Vec<SourceCondition>,
    /// The rule it is nested in.
    pub parent: Option<usize>,
    /// The whole name of its cascade layer.
    pub layer: Option<String>,
}

/// An `@keyframes` rule: `(selector, body)` per frame.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceKeyframes {
    pub name: String,
    pub frames: Vec<(String, Range<usize>, Vec<SourceDecl>)>,
}

/// How a rule matches an element.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceMatch {
    pub rule: usize,
    /// The selectors that do, by their place in the list.
    pub selectors: Vec<usize>,
    /// The highest specificity of those.
    pub specificity: (u32, u32, u32),
    /// Of one of its pseudo-elements (`before`), not the element.
    pub pseudo: Option<String>,
}

/// A sheet's text taken apart for the tools
/// ([`crate::style::StyleEngine::source`]).
pub trait SheetSource {
    fn rules(&self) -> &[SourceRule];
    fn keyframes(&self) -> &[SourceKeyframes];
    /// Its cascade layers in the order they are first named.
    fn layers(&self) -> &[String];
    /// The rules whose conditions hold that match `element`, in the order of
    /// the sheet, which belongs to `scope` (the document or a shadow root).
    fn matching(
        &self,
        input: &StyleInput<'_>,
        styles: &StyleMap,
        scope: NodeId,
        element: NodeId,
    ) -> Vec<SourceMatch>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_messages_travel_as_json() {
        let of = ToolsRequest::parse;
        assert_eq!(of(r#"{"do":"ready"}"#), Some(ToolsRequest::Ready));
        let send = of(r#"{"do":"send","to":3,"message":{"id":1,"method":"DOM.enable"}}"#);
        let json = r#"{"id":1,"method":"DOM.enable"}"#.to_owned();
        assert_eq!(send, Some(ToolsRequest::Send { to: 3, json }));
        assert_eq!(
            of(r#"{"do":"place","place":"bottom"}"#),
            Some(ToolsRequest::Place(ToolsPlace::Bottom))
        );
        for bad in [
            "",
            "{}",
            r#"{"do":"place","place":"up"}"#,
            r#"{"do":"send"}"#,
        ] {
            assert_eq!(of(bad), None, "{bad}");
        }
        let json = r#"{"method":"a"}"#.to_owned();
        let told = ToolsMessage::Message { from: 7, json }.to_json();
        assert_eq!(
            told.as_deref(),
            Some(r#"{"from":7,"message":{"method":"a"}}"#)
        );
    }
}
