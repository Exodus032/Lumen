//! Web-components and CSSOM natives (site compat, 2026-12-09): the object
//! `W` the `wc` and `cssom` chunks build on first use (`N.wc()`), so a
//! context that never touches Shadow DOM, custom elements or the CSSOM pays
//! for one native function only.
//!
//! Shadow trees live in the [`Document`] (`attach_shadow`, flat-tree and
//! slot helpers); custom element definitions, upgrades and reactions are
//! JavaScript (`wc` chunk), which asks for candidates here. CSSOM rule
//! lists are parsed in JavaScript (`cssom` chunk); only resulting sheet
//! texts cross to the host ([`ScriptHost`](lumen_common::script::ScriptHost)
//! CSSOM methods).

use std::rc::Rc;

use lumen_common::Url;
use lumen_common::dom::{
    Document, ElementState, Namespace, NodeId, ShadowRootData, ShadowRootMode,
};
use lumen_common::net::{Credentials, Destination, Mode, Request};
use rquickjs::function::Opt;
use rquickjs::{Ctx, Exception, Function, Object, Result};

use crate::natives::{Nullable, ids, node, opt};
use crate::shared::Shared;

/// Elements that may host a shadow root besides autonomous custom elements.
const SHADOW_HOSTS: &[&str] = &[
    "article",
    "aside",
    "blockquote",
    "body",
    "div",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "main",
    "nav",
    "p",
    "section",
    "span",
];

/// A valid custom element name (HTML §4.13.2), without the PCENChar
/// details: lowercase ASCII start, a hyphen, no ASCII uppercase, not one
/// of the reserved SVG/MathML names.
pub(crate) fn valid_custom_element_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.contains('-')
        && !name.chars().any(|c| {
            c.is_ascii_uppercase() || c.is_ascii_whitespace() || matches!(c, '/' | '>' | '\0')
        })
        && !matches!(
            name,
            "annotation-xml"
                | "color-profile"
                | "font-face"
                | "font-face-src"
                | "font-face-uri"
                | "font-face-format"
                | "font-face-name"
                | "missing-glyph"
        )
}

/// `getRootNode({composed})`: the tree root, through hosts when composed.
fn root_node(d: &Document, id: NodeId, composed: bool) -> NodeId {
    let mut root = d.root_node(id);
    while composed && let Some(host) = d.shadow_host(root) {
        root = d.root_node(host);
    }
    root
}

/// DOM "retarget `a` against `b`": climb out of shadow trees of `a` that do
/// not contain `b` (a shadow root is a shadow-including ancestor of `b` iff
/// it is on `b`'s ancestor chain, which crosses shadow roots to hosts).
pub(crate) fn retarget(d: &Document, mut a: NodeId, b: NodeId) -> NodeId {
    loop {
        let root = d.root_node(a);
        if !d.is_shadow_root(root) || root == b || d.ancestors(b).any(|x| x == root) {
            return a;
        }
        match d.shadow_host(root) {
            Some(host) => a = host,
            None => return a,
        }
    }
}

/// `slot.assignedNodes({flatten})`.
fn assigned(d: &Document, slot: NodeId, flatten: bool, out: &mut Vec<NodeId>) {
    if !flatten {
        out.extend(d.assigned_nodes(slot));
        return;
    }
    // (Not recursive: slots may be nested as deep as the page likes.)
    let mut stack = vec![slot];
    while let Some(n) = stack.pop() {
        if n != slot && !is_shadow_slot(d, n) {
            out.push(n);
            continue;
        }
        let start = stack.len();
        stack.extend(d.assigned_nodes(n));
        if stack.len() == start && is_shadow_slot(d, n) {
            let shown = |c: &NodeId| d.node(*c).is_element() || d.node(*c).is_text();
            stack.extend(d.children(n).filter(shown));
        }
        stack[start..].reverse();
    }
}

fn is_shadow_slot(d: &Document, id: NodeId) -> bool {
    d.element(id).is_some_and(|e| e.is("slot")) && d.containing_shadow_root(id).is_some()
}

