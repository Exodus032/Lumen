//! Styles for the developer tools: which rules match an element, their text,
//! and changes to both.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{ElementState, NodeId};
use lumen_common::inspect::{SheetSource, SourceDecl, SourceMatch, SourceRule};
use lumen_common::json::Json;
use lumen_common::net::{Destination, Request};
use lumen_common::obj;
use lumen_common::script::ScriptHost as _;
use lumen_common::style::{StyleInput, StyleMap, Stylesheet};

use super::Inspector;
use super::dom::{id_of, node_param};
use crate::state::DocState;

/// The rules the user adds are in a constructed sheet per scope, of this
/// number less the scope's.
pub(crate) const TOOLS_SHEET: u32 = u32::MAX - 1;

type Done = Result<Json, String>;

#[derive(Default)]
pub(crate) struct Styles {
    enabled: bool,
    sheets: Vec<Sheet>,
    own: Option<Arc<dyn SheetSource>>,
    /// Texts of constructed sheets.
    pub(crate) constructed: HashMap<u32, Arc<str>>,
    /// The states the user holds on.
    forced: HashMap<NodeId, ElementState>,
    /// The words of the `animation`s of the rules matched last.
    animations: Vec<String>,
}

/// A sheet of the document.
struct Sheet {
    id: String,
    scope: NodeId,
    owner: Option<NodeId>,
    url: Url,
    /// Conditions of the whole of it.
    media: Vec<String>,
    /// The layer it was imported into.
    layer: Option<String>,
    parsed: Arc<dyn Stylesheet>,
    text: Option<Text>,
}

#[derive(Clone)]
struct Text {
    css: Arc<str>,
    source: Arc<dyn SheetSource>,
}

struct Lines(Vec<usize>);

impl Lines {
    fn of(text: &str) -> Lines {
        let breaks = text.bytes().enumerate().filter(|(_, b)| *b == b'\n');
        Lines(std::iter::once(0).chain(breaks.map(|(i, _)| i + 1)).collect())
    }

    /// Line and column (UTF-16 units) of the byte `at`.
    fn place(&self, text: &str, at: usize) -> (usize, usize) {
        let line = self.0.partition_point(|&s| s <= at) - 1;
        let column = text[self.0[line]..at].encode_utf16().count();
        (line, column)
    }

    fn range(&self, text: &str, range: &Range<usize>) -> Json {
        let ((l0, c0), (l1, c1)) = (self.place(text, range.start), self.place(text, range.end));
        obj! { "startLine": l0, "startColumn": c0, "endLine": l1, "endColumn": c1 }
    }

    fn byte(&self, text: &str, line: usize, column: usize) -> Option<usize> {
        let start = *self.0.get(line)?;
        let mut units = 0;
        for (i, c) in text[start..].char_indices() {
            if units >= column {
                return Some(start + i);
            }
            units += c.len_utf16();
        }
        Some(text.len())
    }

    fn bytes(&self, text: &str, range: &Json) -> Option<Range<usize>> {
        let n = |k: &str| range.num(k).map(|n| n as usize);
        let start = self.byte(text, n("startLine")?, n("startColumn")?)?;
        let end = self.byte(text, n("endLine")?, n("endColumn")?)?;
        (start <= end).then_some(start..end)
    }
}

fn declarations(list: &[SourceDecl], text: &str, lines: &Lines) -> Json {
    list.iter()
        .map(|d| {
            let mut out = obj! {
                "name": d.name.as_str(),
                "value": d.value.as_str(),
                "important": d.important,
                "disabled": d.disabled,
                "parsedOk": d.valid,
                "text": &text[d.range.clone()],
                "range": lines.range(text, &d.range),
            };
            if d.longhands.len() > 1 || d.longhands.first().is_some_and(|(n, _)| *n != d.name) {
                let all: Json = d
                    .longhands
                    .iter()
                    .map(|(n, v)| obj! { "name": n.as_str(), "value": v.as_str() })
                    .collect();
                out.set("longhandProperties", all);
            }
            out
        })
        .collect()
}

