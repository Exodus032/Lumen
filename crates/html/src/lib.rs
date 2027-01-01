//! # lumen-html (WP2) — HTML parsing and serialization
//!
//! Implements [`lumen_common::dom::HtmlParser`] with html5ever's spec-compliant
//! tree builder feeding an arena [`Document`] (see `PLAN.md` WP2, §8 P2-HtmlNet).
//!
//! * Encoding: BOM, then the transport `charset_hint`, then a `<meta>` prescan
//!   of the first 1024 bytes, then UTF-8; decoded with `encoding_rs`
//!   (malformed sequences become U+FFFD).
//! * The scripting flag comes from the caller: off (JavaScript disabled) →
//!   `<noscript>` content is parsed as markup; on → it is raw text.
//! * Comments are kept when scripting is on (fragment parses always) and
//!   dropped otherwise; adjacent text is merged, `<template>` contents
//!   go to the template's content fragment, SVG/MathML namespaces are kept.
//! * `parse_fragment` runs the HTML fragment parsing algorithm (scripting
//!   on, the document's quirks mode, the context's nearest `<form>`) into
//!   the caller's document; `serialize` is the fragment serialization
//!   algorithm.
//!
//! Plain fragments do not need the tree builder (`quick.rs`).
//!
//! RAM: the input is decoded in fixed 16 KiB chunks that are fed to the
//! tokenizer one at a time, so no full decoded copy of the page is held.

#![forbid(unsafe_code)]

mod encoding;
mod quick;
mod serialize;
mod sink;

use html5ever::driver::parse_fragment_for_element;
use html5ever::interface::QuirksMode;
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tokenizer::TokenizerOpts;
use html5ever::tree_builder::{TreeBuilderOpts, TreeSink};
use html5ever::{ParseOpts, parse_document};
use lumen_common::Url;
use lumen_common::dom::{self, Document, HtmlParser, NodeId};
use serialize::Shadows;

use crate::sink::DomSink;

/// Size of the decode buffer handed to the tokenizer per step.
const DECODE_CHUNK: usize = 16 * 1024;

/// html5ever-backed parser building a [`Document`] arena. Stateless; one
/// instance can be shared by every tab.
#[derive(Clone, Copy, Debug, Default)]
pub struct Html5everParser;

impl Html5everParser {
    pub fn new() -> Html5everParser {
        Html5everParser
    }

    /// `end`: the document ends after `bytes`.
    fn document(
        bytes: &[u8],
        charset_hint: Option<&str>,
        url: &Url,
        scripting: bool,
        end: bool,
    ) -> Document {
        let (encoding, bom_len) = encoding::sniff(bytes, charset_hint);
        let opts = ParseOpts {
            tree_builder: TreeBuilderOpts {
                scripting_enabled: scripting,
                // (Without a doctype it is no quirks mode there.)
                iframe_srcdoc: url.as_str() == "about:srcdoc",
                ..TreeBuilderOpts::default()
            },
            ..ParseOpts::default()
        };
        let mut doc = Document::new(url.clone());
        let mut sink = DomSink::new(&mut doc, scripting);
        // (ASCII in every encoding pages come in.)
        let has = |tag: &[u8]| {
            let mut rest = bytes.split(|&b| b == b'<').skip(1);
            rest.any(|p| p.starts_with(tag))
        };
        sink.instructions = scripting && has(b"?") && !has(b"!--?");
        sink.set_encoding(encoding);
        let mut parser = parse_document(sink, opts);

        let mut decoder = encoding.new_decoder_without_bom_handling();
        let mut src = &bytes[bom_len..];
        let mut buf = String::with_capacity(DECODE_CHUNK);
        loop {
            let (result, read, _had_errors) = decoder.decode_to_string(src, &mut buf, true);
            src = &src[read..];
            if !buf.is_empty() {
                parser.process(StrTendril::from_slice(&buf));
                buf.clear();
            }
            if result == encoding_rs::CoderResult::InputEmpty {
                break;
            }
        }
        if end {
            parser.finish();
        } else {
            parser.tokenizer.sink.sink.finish();
        }
        doc
    }
}

