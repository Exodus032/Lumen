//! XML parsing and serialization for `DOMParser`, `XMLSerializer` and the
//! markup members of nodes in script-created XML documents. The parser
//! reports what libxml2 (Chrome) reports, at the same position; the
//! serializer is the DOM Parsing algorithm with its namespace prefix map.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use lumen_common::dom::xml::{HTML_NS, XML_NS, XMLNS_NS, XmlNode, split_name};
use lumen_common::dom::{Attribute, Document, ElementData, Namespace, NodeData, NodeId};

/// Nested entity references and the text they may expand to in total.
const MAX_ENTITY_DEPTH: u32 = 20;
const MAX_ENTITY_BYTES: usize = 10_000_000;
/// Reported errors per document (Blink's limit).
const MAX_ERRORS: usize = 25;
/// Open elements (Blink's limit).
const MAX_DEPTH: usize = 5000;

/// An error message and its place.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct XmlError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// Resolves a named character reference of the XHTML DTDs.
pub(crate) type Entities<'a> = &'a dyn Fn(&str) -> Option<String>;

pub(crate) struct Parsed {
    pub errors: Vec<XmlError>,
    /// The XML declaration's pseudo-attributes, normalized.
    pub declaration: Option<String>,
}

struct Open {
    node: NodeId,
    name: String,
    line: usize,
    /// Length of `Parser::scopes` before this element's declarations.
    scopes: usize,
}

struct Parser<'a, 'd> {
    doc: &'d mut Document,
    root: NodeId,
    src: &'a str,
    pos: usize,
    /// Position reported while an attribute's replacement text is parsed (its
    /// reference); replacement text in content reports its own positions.
    outer: Option<usize>,
    whole: &'a str,
    /// The line (from 1) of an offset in `whole`; both only grow.
    line: (usize, usize),
    open: Vec<Open>,
    /// Prefixes in declaration order, innermost last (see `uris`).
    scopes: Vec<String>,
    /// The URIs each prefix of `scopes` stands for, innermost last.
    uris: HashMap<String, Vec<String>>,
    entities: HashMap<String, String>,
    xhtml_entities: bool,
    /// An external subset, never read, may declare any entity.
    external_subset: bool,
    named: Entities<'a>,
    text: String,
    expanded: usize,
    depth: u32,
    errors: Vec<XmlError>,
}

type Res<T> = Result<T, ()>;

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)
}

pub(crate) fn is_name_start(c: char) -> bool {
    matches!(c, ':' | '_' | 'A'..='Z' | 'a'..='z'
        | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2ff}'
        | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}'
        | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}'
        | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
}

pub(crate) fn is_name_char(c: char) -> bool {
    is_name_start(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
}

/// Append the document `src` to the empty node `root`.
pub(crate) fn parse_document(
    doc: &mut Document,
    root: NodeId,
    src: &str,
    named: Entities<'_>,
) -> Parsed {
    let src = normalize(src);
    let mut p = Parser::new(doc, root, &src, named);
    let declaration = p.document().unwrap_or(None);
    // Blink creates the text node when text starts and fills it at the next
    // markup: an error in between leaves it empty.
    if !p.text.is_empty()
        && let Some(o) = p.open.last()
    {
        let t = p.doc.create_text("");
        p.doc.append_child(o.node, t);
    }
    Parsed {
        errors: p.errors,
        declaration,
    }
}

/// Parse `src` as content of `context`; `None` when it is not well-formed.
pub(crate) fn parse_fragment(
    doc: &mut Document,
    context: NodeId,
    src: &str,
    named: Entities<'_>,
) -> Option<Vec<NodeId>> {
    let mut declared = Vec::new();
    for n in std::iter::once(context).chain(doc.ancestors(context)) {
        let Some(e) = doc.element(n) else { continue };
        for a in &e.attrs {
            if doc.attribute_namespace(n, &a.name) == XMLNS_NS {
                let (prefix, local) = split_name(&a.name);
                let name = if prefix.is_some() { local } else { "" };
                declared.push((name.to_owned(), a.value.clone()));
            }
        }
        let uri = doc.namespace_uri(e.namespace).to_owned();
        let prefix = doc.prefix(n).unwrap_or("").to_owned();
        declared.push((prefix, uri));
    }
    let src = normalize(src);
    let root = doc.create_element("#document-fragment", Vec::new());
    let mut p = Parser::new(doc, root, &src, named);
    for (prefix, uri) in declared.into_iter().rev() {
        p.declare(prefix, uri);
    }
    p.open.push(Open {
        node: root,
        name: String::new(),
        line: 1,
        scopes: 0,
    });
    let ok = p.content(0).and_then(|()| {
        p.flush();
        if p.pos < p.src.len() || p.open.len() > 1 {
            Err(())
        } else {
            Ok(())
        }
    });
    let ok = ok.is_ok() && p.errors.is_empty();
    let nodes: Vec<NodeId> = doc.children(root).collect();
    for &n in &nodes {
        doc.detach(n);
    }
    ok.then_some(nodes)
}

/// XML 1.0 §2.11: every line break is one `\n`.
fn normalize(src: &str) -> Cow<'_, str> {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    if src.contains('\r') {
        Cow::Owned(src.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(src)
    }
}