fn style_json(id: &str, body: &Range<usize>, decls: &[SourceDecl], text: &str, lines: &Lines) -> Json {
    obj! {
        "styleSheetId": id,
        "range": lines.range(text, body),
        "cssText": &text[body.clone()],
        "cssProperties": declarations(decls, text, lines),
        "shorthandEntries": Json::Arr(Vec::new()),
    }
}

impl Sheet {
    fn header(&self) -> Json {
        obj! {
            "styleSheetId": self.id.as_str(),
            "frameId": "",
            "sourceURL": self.url.as_str(),
            "origin": if self.id.starts_with('t') { "inspector" } else { "regular" },
            "title": "",
            "ownerNode": self.owner.map(id_of),
            "disabled": false,
            "isInline": self.owner.is_some() && self.id.contains('s'),
            "isConstructed": self.id.starts_with('c'),
            "media": self.media.iter().collect::<Json>(),
        }
    }
}

fn input(st: &DocState) -> (StyleInput<'_>, &StyleMap) {
    let (sheets, scoped) = st.author_sheets();
    let input = StyleInput {
        document: &st.doc,
        author_sheets: sheets,
        scoped_sheets: scoped,
        container_sizes: &st.used_container_sizes,
        media: &st.media,
        text: st.services.text.as_ref(),
    };
    (input, &st.styles)
}

/// A rule that matches, and where the cascade has it.
struct Found<'a> {
    /// `None`: the browser's own sheet.
    sheet: Option<&'a Sheet>,
    text: &'a Text,
    m: SourceMatch,
    rank: (bool, usize, (u32, u32, u32), usize, usize),
}

impl Styles {
    /// The sheets there are now, as they are listed in the cascade.
    fn refresh(&mut self, st: &DocState) {
        let mut old = std::mem::take(&mut self.sheets);
        let mut now: Vec<Sheet> = Vec::new();
        let mut add = |sheet: Sheet, texts: Option<&Arc<str>>| {
            let mut sheet = sheet;
            let same = |s: &Sheet| s.id == sheet.id && Arc::ptr_eq(&s.parsed, &sheet.parsed);
            if let Some(i) = old.iter().position(same) {
                sheet.text = old.swap_remove(i).text;
            } else if let Some(css) = texts {
                sheet.text = Some(taken(st, css));
            }
            now.push(sheet);
        };
        let base = st.doc.base_url();
        for source in &st.sources {
            let el = st.doc.element(source.element);
            let link = el.is_some_and(|e| e.is("link"));
            let own = crate::css::media_list(el.and_then(|e| e.attr("media")));
            let count = source.sheets.len();
            let url = match el.and_then(|e| e.attr("href")).filter(|_| link) {
                Some(href) => st.doc.resolve_url(href).unwrap_or_else(|| base.clone()),
                None => base.clone(),
            };
            let imports = match source.sheets.last() {
                Some(main) => imported(main, &source.sheets[..count - 1]),
                None => Vec::new(),
            };
            for (i, parsed) in source.sheets.iter().enumerate() {
                let main = i + 1 == count;
                let mut media = own.clone();
                let mut layer = None;
                let mut at = url.clone();
                if !main && let Some(import) = imports.get(i) {
                    media.extend(crate::css::media_list(import.media.as_deref()));
                    layer = import.layer.as_ref().map(|l| l.to_string());
                    at = import.url.clone();
                }
                let kind = if link || !main { 'l' } else { 's' };
                add(
                    Sheet {
                        id: format!("{kind}{}.{i}", source.element.index()),
                        scope: source.scope,
                        owner: Some(source.element),
                        url: at,
                        media,
                        layer,
                        parsed: Arc::clone(parsed),
                        text: None,
                    },
                    None,
                );
            }
        }
        for (scope, id, parsed) in st.constructed_sheets() {
            let tools = id > TOOLS_SHEET / 2;
            add(
                Sheet {
                    id: format!("{}{id}", if tools { 't' } else { 'c' }),
                    scope,
                    owner: None,
                    url: base.clone(),
                    media: Vec::new(),
                    layer: None,
                    parsed,
                    text: None,
                },
                self.constructed.get(&id),
            );
        }
        self.sheets = now;
    }