impl HtmlParser for Html5everParser {
    fn parse(
        &self,
        bytes: &[u8],
        charset_hint: Option<&str>,
        url: &Url,
        scripting: bool,
    ) -> Document {
        Self::document(bytes, charset_hint, url, scripting, true)
    }

    fn parse_beginning(&self, html: &str, url: &Url) -> Document {
        Self::document(html.as_bytes(), Some("utf-8"), url, true, false)
    }

    fn parse_fragment(&self, doc: &mut Document, context: NodeId, html: &str) -> Vec<NodeId> {
        fragment(doc, context, html, false)
    }

    fn parse_fragment_with_shadows(
        &self,
        doc: &mut Document,
        context: NodeId,
        html: &str,
    ) -> Vec<NodeId> {
        fragment(doc, context, html, true)
    }

    fn serialize(&self, doc: &Document, node: NodeId, include_node: bool) -> String {
        serialize::serialize(doc, node, include_node, Shadows::default())
    }

    fn serialize_with_shadows(
        &self,
        doc: &Document,
        node: NodeId,
        serializable: bool,
        roots: &[NodeId],
    ) -> String {
        let shadows = Shadows {
            serializable,
            roots,
        };
        serialize::serialize(doc, node, false, shadows)
    }
}

/// Nodes are created in `doc` and returned detached, in order. Comments
/// are kept (fragments come from script). A non-element `context` (the
/// document itself) parses as if it were `<body>`. `shadows`: with the shadow
/// roots it declares.
fn fragment(doc: &mut Document, context: NodeId, html: &str, shadows: bool) -> Vec<NodeId> {
    quick::parse(doc, context, html).unwrap_or_else(|| whole(doc, context, html, shadows))
}

/// [`fragment`] by all the rules.
fn whole(doc: &mut Document, context: NodeId, html: &str, shadows: bool) -> Vec<NodeId> {
    let quirks_mode = match doc.quirks_mode {
        dom::QuirksMode::Quirks => QuirksMode::Quirks,
        dom::QuirksMode::LimitedQuirks => QuirksMode::LimitedQuirks,
        dom::QuirksMode::NoQuirks => QuirksMode::NoQuirks,
    };
    let stand_in = match doc.element(context) {
        Some(_) => None,
        None => Some(doc.create_element("body", Vec::new())),
    };
    let context = stand_in.unwrap_or(context);
    let form = std::iter::once(context)
        .chain(doc.ancestors(context))
        .find(|&id| {
            doc.element(id)
                .is_some_and(|e| e.namespace == dom::Namespace::Html && e.is("form"))
        });

    let mut sink = DomSink::for_fragment(doc, shadows);
    sink.instructions = html.contains("<?") && !html.contains("<!--?");
    let placeholder = sink.document();
    let (context, form) = (sink.existing(context), form.map(|f| sink.existing(f)));
    let opts = ParseOpts {
        tree_builder: TreeBuilderOpts {
            scripting_enabled: true,
            quirks_mode,
            ..TreeBuilderOpts::default()
        },
        // (A mark at the start of a file is not content, one at the start of
        // `innerHTML` is.)
        tokenizer: TokenizerOpts {
            discard_bom: false,
            ..TokenizerOpts::default()
        },
    };
    let parser = parse_fragment_for_element(sink, opts, context, true, form);
    parser.one(StrTendril::from_slice(html));

    // The tree builder put an `<html>` root under the placeholder; the
    // fragment is that root's children.
    let mut nodes = Vec::new();
    if let Some(root) = doc.node(placeholder).first_child() {
        while let Some(child) = doc.node(root).first_child() {
            doc.detach(child);
            nodes.push(child);
        }
    }
    doc.recycle(placeholder);
    if let Some(stand_in) = stand_in {
        doc.recycle(stand_in);
    }
    nodes
}