impl<'a, 'd> Parser<'a, 'd> {
    fn new(doc: &'d mut Document, root: NodeId, src: &'a str, named: Entities<'a>) -> Self {
        Parser {
            doc,
            root,
            src,
            pos: 0,
            outer: None,
            whole: src,
            line: (0, 1),
            open: Vec::new(),
            scopes: Vec::new(),
            uris: HashMap::new(),
            entities: HashMap::new(),
            xhtml_entities: false,
            external_subset: false,
            named,
            text: String::new(),
            expanded: 0,
            depth: 0,
            errors: Vec::new(),
        }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn eat(&mut self, s: &str) -> bool {
        let hit = self.rest().starts_with(s);
        if hit {
            self.pos += s.len();
        }
        hit
    }

    fn space(&mut self) -> bool {
        let rest = self.rest();
        let n = rest.len() - rest.trim_start_matches(is_space).len();
        self.pos += n;
        n > 0
    }

    fn name(&mut self) -> Option<&'a str> {
        let rest = self.rest();
        if !rest.starts_with(is_name_start) {
            return None;
        }
        let end = rest.find(|c| !is_name_char(c)).unwrap_or(rest.len());
        self.pos += end;
        Some(&rest[..end])
    }

    /// The line of the current position.
    fn line(&mut self) -> usize {
        let at = self.outer.unwrap_or(self.pos);
        let (from, line) = self.line;
        let line = line + self.whole[from..at].matches('\n').count();
        self.line = (at, line);
        line
    }

    /// Record an error at the current position; parsing goes on. (As Blink
    /// does, one that shares its line or its column with the last recorded
    /// error is dropped.)
    fn report(&mut self, message: impl Into<String>) {
        let line = self.line();
        // (The column is counted from the start of the line: not for every
        // error of a line.)
        if self.errors.len() == MAX_ERRORS || self.errors.last().is_some_and(|e| e.line == line) {
            return;
        }
        let before = &self.whole[..self.outer.unwrap_or(self.pos)];
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let column = before[line_start..].chars().count() + 1;
        if self.errors.last().is_none_or(|e| e.column != column) {
            self.errors.push(XmlError {
                line,
                column,
                message: message.into(),
            });
        }
    }

    /// Record an error that ends the document.
    fn fail<T>(&mut self, message: impl Into<String>) -> Res<T> {
        self.report(message);
        Err(())
    }

    fn append(&mut self, node: NodeId) {
        let parent = self.open.last().map_or(self.root, |o| o.node);
        self.doc.append_child(parent, node);
    }

    fn flush(&mut self) {
        if !self.text.is_empty() {
            let text = std::mem::take(&mut self.text);
            let t = self.doc.create_text(text);
            self.append(t);
        }
    }

    fn document(&mut self) -> Res<Option<String>> {
        if self.src.is_empty() {
            return self.fail("Document is empty\n");
        }
        let mut declaration = None;
        if self.src.starts_with("<?xml") && self.src[5..].starts_with(is_space) {
            declaration = Some(self.declaration()?);
        }
        let mut doctype = false;
        loop {
            self.space();
            if self.eat("<?") {
                self.instruction()?;
            } else if self.eat("<!--") {
                self.comment()?;
            } else if !doctype && self.rest().starts_with("<!DOCTYPE") {
                self.doctype()?;
                doctype = true;
            } else {
                break;
            }
        }
        if !self.rest().starts_with('<') {
            // (No line break when the document starts with the text.)
            let newline = if self.pos > 0 { "\n" } else { "" };
            return self.fail(format!("Start tag expected, '<' not found{newline}"));
        }
        self.pos += 1;
        self.start_tag()?;
        self.content(0)?;
        if !self.open.is_empty() {
            return self.unclosed();
        }
        loop {
            self.space();
            if self.eat("<?") {
                self.instruction()?;
            } else if self.eat("<!--") {
                self.comment()?;
            } else if self.pos < self.src.len() {
                return self.fail("Extra content at the end of the document\n");
            } else {
                return Ok(declaration);
            }
        }
    }

    fn unclosed<T>(&mut self) -> Res<T> {
        let message = match self.open.last() {
            Some(o) => format!("Premature end of data in tag {} line {}\n", o.name, o.line),
            None => "Extra content at the end of the document\n".to_owned(),
        };
        self.fail(message)
    }

    fn declaration(&mut self) -> Res<String> {
        self.pos += 5;
        let mut out = String::new();
        for (i, key) in ["version", "encoding", "standalone"]
            .into_iter()
            .enumerate()
        {
            self.space();
            if !self.eat(key) {
                if i == 0 {
                    return self.fail("Malformed declaration expecting version\n");
                }
                continue;
            }
            self.space();
            if !self.eat("=") {
                return self.fail("expected '='\n");
            }
            self.space();
            let Some(quote) = self.peek().filter(|c| matches!(c, '"' | '\'')) else {
                return self.fail("String not started expecting ' or \"\n");
            };
            let rest = &self.rest()[1..];
            let Some(end) = rest.find(quote) else {
                return self.fail("String not closed expecting \" or '\n");
            };
            let value = &rest[..end];
            self.pos += end + 2;
            if i == 0 && !value.starts_with("1.") {
                return self.fail(format!("Unsupported version '{value}'\n"));
            }
            if i > 0 {
                out.push(' ');
            }
            out.push_str(&format!("{key}=\"{value}\""));
        }
        self.space();
        if !self.eat("?>") {
            return self.fail("parsing XML declaration: '?>' expected\n");
        }
        Ok(out)
    }