    /// The text of the sheet `i`.
    fn text(&mut self, st: &DocState, i: usize) -> Option<Text> {
        let sheet = &self.sheets[i];
        if sheet.text.is_none() {
            let css: Arc<str> = match (sheet.id.as_bytes()[0], sheet.owner) {
                (b's', Some(owner)) => st.style_text(owner).into(),
                (b'l', _) => fetched(st, &sheet.url)?.into(),
                _ => return None,
            };
            self.sheets[i].text = Some(taken(st, &css));
        }
        self.sheets[i].text.clone()
    }

    fn own(&mut self, st: &DocState) -> Option<Text> {
        if self.own.is_none() {
            self.own = st.services.style.source(None, false);
        }
        Some(Text {
            css: "".into(),
            source: Arc::clone(self.own.as_ref()?),
        })
    }
}

fn taken(st: &DocState, css: &Arc<str>) -> Text {
    let quirks = st.doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
    let source = st.services.style.source(Some(css), quirks);
    Text {
        css: Arc::clone(css),
        source: source.unwrap_or_else(|| Arc::new(Nothing)),
    }
}

/// Of a style engine that keeps no sources (tests).
struct Nothing;

impl SheetSource for Nothing {
    fn rules(&self) -> &[SourceRule] {
        &[]
    }
    fn keyframes(&self) -> &[lumen_common::inspect::SourceKeyframes] {
        &[]
    }
    fn layers(&self) -> &[String] {
        &[]
    }
    fn matching(&self, _: &StyleInput<'_>, _: &StyleMap, _: NodeId, _: NodeId) -> Vec<SourceMatch> {
        Vec::new()
    }
}

/// The imports of `main` in the order their sheets are in (depth first).
fn imported(
    main: &Arc<dyn Stylesheet>,
    sheets: &[Arc<dyn Stylesheet>],
) -> Vec<lumen_common::style::StyleImport> {
    fn walk(
        sheet: &Arc<dyn Stylesheet>,
        sheets: &mut &[Arc<dyn Stylesheet>],
        out: &mut Vec<lumen_common::style::StyleImport>,
        depth: usize,
    ) {
        // The last of the sheets is that of the last import, and what is
        // before it belongs to its own imports first.
        for import in sheet.imports().into_iter().rev() {
            let Some((last, rest)) = sheets.split_last() else {
                return;
            };
            *sheets = rest;
            out.push(import);
            if depth < crate::css::MAX_IMPORT_DEPTH {
                walk(last, sheets, out, depth + 1);
            }
        }
    }
    let mut out = Vec::new();
    let mut rest = sheets;
    walk(main, &mut rest, &mut out, 0);
    out.reverse();
    out
}

fn fetched(st: &DocState, url: &Url) -> Option<String> {
    let request = Request {
        checks: Vec::new(),
        ..Request::from_client(url.clone(), Destination::Style, &st.client())
    };
    let fetcher = &st.services.fetcher;
    let response = match fetcher.plain() {
        Some(plain) => plain.fetch(&request),
        None => fetcher.fetch(&request),
    }
    .ok()?;
    let charset = response.charset().map(str::to_owned);
    let (css, _) = crate::css::decode_css(&response.body, charset.as_deref(), st.encoding);
    Some(css)
}

/// Where a layer is among `order` (all of them as first named): what is
/// outside of a layer's sub-layers comes after them, and what is in none last.
fn layer_rank(order: &[String], layer: Option<&str>) -> Vec<usize> {
    let mut rank = Vec::new();
    if let Some(layer) = layer {
        let mut whole = String::new();
        for part in layer.split('.') {
            if !whole.is_empty() {
                whole.push('.');
            }
            whole.push_str(part);
            rank.push(order.iter().position(|l| *l == whole).unwrap_or(0));
        }
    }
    rank.push(usize::MAX);
    rank
}

