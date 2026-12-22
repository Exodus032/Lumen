// Copyright 2014-2017 The html5ever Project Developers. See the
// COPYRIGHT file at the top-level directory of this distribution.
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// http://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or http://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

//! Types used within the tree builder code. Not exported to users.

use crate::tokenizer::states::RawKind;
use crate::tokenizer::Tag;

use crate::tendril::StrTendril;

#[derive(PartialEq, Eq, Copy, Clone, Debug)]
pub(crate) enum InsertionMode {
    /// <https://html.spec.whatwg.org/#the-initial-insertion-mode>
    Initial,
    /// <https://html.spec.whatwg.org/#the-before-html-insertion-mode>
    BeforeHtml,
    /// <https://html.spec.whatwg.org/#the-before-head-insertion-mode>
    BeforeHead,
    /// <https://html.spec.whatwg.org/#parsing-main-inhead>
    InHead,
    /// <https://html.spec.whatwg.org/#parsing-main-inheadnoscript>
    InHeadNoscript,
    /// <https://html.spec.whatwg.org/#the-after-head-insertion-mode>
    AfterHead,
    /// <https://html.spec.whatwg.org/#parsing-main-inbody>
    InBody,
    /// <https://html.spec.whatwg.org/#parsing-main-incdata>
    Text,
    /// <https://html.spec.whatwg.org/#parsing-main-intable>
    InTable,
    /// <https://html.spec.whatwg.org/#parsing-main-intabletext>
    InTableText,
    /// <https://html.spec.whatwg.org/#parsing-main-incaption>
    InCaption,
    /// <https://html.spec.whatwg.org/#parsing-main-incolgroup>
    InColumnGroup,
    /// <https://html.spec.whatwg.org/#parsing-main-intbody>
    InTableBody,
    /// <https://html.spec.whatwg.org/#parsing-main-intr>
    InRow,
    /// <https://html.spec.whatwg.org/#parsing-main-intd>
    InCell,
    /// <https://html.spec.whatwg.org/#parsing-main-intemplate>
    InTemplate,
    /// <https://html.spec.whatwg.org/#parsing-main-afterbody>
    AfterBody,
    /// <https://html.spec.whatwg.org/#parsing-main-inframeset>
    InFrameset,
    /// <https://html.spec.whatwg.org/#parsing-main-afterframeset>
    AfterFrameset,
    /// <https://html.spec.whatwg.org/#the-after-after-body-insertion-mode>
    AfterAfterBody,
    /// <https://html.spec.whatwg.org/#the-after-after-frameset-insertion-mode>
    AfterAfterFrameset,
}

#[derive(PartialEq, Eq, Copy, Clone, Debug)]
pub(crate) enum SplitStatus {
    NotSplit,
    Whitespace,
    NotWhitespace,
}

/// Lumen patch: the stack of open elements, with the answer to "is a `p` in
/// button scope", which every block's start tag asks, for each height of it.
pub(crate) struct OpenElements<Handle> {
    elems: Vec<Handle>,
    /// The answers with `elems[i]` as the current node, as far as known.
    p_in_button_scope: Vec<bool>,
}

impl<Handle> Default for OpenElements<Handle> {
    fn default() -> Self {
        OpenElements {
            elems: Vec::new(),
            p_in_button_scope: Vec::new(),
        }
    }
}

impl<Handle> std::ops::Deref for OpenElements<Handle> {
    type Target = [Handle];

    fn deref(&self) -> &[Handle] {
        &self.elems
    }
}

impl<Handle> OpenElements<Handle> {
    /// `own` is the answer for an element whatever is around it: `true` for
    /// a `p`, `false` for the elements that end the scope.
    pub(crate) fn p_in_button_scope(&mut self, own: impl Fn(&Handle) -> Option<bool>) -> bool {
        for elem in &self.elems[self.p_in_button_scope.len()..] {
            let around = self.p_in_button_scope.last().copied().unwrap_or(false);
            self.p_in_button_scope.push(own(elem).unwrap_or(around));
        }
        self.p_in_button_scope.last().copied().unwrap_or(false)
    }

    pub(crate) fn push(&mut self, elem: Handle) {
        self.elems.push(elem);
    }

    pub(crate) fn pop(&mut self) -> Option<Handle> {
        let elem = self.elems.pop();
        self.p_in_button_scope.truncate(self.elems.len());
        elem
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.elems.truncate(len);
        self.p_in_button_scope.truncate(len);
    }

    pub(crate) fn remove(&mut self, index: usize) -> Handle {
        self.p_in_button_scope.truncate(index);
        self.elems.remove(index)
    }

    pub(crate) fn insert(&mut self, index: usize, elem: Handle) {
        self.p_in_button_scope.truncate(index);
        self.elems.insert(index, elem);
    }

    pub(crate) fn replace(&mut self, index: usize, elem: Handle) {
        self.p_in_button_scope.truncate(index);
        self.elems[index] = elem;
    }

    pub(crate) fn take(&mut self) -> Vec<Handle> {
        self.p_in_button_scope.clear();
        std::mem::take(&mut self.elems)
    }
}

/// A subset/refinement of `tokenizer::Token`.  Everything else is handled
/// specially at the beginning of `process_token`.
#[derive(PartialEq, Eq, Clone, Debug)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum Token {
    Tag(Tag),
    Comment(StrTendril),
    Characters(SplitStatus, StrTendril),
    NullCharacter,
    Eof,
}

pub(crate) enum ProcessResult<Handle> {
    Done,
    DoneAckSelfClosing,
    SplitWhitespace(StrTendril),
    Reprocess(InsertionMode, Token),
    #[allow(dead_code)] // FIXME
    ReprocessForeign(Token),
    Script(Handle),
    ToPlaintext,
    ToRawData(RawKind),
    EncodingIndicator(StrTendril),
}

pub(crate) enum FormatEntry<Handle> {
    Element(Handle, Tag),
    Marker,
}

pub(crate) enum InsertionPoint<Handle> {
    /// Insert as last child in this parent.
    LastChild(Handle),
    #[allow(dead_code)] // FIXME
    /// Insert before this following sibling.
    BeforeSibling(Handle),
    /// Insertion point is decided based on existence of element's parent node.
    TableFosterParenting {
        element: Handle,
        prev_element: Handle,
    },
}