    fn instruction(&mut self) -> Res<()> {
        let Some(target) = self.name() else {
            return self.fail("xmlParsePI : no target name\n");
        };
        if target.eq_ignore_ascii_case("xml") {
            return self.fail(if target == "xml" {
                "XML declaration allowed only at the start of the document\n"
            } else {
                "Invalid PI name\n"
            });
        }
        if !self.space() && !self.rest().starts_with("?>") {
            return self.fail(format!("ParsePI: PI {target} space expected\n"));
        }
        let Some(end) = self.rest().find("?>") else {
            self.pos = self.src.len();
            return self.fail(format!("ParsePI: PI {target} never end ...\n"));
        };
        let data = &self.rest()[..end];
        self.pos += end + 2;
        self.flush();
        let n = self.doc.create_node(NodeData::Comment(data.to_owned()));
        self.doc.set_xml_node(
            n,
            XmlNode::Instruction {
                target: target.into(),
            },
        );
        self.append(n);
        Ok(())
    }

    fn comment(&mut self) -> Res<()> {
        let rest = self.rest();
        let Some(end) = rest.find("--") else {
            self.pos = self.src.len();
            return self.fail("Comment not terminated\n");
        };
        self.pos += end;
        if !self.eat("-->") {
            if !self.rest()[2..].contains("-->") {
                self.pos = self.src.len();
                return self.fail("Comment not terminated\n");
            }
            let shown: String = rest[..end].chars().take(50).collect();
            return self.fail(format!("Double hyphen within comment: <!--{shown}\n"));
        }
        self.flush();
        let n = self
            .doc
            .create_node(NodeData::Comment(rest[..end].to_owned()));
        self.append(n);
        Ok(())
    }