impl Inspector {
    /// What the sheets have for `node`, the weakest first, by pseudo-element.
    fn matched(&mut self, st: &DocState, node: NodeId) -> Vec<(Option<String>, Json)> {
        let texts: Vec<Option<Text>> = (0..self.styles.sheets.len())
            .map(|i| self.styles.text(st, i))
            .collect();
        let own = self.styles.own(st);
        let (input, map) = input(st);
        let mut order: Vec<String> = Vec::new();
        let whole = |sheet: &Sheet, layer: &str| match &sheet.layer {
            Some(outer) => format!("{outer}.{layer}"),
            None => layer.to_owned(),
        };
        for (sheet, text) in self.styles.sheets.iter().zip(&texts) {
            let names = text.iter().flat_map(|t| t.source.layers());
            for name in sheet.layer.iter().cloned().chain(names.map(|l| whole(sheet, l))) {
                if !order.contains(&name) {
                    order.push(name);
                }
            }
        }
        let mut layered: Vec<(Vec<usize>, Found<'_>)> = Vec::new();
        for (n, (sheet, text)) in self.styles.sheets.iter().zip(&texts).enumerate() {
            let Some(text) = text else { continue };
            let applies = |q: &String| {
                let style = &st.services.style;
                style.media_matches(q, &st.media).unwrap_or(false)
            };
            if !sheet.media.iter().all(applies) || st.sheet_disabled(sheet.owner) {
                continue;
            }
            for m in text.source.matching(&input, map, sheet.scope, node) {
                let rule = &text.source.rules()[m.rule];
                let layer = match (&rule.layer, &sheet.layer) {
                    (Some(l), _) => Some(whole(sheet, l)),
                    (None, outer) => outer.clone(),
                };
                layered.push((
                    layer_rank(&order, layer.as_deref()),
                    Found {
                        sheet: Some(sheet),
                        text,
                        rank: (true, 0, m.specificity, n, m.rule),
                        m,
                    },
                ));
            }
        }
        if let Some(own) = &own {
            // (Its rules are for every tree.)
            let scope = st
                .doc
                .containing_shadow_root(node)
                .unwrap_or(NodeId::ROOT);
            for m in own.source.matching(&input, map, scope, node) {
                layered.push((
                    Vec::new(),
                    Found {
                        sheet: None,
                        text: own,
                        rank: (false, 0, m.specificity, 0, m.rule),
                        m,
                    },
                ));
            }
        }
        layered.sort_by(|(la, a), (lb, b)| {
            (a.rank.0, la, a.rank).cmp(&(b.rank.0, lb, b.rank))
        });
        let mut animations = Vec::new();
        let mut lines: HashMap<*const u8, Lines> = HashMap::new();
        let mut out: Vec<(Option<String>, Vec<Json>)> = vec![(None, Vec::new())];
        for (_, found) in layered {
            let css = &found.text.css;
            for d in &found.text.source.rules()[found.m.rule].decls {
                if matches!(&*d.name, "animation" | "animation-name") {
                    let words = d.value.split([' ', ',']).filter(|w| !w.is_empty());
                    animations.extend(words.map(str::to_owned));
                }
            }
            let lines = lines
                .entry(css.as_ptr())
                .or_insert_with(|| Lines::of(css));
            let json = rule_json(&found, lines);
            match out.iter_mut().find(|(p, _)| *p == found.m.pseudo) {
                Some((_, list)) => list.push(json),
                None => out.push((found.m.pseudo.clone(), vec![json])),
            }
        }
        self.styles.animations = animations;
        out.into_iter()
            .map(|(pseudo, list)| (pseudo, Json::Arr(list)))
            .collect()
    }

    /// The `@keyframes` an `animation` of the rules matched last names.
    fn keyframes(&mut self, st: &DocState) -> Json {
        let names = std::mem::take(&mut self.styles.animations);
        let mut out = Vec::new();
        if names.is_empty() {
            return Json::Arr(out);
        }
        for i in 0..self.styles.sheets.len() {
            let Some(text) = self.styles.text(st, i) else {
                continue;
            };
            let lines = Lines::of(&text.css);
            let id = &self.styles.sheets[i].id;
            for k in text.source.keyframes().iter().filter(|k| names.contains(&k.name)) {
                let frames: Json = k
                    .frames
                    .iter()
                    .map(|(selector, body, decls)| {
                        obj! {
                            "keyText": obj! { "text": selector.as_str() },
                            "style": style_json(id, body, decls, &text.css, &lines),
                        }
                    })
                    .collect();
                out.push(obj! {
                    "animationName": obj! { "text": k.name.as_str() },
                    "keyframes": frames,
                });
            }
        }
        Json::Arr(out)
    }
}

fn rule_json(found: &Found<'_>, lines: &Lines) -> Json {
    let rule = &found.text.source.rules()[found.m.rule];
    let text = &*found.text.css;
    let id = found.sheet.map(|s| s.id.as_str());
    let named = |name: &str| -> Json {
        rule.conditions
            .iter()
            .filter(|c| c.name == name)
            .map(|c| obj! { "text": c.text.as_str(), "source": "mediaRule" })
            .collect()
    };
    let mut nesting = Vec::new();
    let mut at = rule.parent;
    while let Some(p) = at {
        let outer = &found.text.source.rules()[p];
        nesting.push(Json::from(outer.selectors.join(", ")));
        at = outer.parent;
    }
    let mut json = obj! {
        "origin": match found.sheet {
            None => "user-agent",
            Some(s) if s.id.starts_with('t') => "inspector",
            Some(_) => "regular",
        },
        "selectorList": obj! {
            "text": rule.selectors.join(", "),
            "selectors": rule.selectors.iter().map(|s| obj! { "text": s.as_str() }).collect::<Json>(),
        },
        "media": named("media"),
        "supports": named("supports"),
        "containerQueries": named("container"),
        "scopes": named("scope"),
        "layers": rule.layer.iter().map(|l| obj! { "text": l.as_str() }).collect::<Json>(),
        "nestingSelectors": nesting,
    };
    let style = match (id, text.is_empty()) {
        (Some(id), _) => {
            json.set("styleSheetId", id);
            json.set("selectorRange", lines.range(text, &rule.selector_range));
            json.set("sourceURL", found.sheet.map(|s| s.url.as_str()));
            json.set("ownerNode", found.sheet.and_then(|s| s.owner).map(id_of));
            style_json(id, &rule.body, &rule.decls, text, lines)
        }
        // The browser's own: nothing to change there.
        _ => obj! {
            "cssProperties": rule.decls.iter().map(|d| obj! {
                "name": d.name.as_str(),
                "value": d.value.as_str(),
                "important": d.important,
                "parsedOk": d.valid,
                "longhandProperties": d.longhands.iter()
                    .map(|(n, v)| obj! { "name": n.as_str(), "value": v.as_str() })
                    .collect::<Json>(),
            }).collect::<Json>(),
        },
    };
    json.set("style", style);
    let (a, b, c) = found.m.specificity;
    obj! {
        "rule": json,
        "matchingSelectors": found.m.selectors.iter().copied().collect::<Json>(),
        "specificity": [a, b, c].into_iter().collect::<Json>(),
    }
}

impl DocState {
    fn inline_style(&self, node: NodeId) -> Json {
        let text = self
            .doc
            .element(node)
            .and_then(|e| e.attr("style"))
            .unwrap_or("");
        let quirks = self.doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
        let decls = self.services.style.source_block(text, quirks);
        let id = format!("i{}", node.index());
        style_json(&id, &(0..text.len()), &decls, text, &Lines::of(text))
    }

