//! # lumen-html (WP2) — HTML parsing
//!
//! Implements [`lumen_common::dom::HtmlParser`] with html5ever's spec-compliant
//! tree builder feeding an arena [`Document`] (see `PLAN.md` WP2).
//!
//! * Encoding: BOM, then the transport `charset_hint`, then a `<meta>` prescan
//!   of the first 1024 bytes, then UTF-8; decoded with `encoding_rs`
//!   (malformed sequences become U+FFFD).
//! * The scripting flag comes from the caller: off (JavaScript disabled) →
//!   `<noscript>` content is parsed as markup; on → it is raw text.
//! * Comments are dropped, adjacent text is merged, `<template>` contents
//!   become children of the template element, SVG/MathML namespaces are kept.
//!
//! RAM: the input is decoded in fixed 16 KiB chunks that are fed to the
//! tokenizer one at a time, so no full decoded copy of the page is held.

#![forbid(unsafe_code)]

mod encoding;
mod sink;

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::TreeBuilderOpts;
use html5ever::{ParseOpts, parse_document};
use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};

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
}

impl HtmlParser for Html5everParser {
    fn parse(
        &self,
        bytes: &[u8],
        charset_hint: Option<&str>,
        url: &Url,
        scripting: bool,
    ) -> Document {
        let (encoding, bom_len) = encoding::sniff(bytes, charset_hint);
        let opts = ParseOpts {
            tree_builder: TreeBuilderOpts {
                scripting_enabled: scripting,
                ..TreeBuilderOpts::default()
            },
            ..ParseOpts::default()
        };
        let mut parser = parse_document(DomSink::new(url), opts);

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
        parser.finish()
    }

    /// Scaffold: fragment parsing lands with P2-Html.
    fn parse_fragment(&self, _doc: &mut Document, _context: NodeId, _html: &str) -> Vec<NodeId> {
        Vec::new()
    }

    /// Scaffold: serialization lands with P2-Html.
    fn serialize(&self, _doc: &Document, _node: NodeId, _include_node: bool) -> String {
        String::new()
    }
}