    fn quoted(&mut self) -> Res<&'a str> {
        let Some(quote) = self.peek().filter(|c| matches!(c, '"' | '\'')) else {
            return self.fail("SystemLiteral \" or ' expected\n");
        };
        let rest = &self.rest()[1..];
        let Some(end) = rest.find(quote) else {
            self.pos = self.src.len();
            return self.fail("Unfinished System or Public ID \" or ' expected\n");
        };
        self.pos += end + 2;
        Ok(&rest[..end])
    }

    /// `SYSTEM "s"` / `PUBLIC "p" "s"`.
    fn external_id(&mut self) -> Res<(&'a str, &'a str)> {
        if self.eat("SYSTEM") {
            self.space();
            Ok(("", self.quoted()?))
        } else if self.eat("PUBLIC") {
            self.space();
            let public = self.quoted()?;
            self.space();
            Ok((public, self.quoted()?))
        } else {
            Ok(("", ""))
        }
    }

    fn doctype(&mut self) -> Res<()> {
        self.pos += "<!DOCTYPE".len();
        self.space();
        let Some(name) = self.name() else {
            return self.fail("xmlParseDocTypeDecl : no DOCTYPE name !\n");
        };
        self.space();
        let (public, system) = self.external_id()?;
        self.xhtml_entities = public.starts_with("-//W3C//DTD XHTML ")
            || public.starts_with("-//WAPFORUM//DTD XHTML ");
        self.external_subset = !system.is_empty();
        self.space();
        if self.eat("[") {
            self.internal_subset()?;
            self.space();
        }
        if !self.eat(">") {
            return self.fail("DOCTYPE improperly terminated\n");
        }
        let n = self.doc.create_node(NodeData::Doctype {
            name: name.to_owned(),
        });
        self.doc.set_xml_node(
            n,
            XmlNode::Doctype {
                public_id: public.into(),
                system_id: system.into(),
            },
        );
        self.append(n);
        Ok(())
    }

    fn internal_subset(&mut self) -> Res<()> {
        loop {
            self.space();
            if self.eat("]") {
                return Ok(());
            }
            if self.eat("<!--") {
                match self.rest().find("-->") {
                    Some(end) => self.pos += end + 3,
                    None => return self.fail("Comment not terminated\n"),
                }
            } else if self.eat("<!ENTITY") {
                self.space();
                let parameter = self.eat("%");
                self.space();
                let Some(name) = self.name() else {
                    return self.fail("xmlParseEntityDecl: no name\n");
                };
                self.space();
                if matches!(self.peek(), Some('"' | '\'')) {
                    let value = self.quoted()?;
                    let value = self.character_references(value)?;
                    // The first declaration of a name binds.
                    if !parameter {
                        self.entities.entry(name.to_owned()).or_insert(value);
                    }
                }
                match self.rest().find('>') {
                    Some(end) => self.pos += end + 1,
                    None => {
                        return self.fail(format!(
                            "xmlParseEntityDecl: entity {name} not terminated\n"
                        ));
                    }
                }
            } else if self.rest().starts_with("<!") || self.rest().starts_with("<?") {
                // Element, attribute-list and notation declarations: no
                // validation here.
                let mut quote = None;
                let end = self.rest().find(|c| match quote {
                    Some(q) => {
                        if c == q {
                            quote = None;
                        }
                        false
                    }
                    None => {
                        if matches!(c, '"' | '\'') {
                            quote = Some(c);
                        }
                        c == '>'
                    }
                });
                match end {
                    Some(end) => self.pos += end + 1,
                    None => return self.fail("internal error: xmlParseInternalSubset\n"),
                }
            } else if self.eat("%") {
                self.name();
                self.eat(";");
            } else {
                return self.fail("internal error: xmlParseInternalSubset: error detected in Markup declaration\n");
            }
        }
    }

    /// Expand `&#…;` only (an entity declaration's literal).
    fn character_references(&mut self, value: &str) -> Res<String> {
        let mut out = String::with_capacity(value.len());
        let mut rest = value;
        while let Some(i) = rest.find("&#") {
            out.push_str(&rest[..i]);
            let Some(end) = rest[i..].find(';') else {
                break;
            };
            match char_code(&rest[i + 2..i + end]).and_then(char::from_u32) {
                Some(c) => out.push(c),
                None => return self.fail("xmlParseCharRef: invalid decimal value\n"),
            }
            rest = &rest[i + end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// After `&`: the replacement, `Err` text already reported.
    /// `Some(true)` marks an entity whose text is itself markup to parse.
    fn reference(&mut self) -> Res<(String, bool)> {
        if self.eat("#") {
            let rest = self.rest();
            let hex = rest.starts_with('x');
            let start = usize::from(hex);
            let end = rest[start..]
                .find(|c: char| !c.is_digit(if hex { 16 } else { 10 }))
                .map_or(rest.len(), |i| i + start);
            self.pos += end;
            if end == start || !self.rest().starts_with(';') {
                let kind = if hex { "hexadecimal" } else { "decimal" };
                return self.fail(format!("CharRef: invalid {kind} value\n"));
            }
            self.pos += 1;
            let code = char_code(&rest[..end]).unwrap_or(u32::MAX);
            return match char::from_u32(code).filter(|&c| is_xml_char(c)) {
                Some(c) => Ok((c.into(), false)),
                None if code >= 0x11_0000 => {
                    self.fail("xmlParseCharRef: character reference out of bounds\n")
                }
                None => self.fail(format!("xmlParseCharRef: invalid xmlChar value {code}\n")),
            };
        }
        let Some(name) = self.name() else {
            return self.fail("xmlParseEntityRef: no name\n");
        };
        if !self.eat(";") {
            return self.fail("EntityRef: expecting ';'\n");
        }
        let plain = match name {
            "lt" => "<",
            "gt" => ">",
            "amp" => "&",
            "quot" => "\"",
            "apos" => "'",
            _ => {
                if let Some(v) = self.entities.get(name) {
                    let v = v.clone();
                    self.expanded += v.len();
                    if self.depth >= MAX_ENTITY_DEPTH || self.expanded > MAX_ENTITY_BYTES {
                        return self.fail("Detected an entity reference loop\n");
                    }
                    return Ok((v, true));
                }
                let known = if self.xhtml_entities {
                    (self.named)(name)
                } else {
                    None
                };
                return match known {
                    Some(v) => Ok((v, false)),
                    None if self.external_subset => Ok((String::new(), false)),
                    None => self.fail(format!("Entity '{name}' not defined\n")),
                };
            }
        };
        Ok((plain.to_owned(), false))
    }

    /// Run `f` over an entity's replacement text (`at`: see `outer`).
    fn within(
        &mut self,
        text: &str,
        at: Option<usize>,
        f: impl FnOnce(&mut Parser<'_, '_>) -> Res<()>,
    ) -> Res<()> {
        let mut inner = Parser {
            doc: &mut *self.doc,
            root: self.root,
            src: text,
            pos: 0,
            outer: at,
            whole: if at.is_some() { self.whole } else { text },
            line: if at.is_some() { self.line } else { (0, 1) },
            open: std::mem::take(&mut self.open),
            scopes: std::mem::take(&mut self.scopes),
            uris: std::mem::take(&mut self.uris),
            entities: std::mem::take(&mut self.entities),
            xhtml_entities: self.xhtml_entities,
            external_subset: self.external_subset,
            named: self.named,
            text: std::mem::take(&mut self.text),
            expanded: self.expanded,
            depth: self.depth + 1,
            errors: std::mem::take(&mut self.errors),
        };
        let level = inner.open.len();
        let mut r = f(&mut inner);
        if r.is_ok() && inner.open.len() != level {
            r = inner.unclosed();
        }
        self.expanded = inner.expanded;
        self.open = inner.open;
        self.scopes = inner.scopes;
        self.uris = inner.uris;
        self.entities = inner.entities;
        self.text = inner.text;
        self.errors = inner.errors;
        r
    }

    /// Content up to the end of the input or the end tag that leaves `floor`
    /// open elements.
    fn content(&mut self, floor: usize) -> Res<()> {
        while self.open.len() > floor && self.pos < self.src.len() {
            let rest = self.rest();
            let end = rest.find(['<', '&']).unwrap_or(rest.len());
            if end > 0 {
                self.characters(&rest[..end])?;
                continue;
            }
            if self.eat("&") {
                let (text, markup) = self.reference()?;
                if markup && text.contains(['<', '&']) {
                    self.within(&text, None, |p| p.content(p.open.len() - 1))?;
                } else {
                    self.text.push_str(&text);
                }
            } else if self.eat("<!--") {
                self.comment()?;
            } else if self.eat("<![CDATA[") {
                let rest = self.rest();
                let Some(end) = rest.find("]]>") else {
                    self.pos = self.src.len();
                    let end = rest.char_indices().rev().nth(1).map_or(0, |(i, _)| i);
                    let shown: String = rest[..end].chars().take(50).collect();
                    return self.fail(format!("CData section not finished\n{shown}\n"));
                };
                self.pos += end + 3;
                self.flush();
                let n = self.doc.create_text(&rest[..end]);
                self.doc.set_xml_node(n, XmlNode::Cdata);
                self.append(n);
            } else if self.eat("<?") {
                self.instruction()?;
            } else if self.eat("</") {
                self.end_tag()?;
            } else {
                self.pos += 1;
                self.start_tag()?;
            }
        }
        Ok(())
    }

    fn characters(&mut self, run: &str) -> Res<()> {
        let bad = run.find("]]>");
        let invalid = run.find(|c| !is_xml_char(c));
        if let Some(i) = invalid.filter(|&i| bad.is_none_or(|b| i < b)) {
            self.text.push_str(&run[..i]);
            self.pos += i;
            let c = run[i..].chars().next().map_or(0, u32::from);
            return self.fail(format!("PCDATA invalid Char value {c}\n"));
        }
        if let Some(i) = bad {
            self.text.push_str(&run[..i]);
            self.pos += i;
            return self.fail("Sequence ']]>' not allowed in content\n");
        }
        self.text.push_str(run);
        self.pos += run.len();
        Ok(())
    }

    fn end_tag(&mut self) -> Res<()> {
        let name = self.name().unwrap_or("");
        self.space();
        if !self.eat(">") {
            return self.fail("expected '>'\n");
        }
        let Some(open) = self.open.last() else {
            return self.unclosed();
        };
        if open.name != name {
            let message = format!(
                "Opening and ending tag mismatch: {} line {} and {name}\n",
                open.name, open.line,
            );
            return self.fail(message);
        }
        self.flush();
        self.close();
        Ok(())
    }

    fn attribute_value(&mut self) -> Res<String> {
        let Some(quote) = self.peek().filter(|c| matches!(c, '"' | '\'')) else {
            return self.fail("AttValue: \" or ' expected\n");
        };
        self.pos += 1;
        let mut out = String::new();
        loop {
            let rest = self.rest();
            let Some(end) = rest.find([quote, '<', '&']) else {
                self.pos = self.src.len();
                return self.fail("AttValue: ' expected\n");
            };
            push_attribute_text(&mut out, &rest[..end]);
            self.pos += end;
            if self.eat("<") {
                self.pos -= 1;
                return self.fail("Unescaped '<' not allowed in attributes values\n");
            }
            if self.eat("&") {
                let (text, markup) = self.reference()?;
                if markup {
                    self.entity_in_attribute(&text, &mut out)?;
                } else {
                    out.push_str(&text);
                }
            } else {
                self.pos += 1;
                return Ok(out);
            }
        }
    }

    fn entity_in_attribute(&mut self, text: &str, out: &mut String) -> Res<()> {
        let at = self.outer.unwrap_or(self.pos);
        self.within(text, Some(at), |p| {
            while p.pos < p.src.len() {
                let rest = p.rest();
                let end = rest.find(['<', '&']).unwrap_or(rest.len());
                push_attribute_text(out, &rest[..end]);
                p.pos += end;
                if p.eat("<") {
                    return p.fail("'<' in entity is not allowed in attributes values\n");
                }
                if p.eat("&") {
                    let (text, markup) = p.reference()?;
                    if markup {
                        p.entity_in_attribute(&text, out)?;
                    } else {
                        out.push_str(&text);
                    }
                }
            }
            Ok(())
        })
    }

    fn lookup(&self, prefix: &str) -> Option<&str> {
        if prefix == "xml" {
            return Some(XML_NS);
        }
        self.uris.get(prefix)?.last().map(String::as_str)
    }

    fn declare(&mut self, prefix: String, uri: String) {
        match self.uris.get_mut(&prefix) {
            Some(uris) => uris.push(uri),
            None => {
                self.uris.insert(prefix.clone(), vec![uri]);
            }
        }
        self.scopes.push(prefix);
    }

    /// Leave the innermost open element.
    fn close(&mut self) {
        let Some(o) = self.open.pop() else { return };
        for prefix in self.scopes.drain(o.scopes..) {
            if let Some(uris) = self.uris.get_mut(&prefix) {
                uris.pop();
            }
        }
    }

    /// After `<`.
    fn start_tag(&mut self) -> Res<()> {
        let line = self.line();
        let Some(name) = self.name() else {
            if self.pos == self.src.len() {
                self.flush();
            }
            return self.fail("StartTag: invalid element name\n");
        };
        if !is_qname(name) {
            self.report(format!("Failed to parse QName '{name}'\n"));
        }
        let scopes = self.scopes.len();
        let mut attrs: Vec<Attribute> = Vec::new();
        let mut names = HashSet::new();
        loop {
            let spaced = self.space();
            if self.rest().starts_with('>') || self.rest().starts_with("/>") {
                break;
            }
            if !spaced && !attrs.is_empty() {
                return self.fail("attributes construct error\n");
            }
            if self.pos == self.src.len() {
                break;
            }
            let Some(key) = self.name() else {
                return self.fail("error parsing attribute name\n");
            };
            if !is_qname(key) {
                return self.fail(format!("Failed to parse QName '{key}'\n"));
            }
            self.space();
            if !self.eat("=") {
                return self.fail(format!(
                    "Specification mandates value for attribute {key}\n"
                ));
            }
            self.space();
            let value = self.attribute_value()?;
            if names.contains(key) {
                return self.fail(format!("Attribute {key} redefined\n"));
            }
            if key == "xmlns" {
                self.declare(String::new(), value.clone());
            } else if let Some(p) = key.strip_prefix("xmlns:") {
                if value.is_empty() {
                    self.report(format!("xmlns:{p}: Empty XML namespace is not allowed\n"));
                    continue;
                }
                self.declare(p.to_owned(), value.clone());
            }
            names.insert(key);
            attrs.push(Attribute::new(key, value));
        }
        let mut twins = Vec::new();
        let mut expanded = HashSet::new();
        for a in &attrs {
            let (Some(p), local) = split_name(&a.name) else {
                continue;
            };
            if p == "xmlns" {
                continue;
            }
            let Some(uri) = self.lookup(p) else {
                let element = split_name(name).1;
                let message =
                    format!("Namespace prefix {p} for {local} on {element} is not defined\n");
                return self.fail(message);
            };
            // Two prefixes of one namespace name the same attribute.
            if !expanded.insert((uri, local)) {
                twins.push(format!(
                    "Namespaced Attribute {local} in '{uri}' redefined\n"
                ));
            }
        }
        for message in twins {
            self.report(message);
        }
        let (prefix, local) = if is_qname(name) {
            split_name(name)
        } else {
            (None, name)
        };
        let uri = self.lookup(prefix.unwrap_or("")).map(str::to_owned);
        let (uri, prefix, local) = match (uri, prefix) {
            // The element keeps the whole name, in no namespace.
            (None, Some(p)) => {
                self.report(format!("Namespace prefix {p} on {local} is not defined\n"));
                (String::new(), None, name)
            }
            (uri, prefix) => (uri.unwrap_or_default(), prefix, local),
        };
        let Some(namespace) = self.doc.intern_namespace(&uri) else {
            return self.fail("Too many namespaces\n");
        };
        let element = self.doc.create_node(NodeData::Element(ElementData {
            namespace,
            ..ElementData::new(local, attrs)
        }));
        if let Some(p) = prefix {
            self.doc.set_xml_node(element, XmlNode::Prefix(p.into()));
        }
        self.flush();
        self.append(element);
        self.open.push(Open {
            node: element,
            name: name.to_owned(),
            line,
            scopes,
        });
        if self.open.len() > MAX_DEPTH {
            return self.fail("Excessive node nesting.");
        }
        if self.eat("/>") {
            self.close();
        } else if !self.eat(">") {
            return self.fail(format!("Couldn't find end of Start Tag {name}\n"));
        }
        Ok(())
    }
}

/// At most one colon, inside the name.
fn is_qname(name: &str) -> bool {
    match name.split_once(':') {
        Some((p, l)) => {
            !p.is_empty() && l.starts_with(|c| c != ':' && is_name_start(c)) && !l.contains(':')
        }
        None => true,
    }
}

/// Show what stopped the parser in the document, as Blink does: first in the
/// document element, or in an XHTML page of its own when there is none (or
/// it is an SVG image, which would not render the text).
pub(crate) fn show_errors(doc: &mut Document, root: NodeId, errors: &[XmlError]) {
    let text = errors.iter().fold(String::new(), |mut s, e| {
        s.push_str(&format!(
            "error on line {} at column {}: {}",
            e.line, e.column, e.message
        ));
        s
    });
    let element =
        |doc: &mut Document, parent: Option<NodeId>, name: &str, style: &str, text: &str| {
            let attrs = if style.is_empty() {
                Vec::new()
            } else {
                vec![Attribute::new("style", style)]
            };
            let n = doc.create_element(name, attrs);
            if !text.is_empty() {
                doc.append_text(n, text);
            }
            if let Some(p) = parent {
                doc.append_child(p, n);
            }
            n
        };
    let box_ = element(
        doc,
        None,
        "parsererror",
        "display: block; white-space: pre; border: 2px solid #c77; padding: 0 1em 0 1em; margin: 1em; background-color: #fdd; color: black",
        "",
    );
    let title = "This page contains the following errors:";
    element(doc, Some(box_), "h3", "", title);
    let mono = "font-family:monospace;font-size:12px";
    element(doc, Some(box_), "div", mono, &text);
    let below = "Below is a rendering of the page up to the first error.";
    element(doc, Some(box_), "h3", "", below);
    let top = doc.children(root).find(|&c| doc.node(c).is_element());
    match top {
        Some(top)
            if doc
                .element(top)
                .is_some_and(|e| e.namespace != Namespace::Svg) =>
        {
            match doc.node(top).first_child() {
                Some(first) => doc.insert_before(top, box_, first),
                None => doc.append_child(top, box_),
            }
        }
        svg => {
            let html = element(doc, None, "html", "", "");
            if svg.is_some() {
                let head = element(doc, Some(html), "head", "", "");
                let css =
                    "html, body { height: 100% } parsererror + svg { width: 100%; height: 100% }";
                element(doc, Some(head), "style", "", css);
            }
            let body = element(doc, Some(html), "body", "", "");
            doc.append_child(body, box_);
            if let Some(svg) = svg {
                doc.insert_before(root, html, svg);
                doc.append_child(body, svg);
            } else {
                doc.append_child(root, html);
            }
        }
    }
}

/// XML 1.0 §3.3.3: white space in a literal attribute value is a space.
fn push_attribute_text(out: &mut String, text: &str) {
    if text.contains(['\t', '\n']) {
        out.extend(text.chars().map(|c| match c {
            '\t' | '\n' => ' ',
            c => c,
        }));
    } else {
        out.push_str(text);
    }
}

/// The number in `65` / `x41`.
fn char_code(s: &str) -> Option<u32> {
    match s.strip_prefix('x') {
        Some(h) if !h.starts_with('+') => u32::from_str_radix(h, 16).ok(),
        None if !s.starts_with('+') => s.parse().ok(),
        _ => None,
    }
}

// --- serialization ----------------------------------------------------------

/// HTML elements written ` />` when empty (every other keeps its end tag).
const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// The prefixes in scope.
#[derive(Default)]
struct Prefixes<'d> {
    /// Prefixes by namespace, most recently declared last.
    by_uri: HashMap<&'d str, Vec<Cow<'d, str>>>,
    known: HashSet<(&'d str, Cow<'d, str>)>,
    /// The namespaces whose lists grew, in order.
    added: Vec<&'d str>,
}

impl<'d> Prefixes<'d> {
    fn found(&self, prefix: &str, uri: &str) -> bool {
        self.known.contains(&(uri, Cow::Borrowed(prefix)))
    }

    /// The prefix to write for `uri`: `wanted` if it stands for it.
    fn preferred(&self, uri: &str, wanted: Option<&'d str>) -> Option<Cow<'d, str>> {
        match wanted.filter(|p| self.found(p, uri)) {
            Some(p) => Some(Cow::Borrowed(p)),
            None => self.by_uri.get(uri)?.last().cloned(),
        }
    }

    fn add(&mut self, prefix: Cow<'d, str>, uri: &'d str) {
        self.by_uri.entry(uri).or_default().push(prefix.clone());
        self.known.insert((uri, prefix));
        self.added.push(uri);
    }

    /// Drop the prefixes added after the first `len`.
    fn truncate(&mut self, len: usize) {
        for uri in self.added.drain(len..).rev() {
            if let Some(prefix) = self.by_uri.get_mut(uri).and_then(Vec::pop) {
                self.known.remove(&(uri, prefix));
            }
        }
    }
}

/// `xmlns` declares the default namespace however it was set.
fn attribute_uri<'d>(doc: &'d Document, id: NodeId, name: &str) -> &'d str {
    if name == "xmlns" {
        XMLNS_NS
    } else {
        doc.attribute_namespace(id, name)
    }
}