    /// A command of the protocol's `CSS` domain.
    pub(super) fn inspect_css(&mut self, tools: &mut Inspector, what: &str, params: &Json) -> Done {
        match what {
            "enable" => {
                tools.styles.enabled = true;
                self.inspect_sheets(tools);
                Ok(obj! {})
            }
            "disable" => {
                tools.styles.enabled = false;
                Ok(obj! {})
            }
            "getMatchedStylesForNode" => {
                let node = node_param(self, params)?;
                if !self.doc.node(node).is_element() {
                    return Err("Node is not an Element".to_owned());
                }
                self.update_style();
                self.flush_layout();
                tools.styles.refresh(self);
                let mut own = tools.matched(self, node).into_iter();
                let keyframes = tools.keyframes(self);
                let rules = own.next().map(|(_, rules)| rules);
                let pseudos: Json = own
                    .map(|(name, rules)| obj! { "pseudoType": name, "matches": rules })
                    .collect();
                let mut inherited = Vec::new();
                let mut up = self.doc.flat_parent(node);
                while let Some(a) = up {
                    if self.doc.node(a).is_element() {
                        let rules = tools.matched(self, a).into_iter().next();
                        inherited.push(obj! {
                            "nodeId": id_of(a),
                            "inlineStyle": self.inline_style(a),
                            "matchedCSSRules": rules.map(|(_, r)| r),
                        });
                    }
                    up = self.doc.flat_parent(a);
                }
                Ok(obj! {
                    "inlineStyle": self.inline_style(node),
                    "matchedCSSRules": rules,
                    "pseudoElements": pseudos,
                    "inherited": inherited,
                    "cssKeyframesRules": keyframes,
                })
            }
            "getStyleSheetText" => {
                tools.styles.refresh(self);
                let i = self.sheet_param(tools, params)?;
                let text = tools
                    .styles
                    .text(self, i)
                    .ok_or("The text of this style sheet is not available")?;
                Ok(obj! { "text": &*text.css })
            }
            "getStyleSheets" => {
                tools.styles.refresh(self);
                let all = tools.styles.sheets.iter().map(Sheet::header);
                Ok(obj! { "headers": all.collect::<Json>() })
            }
            "setStyleSheetText" => {
                tools.styles.refresh(self);
                let i = self.sheet_param(tools, params)?;
                let text = params.str("text").unwrap_or_default();
                self.set_sheet_text(tools, i, text);
                Ok(obj! {})
            }
            "setStyleTexts" => {
                tools.styles.refresh(self);
                let edits = params.array("edits");
                // From the end on: what comes before keeps its place.
                for edit in edits.iter().rev() {
                    let new = edit.str("text").unwrap_or_default();
                    self.edit_sheet(tools, edit, edit.get("range"), new)?;
                }
                Ok(obj! {})
            }
            "setRuleSelector" | "setMediaText" | "setKeyframeKey" => {
                tools.styles.refresh(self);
                let new = params.str("selector").or(params.str("text"));
                self.edit_sheet(tools, params, params.get("range"), new.unwrap_or_default())?;
                Ok(obj! {})
            }
            "createStyleSheet" => {
                let node = params.num("nodeId").map(|_| node_param(self, params));
                let scope = match node.transpose()? {
                    Some(node) => self.doc.containing_shadow_root(node),
                    None => None,
                }
                .unwrap_or(NodeId::ROOT);
                let id = TOOLS_SHEET - scope.index() as u32;
                if !tools.styles.constructed.contains_key(&id) {
                    tools.styles.constructed.insert(id, "".into());
                    self.set_constructed_sheet(id, "");
                    self.flatten_sheets();
                }
                Ok(obj! { "styleSheetId": format!("t{id}") })
            }
            "addRule" => {
                tools.styles.refresh(self);
                let i = self.sheet_param(tools, params)?;
                let text = tools.styles.text(self, i).ok_or("No such style sheet")?;
                let rule = params.str("ruleText").unwrap_or_default();
                let mut css = text.css.to_string();
                if !css.is_empty() && !css.ends_with('\n') {
                    css.push('\n');
                }
                let start = css.len();
                css.push_str(rule);
                self.set_sheet_text(tools, i, &css);
                let lines = Lines::of(&css);
                Ok(obj! { "range": lines.range(&css, &(start..css.len())) })
            }
            "forcePseudoState" => {
                let node = self.element_param(params)?;
                let mut on = ElementState::NONE;
                for class in params.array("forcedPseudoClasses") {
                    on = on.union(match class.as_str().unwrap_or_default() {
                        "hover" => ElementState::HOVER,
                        "active" => ElementState::ACTIVE,
                        "focus" => ElementState::FOCUS,
                        "focus-within" => ElementState::FOCUS_WITHIN,
                        "focus-visible" => ElementState::FOCUS_VISIBLE,
                        "target" => ElementState::TARGET,
                        "visited" => ElementState::VISITED,
                        _ => ElementState::NONE,
                    });
                }
                let before = tools.styles.forced.remove(&node).unwrap_or(ElementState::NONE);
                self.doc
                    .set_element_state(node, before.difference(on), false);
                if !on.is_empty() {
                    tools.styles.forced.insert(node, on);
                    self.doc.set_element_state(node, on, true);
                }
                Ok(obj! {})
            }
            "getPlatformFontsForNode" => {
                let node = node_param(self, params)?;
                self.update_style();
                self.flush_layout();
                Ok(obj! { "fonts": self.used_fonts(node) })
            }
            "getMediaQueries" => Ok(obj! { "medias": Json::Arr(Vec::new()) }),
            _ => Err(super::unknown("CSS", what)),
        }
    }