/// Shadow-including inclusive descendants of `root`.
fn subtree(d: &Document, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::once(root).chain(d.shadow_including_descendants(root))
}

/// The text of stylesheet `url` if script may read it: same-origin, or
/// allowed by the server for a `<link crossorigin>` (`cors` is that
/// attribute). Normally from the fetcher's memory cache (the page fetched it
/// to render).
fn stylesheet_text(s: &Shared, url: &Url, cors: Option<&str>) -> Option<String> {
    let (mode, credentials) = match cors {
        None => (Mode::SameOrigin, Credentials::Include),
        Some(v) if v.eq_ignore_ascii_case("use-credentials") => (Mode::Cors, Credentials::Include),
        Some(_) => (Mode::Cors, Credentials::SameOrigin),
    };
    let req = Request {
        mode,
        credentials,
        // (It was allowed when it was loaded.)
        checks: Vec::new(),
        ..Request::from_client(url.clone(), Destination::Style, &s.client())
    };
    let fetcher = s.services.fetcher.clone();
    let resp = s.paused(|| fetcher.fetch(&req)).ok()?;
    if !resp.is_success() {
        return None;
    }
    let body = resp
        .body
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(&resp.body);
    Some(String::from_utf8_lossy(body).into_owned())
}

/// Build `W`.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let w = crate::natives::private_object(ctx)?;
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            w.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
    }

    // The node that is pseudo-element `selector` of `raw` (-1: none).
    def!("pseudoNode", |sh, raw: u32, selector: String| -> i32 {
        sh.with_doc(|d| {
            let id = NodeId::from_index(raw as usize);
            let found =
                (raw as usize) < d.len() && d.node(id).is_element() && !d.generated(id).is_empty();
            found
                .then(|| d.find_generated(id, &selector))
                .flatten()
                .map_or(-1, |n| n.index() as i32)
        })
    });
    // The snap position of a scroll of `raw` (-1: the document) to `x`, `y`;
    // empty: it does not snap.
    def!("snapTarget", |sh,
                        raw: i32,
                        x: f64,
                        y: f64,
                        relative: bool|
     -> Vec<f64> {
        let scroller = usize::try_from(raw).ok().map(NodeId::from_index);
        let mut host = sh.host.borrow_mut();
        let zoom = scroller.map_or(1.0, |n| f64::from(host.zoom(n, None)));
        let to = lumen_common::geom::Point::new((x * zoom) as f32, (y * zoom) as f32);
        let found = host.snap_target(scroller, to, relative);
        found.map_or(Vec::new(), |p| {
            vec![f64::from(p.x) / zoom, f64::from(p.y) / zoom]
        })
    });
    // A step of the document's view transition: the error or "".
    def!("viewTransition", |sh,
                            what: String,
                            types: Option<Vec<String>>|
     -> String {
        use lumen_common::script::TransitionStep as Step;
        let step = match what.as_str() {
            "types" => Step::Types(types.map(|t| t.into_iter().map(Into::into).collect())),
            "capture" => Step::Capture,
            "activate" => Step::Activate,
            "check" => Step::Check,
            _ => Step::End,
        };
        let done = sh.host.borrow_mut().view_transition(step);
        done.err().unwrap_or_default()
    });
    // Width, height and transform of a transition's group, old and new.
    def!("transitionPlaces", |sh, raw: u32| -> Vec<String> {
        let id = NodeId::from_index(raw as usize);
        sh.host.borrow_mut().transition_places(id)
    });

    // --- shadow trees -----------------------------------------------------------
    def!("attach", |sh,
                    ctx: Ctx<'js>,
                    raw: u32,
                    closed: bool,
                    options: u32|
     -> Result<u32> {
        sh.with_doc_mut(|d| {
            let host = node(&ctx, d, raw)?;
            let ok = d.element(host).is_some_and(|e| {
                e.namespace == Namespace::Html
                    && (valid_custom_element_name(&e.name)
                        || SHADOW_HOSTS.contains(&e.name.as_str()))
            });
            // (Those of the browser itself, on any element.)
            let own = options & 16 != 0;
            if !ok && !own {
                return Err(Exception::throw_dom(
                    &ctx,
                    "NotSupportedError",
                    "This element does not support attachShadow",
                ));
            }
            let data = ShadowRootData {
                mode: if closed {
                    ShadowRootMode::Closed
                } else {
                    ShadowRootMode::Open
                },
                delegates_focus: options & 1 != 0,
                clonable: options & 2 != 0,
                serializable: options & 4 != 0,
                manual_slots: options & 8 != 0,
                declarative: false,
            };
            let made = d.shadow_root(host).and_then(|r| d.shadow_root_data(r));
            if made.is_some_and(|m| m.declarative && m.mode != data.mode) {
                return Err(Exception::throw_dom(
                    &ctx,
                    "NotSupportedError",
                    "The requested mode does not match the existing declarative shadow root's mode",
                ));
            }
            if let Some(root) = d.take_declarative_shadow(host) {
                return Ok(root.index() as u32);
            }
            d.attach_shadow(host, data).map(|r| r.index() as u32).ok_or_else(|| {
                Exception::throw_dom(
                    &ctx,
                    "NotSupportedError",
                    "Shadow root cannot be created on a host which already hosts a shadow tree.",
                )
            })
        })
    });
    def!("shadowOf", |sh,
                      ctx: Ctx<'js>,
                      raw: u32|
     -> Result<Nullable<u32>> {
        sh.with_doc(|d| Ok(opt(d.shadow_root(node(&ctx, d, raw)?))))
    });
    // [closed, delegatesFocus, clonable, serializable, manual slots] of a
    // shadow root; empty for other nodes.
    def!("info", |sh, ctx: Ctx<'js>, raw: u32| -> Result<Vec<bool>> {
        sh.with_doc(|d| {
            Ok(d.shadow_root_data(node(&ctx, d, raw)?)
                .map(|data| {
                    vec![
                        data.mode == ShadowRootMode::Closed,
                        data.delegates_focus,
                        data.clonable,
                        data.serializable,
                        data.manual_slots,
                    ]
                })
                .unwrap_or_default())
        })
    });
    def!("host", |sh,
                  ctx: Ctx<'js>,
                  raw: u32|
     -> Result<Nullable<u32>> {
        sh.with_doc(|d| Ok(opt(d.shadow_host(node(&ctx, d, raw)?))))
    });
    def!("rootNode", |sh,
                      ctx: Ctx<'js>,
                      raw: u32,
                      composed: bool|
     -> Result<u32> {
        sh.with_doc(|d| Ok(root_node(d, node(&ctx, d, raw)?, composed).index() as u32))
    });
    def!("retarget", |sh,
                      ctx: Ctx<'js>,
                      a: u32,
                      b: u32|
     -> Result<u32> {
        sh.with_doc(|d| Ok(retarget(d, node(&ctx, d, a)?, node(&ctx, d, b)?).index() as u32))
    });
    def!("assignedSlot", |sh,
                          ctx: Ctx<'js>,
                          raw: u32|
     -> Result<Nullable<u32>> {
        sh.with_doc(|d| Ok(opt(d.assigned_slot(node(&ctx, d, raw)?))))
    });
    def!("assigned", |sh,
                      ctx: Ctx<'js>,
                      raw: u32,
                      flatten: bool|
     -> Result<Vec<u32>> {
        sh.with_doc(|d| {
            let mut out = Vec::new();
            assigned(d, node(&ctx, d, raw)?, flatten, &mut out);
            Ok(ids(out))
        })
    });
    // The slot child `n` of host `host` is (or would be) assigned to.
    def!("slotFor", |sh,
                     ctx: Ctx<'js>,
                     host: u32,
                     n: u32|
     -> Result<Nullable<u32>> {
        sh.with_doc(|d| {
            let (host, n) = (node(&ctx, d, host)?, node(&ctx, d, n)?);
            let root = d.shadow_root(host).and_then(|r| d.shadow_root_data(r));
            if root.is_some_and(|d| d.manual_slots) {
                return Ok(opt(d.assigned_slot(n)));
            }
            let name = match d.element(n) {
                Some(e) => e.attr("slot").unwrap_or(""),
                None if d.node(n).is_text() => "",
                None => return Ok(Nullable(None)),
            };
            Ok(opt(d.shadow_root(host).and_then(|r| d.find_slot(r, name))))
        })
    });
    // `slot.assign()`: the slots whose nodes may be others now.
    def!("assignNodes", |sh,
                         ctx: Ctx<'js>,
                         slot: u32,
                         nodes: Vec<u32>|
     -> Result<Vec<u32>> {
        sh.with_doc_mut(|d| {
            let slot = node(&ctx, d, slot)?;
            let mut list = Vec::with_capacity(nodes.len());
            for n in nodes {
                let n = node(&ctx, d, n)?;
                if !list.contains(&n) {
                    list.push(n);
                }
            }
            Ok(ids(d.assign_nodes(slot, list)))
        })
    });
    // Slots in shadow trees inside `root` (inclusive) that have assigned nodes.
    def!("filledSlots", |sh,
                         ctx: Ctx<'js>,
                         raw: u32|
     -> Result<Vec<u32>> {
        sh.with_doc(|d| {
            let root = node(&ctx, d, raw)?;
            if !d.has_shadow_roots() {
                return Ok(Vec::new());
            }
            Ok(ids(subtree(d, root).filter(|&n| {
                d.element(n).is_some_and(|e| e.is("slot")) && d.assigned_nodes(n).next().is_some()
            })))
        })
    });

    // --- custom elements ------------------------------------------------------------
    // Upgrade candidates in `root` (inclusive, shadow-including tree order):
    // HTML elements with a hyphen in their name or an `is` attribute.
    def!("candidates", |sh,
                        ctx: Ctx<'js>,
                        raw: u32|
     -> Result<Vec<u32>> {
        sh.with_doc(|d| {
            let root = node(&ctx, d, raw)?;
            Ok(ids(subtree(d, root).filter(|&n| {
                d.element(n).is_some_and(|e| {
                    e.namespace == Namespace::Html
                        && (e.name.contains('-') || e.has_attr("is"))
                        && !d.unseen(n)
                })
            })))
        })
    });
    def!("validName", |sh, name: String| -> bool {
        let _ = &sh;
        valid_custom_element_name(&name)
    });
    // An upgraded custom element matches `:defined`.
    def!("defined", |sh, ctx: Ctx<'js>, raw: u32| -> Result<()> {
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            d.set_element_state(id, ElementState::DEFINED, true);
            Ok(())
        })
    });
    // `:modal` (a dialog opened by `showModal()`), same protocol as
    // `popover`.
    def!("modal", |sh,
                   ctx: Ctx<'js>,
                   raw: u32,
                   open: i32|
     -> Result<bool> {
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            if open >= 0 {
                d.set_top_layer(id, ElementState::MODAL, open > 0, None);
            }
            Ok(d.element_state(id).contains(ElementState::MODAL))
        })
    });
    // `:popover-open`: `popover(el, -1)` reads it, `popover(el, 0 | 1)`
    // sets it (`invoker`: the button that did); returns the state.
    def!("popover", |sh,
                     ctx: Ctx<'js>,
                     raw: u32,
                     open: i32,
                     invoker: Opt<Option<u32>>|
     -> Result<bool> {
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            if open >= 0 {
                let invoker = invoker.0.flatten();
                let invoker = invoker.map(|i| node(&ctx, d, i)).transpose()?;
                d.set_top_layer(id, ElementState::POPOVER_OPEN, open > 0, invoker);
            }
            Ok(d.element_state(id).contains(ElementState::POPOVER_OPEN))
        })
    });

    // --- CSSOM ------------------------------------------------------------------------
    def!("override", |sh,
                      ctx: Ctx<'js>,
                      raw: u32,
                      css: String|
     -> Result<()> {
        let owner = sh.with_doc(|d| node(&ctx, d, raw))?;
        sh.host.borrow_mut().set_sheet_override(owner, &css);
        Ok(())
    });
    def!("sheetDisabled", |sh,
                           ctx: Ctx<'js>,
                           raw: u32,
                           disabled: bool|
     -> Result<()> {
        let owner = sh.with_doc(|d| node(&ctx, d, raw))?;
        sh.host.borrow_mut().set_sheet_disabled(owner, disabled);
        Ok(())
    });
    def!("constructed", |sh, id: u32, css: String| -> () {
        sh.host.borrow_mut().set_constructed_sheet(id, &css);
    });
    def!("dropConstructed", |sh, id: u32| -> () {
        sh.host.borrow_mut().drop_constructed_sheet(id);
    });
    def!("adopt", |sh,
                   ctx: Ctx<'js>,
                   raw: u32,
                   sheets: Vec<u32>|
     -> Result<()> {
        let scope = sh.with_doc(|d| node(&ctx, d, raw))?;
        sh.host.borrow_mut().set_adopted_sheets(scope, &sheets);
        Ok(())
    });
    // `<style>` and `<link rel=stylesheet>` elements of a document or shadow
    // root, in tree order (`document.styleSheets`).
    def!("sheetOwners", |sh,
                         ctx: Ctx<'js>,
                         raw: u32|
     -> Result<Vec<u32>> {
        sh.with_doc(|d| {
            let scope = node(&ctx, d, raw)?;
            Ok(ids(d.descendants(scope).filter(|&n| {
                d.element(n).is_some_and(|e| {
                    e.namespace == Namespace::Html
                        && (e.is("style")
                            || (e.is("link")
                                && e.attr("rel").is_some_and(|r| {
                                    r.split_ascii_whitespace()
                                        .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                                })))
                })
            })))
        })
    });
    // The document's policies let this `<style>` apply.
    def!("styleAllowed", |sh, id: u32| -> bool {
        sh.with_doc(|d| {
            let id = NodeId::from_index(id as usize);
            let Some(csp) = d.csp.as_ref() else {
                return true;
            };
            let text = d.text_content(id);
            csp.would_allow_style(id, &text, d.usable_nonce(id))
        })
    });
    // `ScriptHost::link_sheet`.
    def!("linkSheet", |sh, id: u32| -> Nullable<bool> {
        let link = NodeId::from_index(id as usize);
        Nullable(sh.host.borrow_mut().link_sheet(link))
    });
    // Text of a `<link>` stylesheet (`null` if script may not read it or it
    // is unavailable: `cssRules` then throws `SecurityError`). `cors`: the
    // link's `crossorigin` attribute.
    def!("linkText", |sh,
                      href: String,
                      cors: Option<String>|
     -> Nullable<String> {
        let url = sh.with_doc(|d| d.resolve_url(&href));
        Nullable(url.and_then(|u| stylesheet_text(&sh, &u, cors.as_deref())))
    });
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::dom::Attribute;

    #[test]
    fn custom_element_names() {
        assert!(valid_custom_element_name("my-box"));
        assert!(valid_custom_element_name("mdbook-sidebar-scrollbox"));
        assert!(!valid_custom_element_name("mybox"));
        assert!(!valid_custom_element_name("My-box"));
        assert!(!valid_custom_element_name("1-x"));
        assert!(!valid_custom_element_name("font-face"));
    }

    #[test]
    fn retargeting_and_composed_roots() {
        let mut d = Document::new(Url::parse("https://example.com/").unwrap());
        let html = d.create_element("html", vec![]);
        d.append_child(NodeId::ROOT, html);
        let host = d.create_element("x-a", vec![Attribute::new("id", "h")]);
        d.append_child(html, host);
        let open = ShadowRootData::default();
        let root = d.attach_shadow(host, open).unwrap();
        let inner = d.create_element("b", vec![]);
        d.append_child(root, inner);
        assert_eq!(retarget(&d, inner, html), host);
        assert_eq!(retarget(&d, inner, inner), inner);
        assert_eq!(retarget(&d, inner, root), inner);
        assert_eq!(retarget(&d, html, inner), html);
        assert_eq!(root_node(&d, inner, false), root);
        assert_eq!(root_node(&d, inner, true), NodeId::ROOT);
    }
}