struct Serializer<'d> {
    doc: &'d Document,
    out: String,
    generated: usize,
    prefixes: Prefixes<'d>,
}

enum Step<'d> {
    /// A node and the default namespace around it.
    Node { id: NodeId, inherited: &'d str },
    /// The end tag of an element and the length of [`Prefixes::added`]
    /// before it.
    Close { name: String, prefixes: usize },
}

/// The XML serialization of `id` (`include`) or of its children.
pub(crate) fn serialize(doc: &Document, id: NodeId, include: bool) -> String {
    let mut s = Serializer {
        doc,
        out: String::new(),
        generated: 1,
        prefixes: Prefixes::default(),
    };
    s.prefixes.add("xml".into(), XML_NS);
    let mut stack = Vec::new();
    if include {
        stack.push(Step::Node { id, inherited: "" });
    } else {
        push_children(doc, id, "", &mut stack);
    }
    // (Explicit stack: tree depth is the page's choice.)
    while let Some(step) = stack.pop() {
        match step {
            Step::Close { name, prefixes } => {
                s.out.push_str("</");
                s.out.push_str(&name);
                s.out.push('>');
                s.prefixes.truncate(prefixes);
            }
            Step::Node { id, inherited } => s.node(id, inherited, &mut stack),
        }
    }
    s.out
}