    fn sheet_param(&self, tools: &Inspector, params: &Json) -> Result<usize, String> {
        let id = params.str("styleSheetId").unwrap_or_default();
        let found = tools.styles.sheets.iter().position(|s| s.id == id);
        found.ok_or_else(|| "No style sheet with given id found".to_owned())
    }

    /// Put `new` in the place `range` of the sheet or `style` attribute that
    /// `at` names.
    fn edit_sheet(
        &mut self,
        tools: &mut Inspector,
        at: &Json,
        range: Option<&Json>,
        new: &str,
    ) -> Result<(), String> {
        const NO_RANGE: &str = "The range is not in the style sheet";
        let range = range.ok_or(NO_RANGE)?;
        let id = at.str("styleSheetId").unwrap_or_default();
        if let Some(node) = id.strip_prefix('i') {
            let node = node.parse::<usize>().unwrap_or(usize::MAX);
            if node >= self.doc.len() {
                return Err("Could not find node with given id".to_owned());
            }
            let node = NodeId::from_index(node);
            let text = self.doc.element(node).and_then(|e| e.attr("style"));
            let mut text = text.unwrap_or("").to_owned();
            let range = Lines::of(&text).bytes(&text, range).ok_or(NO_RANGE)?;
            text.replace_range(range, new);
            if text.trim().is_empty() {
                self.doc.remove_attribute(node, "style");
            } else {
                self.doc.set_attribute(node, "style", text);
            }
            return Ok(());
        }
        let i = self.sheet_param(tools, at)?;
        let text = tools.styles.text(self, i).ok_or(NO_RANGE)?;
        let mut css = text.css.to_string();
        let range = Lines::of(&css).bytes(&css, range).ok_or(NO_RANGE)?;
        css.replace_range(range, new);
        self.set_sheet_text(tools, i, &css);
        Ok(())
    }

    fn set_sheet_text(&mut self, tools: &mut Inspector, i: usize, css: &str) {
        let sheet = &mut tools.styles.sheets[i];
        let id = sheet.id.clone();
        let text: Arc<str> = css.into();
        if let Some(number) = id
            .strip_prefix(['c', 't'])
            .and_then(|n| n.parse::<u32>().ok())
        {
            tools.styles.constructed.insert(number, Arc::clone(&text));
            self.set_constructed_sheet(number, css);
        } else {
            let media = crate::css::media_refs(&sheet.media);
            let quirks = self.doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
            let style = &self.services.style;
            let parsed = style.parse_stylesheet_quirks(css, &sheet.url, &media, quirks);
            let parsed = match &sheet.layer {
                Some(layer) => parsed.prefixed_layers(layer).unwrap_or(parsed),
                None => parsed,
            };
            for source in &mut self.sources {
                for old in &mut source.sheets {
                    if Arc::ptr_eq(old, &sheet.parsed) {
                        *old = Arc::clone(&parsed);
                    }
                }
            }
            sheet.parsed = parsed;
            sheet.text = Some(taken(self, &text));
            self.flatten_sheets();
        }
        tools.event("CSS.styleSheetChanged", obj! { "styleSheetId": id });
    }

    /// Tell of sheets that came and went.
    pub(super) fn inspect_sheets(&mut self, tools: &mut Inspector) {
        if !tools.styles.enabled {
            return;
        }
        let before: Vec<(String, *const u8)> = (tools.styles.sheets.iter())
            .map(|s| (s.id.clone(), Arc::as_ptr(&s.parsed).cast()))
            .collect();
        tools.styles.refresh(self);
        let sheets = &tools.styles.sheets;
        let here = |id: &str| sheets.iter().any(|s| s.id == *id);
        let gone: Vec<String> = (before.iter())
            .filter(|(id, _)| !here(id))
            .map(|(id, _)| id.clone())
            .collect();
        let news: Vec<(&str, Json)> = (sheets.iter())
            .filter_map(|s| match before.iter().find(|(id, _)| *id == s.id) {
                None => Some(("CSS.styleSheetAdded", obj! { "header": s.header() })),
                Some((_, p)) if *p != Arc::as_ptr(&s.parsed).cast() => {
                    let id = obj! { "styleSheetId": s.id.as_str() };
                    Some(("CSS.styleSheetChanged", id))
                }
                Some(_) => None,
            })
            .collect();
        for (method, params) in news {
            tools.event(method, params);
        }
        for id in gone {
            tools.event("CSS.styleSheetRemoved", obj! { "styleSheetId": id });
        }
    }