fn push_children<'d>(doc: &Document, id: NodeId, inherited: &'d str, stack: &mut Vec<Step<'d>>) {
    let start = stack.len();
    stack.extend(doc.children(id).map(|id| Step::Node { id, inherited }));
    stack[start..].reverse();
}

impl<'d> Serializer<'d> {
    fn node(&mut self, id: NodeId, inherited: &'d str, stack: &mut Vec<Step<'d>>) {
        match (&self.doc.node(id).data, self.doc.xml_node(id)) {
            (NodeData::Element(e), _) if e.name == "#document-fragment" => {
                if let Some(d) = e
                    .attr(lumen_common::dom::xml::XML_DOCUMENT)
                    .filter(|d| !d.is_empty())
                {
                    self.out.push_str("<?xml ");
                    self.out.push_str(d);
                    self.out.push_str("?>");
                }
                push_children(self.doc, id, inherited, stack);
            }
            (NodeData::Element(e), _) => self.element(id, e, inherited, stack),
            (NodeData::Text(t), Some(XmlNode::Cdata)) => {
                self.out.push_str("<![CDATA[");
                self.out.push_str(t);
                self.out.push_str("]]>");
            }
            (NodeData::Text(t), _) => escape(t, false, &mut self.out),
            (NodeData::Comment(t), Some(XmlNode::Instruction { target })) => {
                self.out.push_str("<?");
                self.out.push_str(target);
                self.out.push(' ');
                self.out.push_str(t);
                self.out.push_str("?>");
            }
            (NodeData::Comment(t), _) => {
                self.out.push_str("<!--");
                self.out.push_str(t);
                self.out.push_str("-->");
            }
            (NodeData::Doctype { name }, ids) => {
                self.out.push_str("<!DOCTYPE ");
                self.out.push_str(name);
                if let Some(XmlNode::Doctype {
                    public_id,
                    system_id,
                }) = ids
                {
                    if !public_id.is_empty() {
                        self.out.push_str(" PUBLIC \"");
                        self.out.push_str(public_id);
                        self.out.push('"');
                    } else if !system_id.is_empty() {
                        self.out.push_str(" SYSTEM");
                    }
                    if !system_id.is_empty() {
                        self.out.push_str(" \"");
                        self.out.push_str(system_id);
                        self.out.push('"');
                    }
                }
                self.out.push('>');
            }
            (NodeData::Document | NodeData::ShadowRoot(_), _) => {
                push_children(self.doc, id, inherited, stack);
            }
        }
    }