    /// The states the user holds on stay on, whatever the pointer does.
    pub(super) fn hold_states(&mut self, tools: &Inspector) {
        for (&node, &on) in &tools.styles.forced {
            if !self.doc.is_recycled(node) && !self.doc.element_state(node).contains(on) {
                self.doc.set_element_state(node, on, true);
            }
        }
    }

    /// The fonts of the text in `node`, by how many characters they draw.
    fn used_fonts(&self, node: NodeId) -> Json {
        let mut counts: Vec<(lumen_common::text::FontKey, usize)> = Vec::new();
        for f in &self.layout.fragments {
            let lumen_common::layout::FragmentKind::Text(text) = &f.kind else {
                continue;
            };
            let Some(n) = f.node else { continue };
            if n != node && !self.doc.ancestors(n).any(|a| a == node) {
                continue;
            }
            for g in text.glyphs.iter() {
                match counts.iter_mut().find(|(k, _)| *k == g.font) {
                    Some((_, count)) => *count += 1,
                    None => counts.push((g.font, 1)),
                }
            }
        }
        let mut names: Vec<(String, bool, usize)> = Vec::new();
        for (key, count) in counts {
            let Some((name, web)) = self.services.text.face_name(key) else {
                continue;
            };
            match names.iter_mut().find(|(n, ..)| *n == name) {
                Some((.., all)) => *all += count,
                None => names.push((name, web, count)),
            }
        }
        names.sort_by_key(|(.., n)| std::cmp::Reverse(*n));
        names
            .into_iter()
            .map(|(name, web, count)| {
                obj! { "familyName": name, "isCustomFont": web, "glyphCount": count }
            })
            .collect()
    }
}