    fn generate(&mut self) -> String {
        let p = format!("ns{}", self.generated);
        self.generated += 1;
        p
    }

    fn attribute(&mut self, prefix: Option<&str>, name: &str, value: &str) {
        self.out.push(' ');
        if let Some(p) = prefix {
            self.out.push_str(p);
            self.out.push(':');
        }
        self.out.push_str(name);
        self.out.push_str("=\"");
        escape(value, true, &mut self.out);
        self.out.push('"');
    }

    fn element(
        &mut self,
        id: NodeId,
        e: &'d ElementData,
        mut inherited: &'d str,
        stack: &mut Vec<Step<'d>>,
    ) {
        let doc = self.doc;
        let uri = doc.namespace_uri(e.namespace);
        let outer = self.prefixes.added.len();
        // This element's own declarations.
        let mut default: Option<&'d str> = None;
        let mut local: HashMap<Cow<'d, str>, &'d str> = HashMap::new();
        for a in &e.attrs {
            if attribute_uri(doc, id, &a.name) != XMLNS_NS {
                continue;
            }
            match split_name(&a.name) {
                (None, _) => default = Some(&a.value),
                (Some(_), _) if a.value == XML_NS => {}
                (Some(_), p) => {
                    if !self.prefixes.found(p, &a.value) {
                        self.prefixes.add(p.into(), &a.value);
                    }
                    local.entry(p.into()).or_insert(&a.value);
                }
            }
        }
        let mut skip_default = false;
        // `Some`: an `xmlns` / `xmlns:p` declaration to write first.
        let mut declare: Option<Option<Cow<'d, str>>> = None;
        let name = if inherited == uri {
            skip_default = default.is_some();
            if uri == XML_NS {
                format!("xml:{}", e.name)
            } else {
                e.name.clone()
            }
        } else {
            let prefix = doc.prefix(id);
            let candidate = if uri.is_empty() || prefix.is_none() && default == Some(uri) {
                None
            } else {
                self.prefixes.preferred(uri, prefix)
            };
            if let Some(p) = candidate {
                if let Some(d) = default.filter(|d| *d != XML_NS) {
                    inherited = d;
                }
                format!("{p}:{}", e.name)
            } else if let Some(p) = prefix.filter(|_| !uri.is_empty()) {
                let p = if local.contains_key(p) {
                    self.generate().into()
                } else {
                    Cow::Borrowed(p)
                };
                self.prefixes.add(p.clone(), uri);
                local.entry(p.clone()).or_insert(uri);
                if let Some(d) = default {
                    inherited = d;
                }
                let name = format!("{p}:{}", e.name);
                declare = Some(Some(p));
                name
            } else {
                if default != Some(uri) {
                    skip_default = true;
                    declare = Some(None);
                }
                inherited = uri;
                e.name.clone()
            }
        };
        self.out.push('<');
        self.out.push_str(&name);
        match declare {
            Some(Some(p)) => self.attribute(Some("xmlns"), &p, uri),
            Some(None) => self.attribute(None, "xmlns", uri),
            None => {}
        }
        for a in &e.attrs {
            let ns = attribute_uri(doc, id, &a.name);
            if ns.is_empty() {
                self.attribute(None, &a.name, &a.value);
                continue;
            }
            let (prefix, attr) = split_name(&a.name);
            if ns == XMLNS_NS {
                let written = match prefix {
                    None => !skip_default,
                    Some(_) => {
                        a.value != XML_NS
                            && (local.get(attr) == Some(&&*a.value)
                                || !self.prefixes.found(attr, &a.value))
                    }
                };
                if written {
                    self.attribute(prefix, attr, &a.value);
                }
                continue;
            }
            let p = match self.prefixes.preferred(ns, prefix) {
                Some(p) => p,
                None => {
                    let p = match prefix.filter(|p| !local.contains_key(*p)) {
                        Some(p) => Cow::Borrowed(p),
                        None => self.generate().into(),
                    };
                    self.prefixes.add(p.clone(), ns);
                    local.entry(p.clone()).or_insert(ns);
                    self.attribute(Some("xmlns"), &p, ns);
                    p
                }
            };
            self.attribute(Some(&p), attr, &a.value);
        }
        if doc.node(id).first_child().is_none() {
            let end = if uri != HTML_NS {
                Some("/>")
            } else if e.namespace == Namespace::Html && VOID.contains(&&*e.name) {
                Some(" />")
            } else {
                None
            };
            if let Some(end) = end {
                self.out.push_str(end);
                self.prefixes.truncate(outer);
                return;
            }
        }
        self.out.push('>');
        stack.push(Step::Close {
            name,
            prefixes: outer,
        });
        push_children(doc, id, inherited, stack);
    }
}

fn escape(text: &str, attribute: bool, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\t' if attribute => out.push_str("&#9;"),
            '\n' if attribute => out.push_str("&#10;"),
            '\r' if attribute => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
}
