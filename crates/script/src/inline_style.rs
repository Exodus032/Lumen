//! Inline styles as script reads and writes them (`el.style.width = …`), and
//! the names of the properties it finds in a declaration block. Pages write
//! them for every element they move in every frame, so the declarations of the
//! last few attributes are kept, by their text.

use std::collections::HashMap;
use std::rc::Rc;

use lumen_common::style::{CssDecl, StyleEngine};

/// Chrome's unprefixed properties, in order: libraries probe support by `name
/// in el.style` (gsap's CSSPlugin skips a property that is not there; jQuery
/// then tries vendor-prefixed names).
const PROPERTIES: &[&str] = &[
    "accent-color",
    "additive-symbols",
    "align-content",
    "align-items",
    "align-self",
    "alignment-baseline",
    "all",
    "anchor-name",
    "anchor-scope",
    "animation",
    "animation-composition",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-range",
    "animation-range-end",
    "animation-range-start",
    "animation-timeline",
    "animation-timing-function",
    "animation-trigger",
    "app-region",
    "appearance",
    "ascent-override",
    "aspect-ratio",
    "backdrop-filter",
    "backface-visibility",
    "background",
    "background-attachment",
    "background-blend-mode",
    "background-clip",
    "background-color",
    "background-image",
    "background-origin",
    "background-position",
    "background-position-x",
    "background-position-y",
    "background-repeat",
    "background-size",
    "base-palette",
    "baseline-shift",
    "baseline-source",
    "block-size",
    "border",
    "border-block",
    "border-block-color",
    "border-block-end",
    "border-block-end-color",
    "border-block-end-style",
    "border-block-end-width",
    "border-block-start",
    "border-block-start-color",
    "border-block-start-style",
    "border-block-start-width",
    "border-block-style",
    "border-block-width",
    "border-bottom",
    "border-bottom-color",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-bottom-style",
    "border-bottom-width",
    "border-collapse",
    "border-color",
    "border-end-end-radius",
    "border-end-start-radius",
    "border-image",
    "border-image-outset",
    "border-image-repeat",
    "border-image-slice",
    "border-image-source",
    "border-image-width",
    "border-inline",
    "border-inline-color",
    "border-inline-end",
    "border-inline-end-color",
    "border-inline-end-style",
    "border-inline-end-width",
    "border-inline-start",
    "border-inline-start-color",
    "border-inline-start-style",
    "border-inline-start-width",
    "border-inline-style",
    "border-inline-width",
    "border-left",
    "border-left-color",
    "border-left-style",
    "border-left-width",
    "border-radius",
    "border-right",
    "border-right-color",
    "border-right-style",
    "border-right-width",
    "border-shape",
    "border-spacing",
    "border-start-end-radius",
    "border-start-start-radius",
    "border-style",
    "border-top",
    "border-top-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-top-style",
    "border-top-width",
    "border-width",
    "bottom",
    "box-decoration-break",
    "box-shadow",
    "box-sizing",
    "break-after",
    "break-before",
    "break-inside",
    "buffered-rendering",
    "caption-side",
    "caret-animation",
    "caret-color",
    "caret-shape",
    "clear",
    "clip",
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "color-rendering",
    "color-scheme",
    "column-count",
    "column-fill",
    "column-gap",
    "column-height",
    "column-rule",
    "column-rule-break",
    "column-rule-color",
    "column-rule-inset",
    "column-rule-inset-cap",
    "column-rule-inset-cap-end",
    "column-rule-inset-cap-start",
    "column-rule-inset-end",
    "column-rule-inset-junction",
    "column-rule-inset-junction-end",
    "column-rule-inset-junction-start",
    "column-rule-inset-start",
    "column-rule-style",
    "column-rule-visibility-items",
    "column-rule-width",
    "column-span",
    "column-width",
    "column-wrap",
    "columns",
    "contain",
    "contain-intrinsic-block-size",
    "contain-intrinsic-height",
    "contain-intrinsic-inline-size",
    "contain-intrinsic-size",
    "contain-intrinsic-width",
    "container",
    "container-name",
    "container-type",
    "content",
    "content-visibility",
    "corner-block-end-shape",
    "corner-block-start-shape",
    "corner-bottom-left-shape",
    "corner-bottom-right-shape",
    "corner-bottom-shape",
    "corner-end-end-shape",
    "corner-end-start-shape",
    "corner-inline-end-shape",
    "corner-inline-start-shape",
    "corner-left-shape",
    "corner-right-shape",
    "corner-shape",
    "corner-start-end-shape",
    "corner-start-start-shape",
    "corner-top-left-shape",
    "corner-top-right-shape",
    "corner-top-shape",
    "counter-increment",
    "counter-reset",
    "counter-set",
    "cursor",
    "cx",
    "cy",
    "d",
    "descent-override",
    "direction",
    "display",
    "dominant-baseline",
    "dynamic-range-limit",
    "empty-cells",
    "fallback",
    "field-sizing",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flex",
    "flex-basis",
    "flex-direction",
    "flex-flow",
    "flex-grow",
    "flex-line-count",
    "flex-shrink",
    "flex-wrap",
    "float",
    "flood-color",
    "flood-opacity",
    "font",
    "font-display",
    "font-family",
    "font-feature-settings",
    "font-kerning",
    "font-language-override",
    "font-optical-sizing",
    "font-palette",
    "font-size",
    "font-size-adjust",
    "font-stretch",
    "font-style",
    "font-synthesis",
    "font-synthesis-small-caps",
    "font-synthesis-style",
    "font-synthesis-weight",
    "font-variant",
    "font-variant-alternates",
    "font-variant-caps",
    "font-variant-east-asian",
    "font-variant-emoji",
    "font-variant-ligatures",
    "font-variant-numeric",
    "font-variant-position",
    "font-variation-settings",
    "font-weight",
    "forced-color-adjust",
    "frame-sizing",
    "gap",
    "grid",
    "grid-area",
    "grid-auto-columns",
    "grid-auto-flow",
    "grid-auto-rows",
    "grid-column",
    "grid-column-end",
    "grid-column-gap",
    "grid-column-start",
    "grid-gap",
    "grid-row",
    "grid-row-end",
    "grid-row-gap",
    "grid-row-start",
    "grid-template",
    "grid-template-areas",
    "grid-template-columns",
    "grid-template-rows",
    "height",
    "hyphenate-character",
    "hyphenate-limit-chars",
    "hyphens",
    "image-orientation",
    "image-rendering",
    "inherits",
    "initial-letter",
    "initial-value",
    "inline-size",
    "inset",
    "inset-block",
    "inset-block-end",
    "inset-block-start",
    "inset-inline",
    "inset-inline-end",
    "inset-inline-start",
    "interactivity",
    "interest-delay",
    "interest-delay-end",
    "interest-delay-start",
    "interpolate-size",
    "isolation",
    "justify-content",
    "justify-items",
    "justify-self",
    "left",
    "letter-spacing",
    "lighting-color",
    "line-break",
    "line-gap-override",
    "line-height",
    "list-style",
    "list-style-image",
    "list-style-position",
    "list-style-type",
    "margin",
    "margin-block",
    "margin-block-end",
    "margin-block-start",
    "margin-bottom",
    "margin-inline",
    "margin-inline-end",
    "margin-inline-start",
    "margin-left",
    "margin-right",
    "margin-top",
    "margin-trim",
    "marker",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask",
    "mask-clip",
    "mask-composite",
    "mask-image",
    "mask-mode",
    "mask-origin",
    "mask-position",
    "mask-repeat",
    "mask-size",
    "mask-type",
    "math-depth",
    "math-shift",
    "math-style",
    "max-block-size",
    "max-height",
    "max-inline-size",
    "max-width",
    "min-block-size",
    "min-height",
    "min-inline-size",
    "min-width",
    "mix-blend-mode",
    "navigation",
    "negative",
    "object-fit",
    "object-position",
    "object-view-box",
    "offset",
    "offset-anchor",
    "offset-distance",
    "offset-path",
    "offset-position",
    "offset-rotate",
    "opacity",
    "order",
    "orphans",
    "outline",
    "outline-color",
    "outline-offset",
    "outline-style",
    "outline-width",
    "overflow",
    "overflow-anchor",
    "overflow-block",
    "overflow-clip-margin",
    "overflow-inline",
    "overflow-wrap",
    "overflow-x",
    "overflow-y",
    "overlay",
    "override-colors",
    "overscroll-behavior",
    "overscroll-behavior-block",
    "overscroll-behavior-inline",
    "overscroll-behavior-x",
    "overscroll-behavior-y",
    "pad",
    "padding",
    "padding-block",
    "padding-block-end",
    "padding-block-start",
    "padding-bottom",
    "padding-inline",
    "padding-inline-end",
    "padding-inline-start",
    "padding-left",
    "padding-right",
    "padding-top",
    "page",
    "page-break-after",
    "page-break-before",
    "page-break-inside",
    "page-margin-safety",
    "page-orientation",
    "paint-order",
    "perspective",
    "perspective-origin",
    "place-content",
    "place-items",
    "place-self",
    "pointer-events",
    "position",
    "position-anchor",
    "position-area",
    "position-try",
    "position-try-fallbacks",
    "position-try-order",
    "position-visibility",
    "prefix",
    "print-color-adjust",
    "quotes",
    "r",
    "range",
    "reading-flow",
    "reading-order",
    "resize",
    "result",
    "right",
    "rotate",
    "row-gap",
    "row-rule",
    "row-rule-break",
    "row-rule-color",
    "row-rule-inset",
    "row-rule-inset-cap",
    "row-rule-inset-cap-end",
    "row-rule-inset-cap-start",
    "row-rule-inset-end",
    "row-rule-inset-junction",
    "row-rule-inset-junction-end",
    "row-rule-inset-junction-start",
    "row-rule-inset-start",
    "row-rule-style",
    "row-rule-visibility-items",
    "row-rule-width",
    "ruby-align",
    "ruby-overhang",
    "ruby-position",
    "rule",
    "rule-break",
    "rule-color",
    "rule-inset",
    "rule-inset-cap",
    "rule-inset-end",
    "rule-inset-junction",
    "rule-inset-start",
    "rule-overlap",
    "rule-style",
    "rule-visibility-items",
    "rule-width",
    "rx",
    "ry",
    "scale",
    "scroll-axis-lock",
    "scroll-behavior",
    "scroll-initial-target",
    "scroll-margin",
    "scroll-margin-block",
    "scroll-margin-block-end",
    "scroll-margin-block-start",
    "scroll-margin-bottom",
    "scroll-margin-inline",
    "scroll-margin-inline-end",
    "scroll-margin-inline-start",
    "scroll-margin-left",
    "scroll-margin-right",
    "scroll-margin-top",
    "scroll-marker-group",
    "scroll-padding",
    "scroll-padding-block",
    "scroll-padding-block-end",
    "scroll-padding-block-start",
    "scroll-padding-bottom",
    "scroll-padding-inline",
    "scroll-padding-inline-end",
    "scroll-padding-inline-start",
    "scroll-padding-left",
    "scroll-padding-right",
    "scroll-padding-top",
    "scroll-snap-align",
    "scroll-snap-stop",
    "scroll-snap-type",
    "scroll-target-group",
    "scroll-timeline",
    "scroll-timeline-axis",
    "scroll-timeline-name",
    "scrollbar-color",
    "scrollbar-gutter",
    "scrollbar-width",
    "shape-image-threshold",
    "shape-margin",
    "shape-outside",
    "shape-rendering",
    "size",
    "size-adjust",
    "speak",
    "speak-as",
    "src",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "suffix",
    "symbols",
    "syntax",
    "system",
    "tab-size",
    "table-layout",
    "text-align",
    "text-align-last",
    "text-anchor",
    "text-autospace",
    "text-box",
    "text-box-edge",
    "text-box-trim",
    "text-combine-upright",
    "text-decoration",
    "text-decoration-color",
    "text-decoration-inset",
    "text-decoration-line",
    "text-decoration-skip-ink",
    "text-decoration-style",
    "text-decoration-thickness",
    "text-emphasis",
    "text-emphasis-color",
    "text-emphasis-position",
    "text-emphasis-style",
    "text-fit",
    "text-indent",
    "text-justify",
    "text-orientation",
    "text-overflow",
    "text-rendering",
    "text-shadow",
    "text-size-adjust",
    "text-spacing-trim",
    "text-transform",
    "text-underline-offset",
    "text-underline-position",
    "text-wrap",
    "text-wrap-mode",
    "text-wrap-style",
    "timeline-scope",
    "timeline-trigger",
    "timeline-trigger-activation-range",
    "timeline-trigger-activation-range-end",
    "timeline-trigger-activation-range-start",
    "timeline-trigger-active-range",
    "timeline-trigger-active-range-end",
    "timeline-trigger-active-range-start",
    "timeline-trigger-name",
    "timeline-trigger-source",
    "top",
    "touch-action",
    "transform",
    "transform-box",
    "transform-origin",
    "transform-style",
    "transition",
    "transition-behavior",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "translate",
    "trigger-scope",
    "types",
    "unicode-bidi",
    "unicode-range",
    "user-select",
    "vector-effect",
    "vertical-align",
    "view-timeline",
    "view-timeline-axis",
    "view-timeline-inset",
    "view-timeline-name",
    "view-transition-class",
    "view-transition-group",
    "view-transition-name",
    "view-transition-scope",
    "visibility",
    "white-space",
    "white-space-collapse",
    "widows",
    "width",
    "will-change",
    "window-drag",
    "word-break",
    "word-spacing",
    "word-wrap",
    "writing-mode",
    "x",
    "y",
    "z-index",
    "zoom",
];

/// Those with a `-webkit-` prefix, without it.
const WEBKIT_PROPERTIES: &[&str] = &[
    "align-content",
    "align-items",
    "align-self",
    "animation",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-timing-function",
    "app-region",
    "appearance",
    "backface-visibility",
    "background-clip",
    "background-origin",
    "background-size",
    "border-after",
    "border-after-color",
    "border-after-style",
    "border-after-width",
    "border-before",
    "border-before-color",
    "border-before-style",
    "border-before-width",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-end",
    "border-end-color",
    "border-end-style",
    "border-end-width",
    "border-horizontal-spacing",
    "border-image",
    "border-radius",
    "border-start",
    "border-start-color",
    "border-start-style",
    "border-start-width",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-vertical-spacing",
    "box-align",
    "box-decoration-break",
    "box-direction",
    "box-flex",
    "box-ordinal-group",
    "box-orient",
    "box-pack",
    "box-reflect",
    "box-shadow",
    "box-sizing",
    "clip-path",
    "column-break-after",
    "column-break-before",
    "column-break-inside",
    "column-count",
    "column-gap",
    "column-rule",
    "column-rule-color",
    "column-rule-style",
    "column-rule-width",
    "column-span",
    "column-width",
    "columns",
    "filter",
    "flex",
    "flex-basis",
    "flex-direction",
    "flex-flow",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "font-feature-settings",
    "font-smoothing",
    "hyphenate-character",
    "justify-content",
    "line-break",
    "line-clamp",
    "locale",
    "logical-height",
    "logical-width",
    "margin-after",
    "margin-before",
    "margin-end",
    "margin-start",
    "mask",
    "mask-box-image",
    "mask-box-image-outset",
    "mask-box-image-repeat",
    "mask-box-image-slice",
    "mask-box-image-source",
    "mask-box-image-width",
    "mask-clip",
    "mask-composite",
    "mask-image",
    "mask-origin",
    "mask-position",
    "mask-position-x",
    "mask-position-y",
    "mask-repeat",
    "mask-size",
    "max-logical-height",
    "max-logical-width",
    "min-logical-height",
    "min-logical-width",
    "opacity",
    "order",
    "padding-after",
    "padding-before",
    "padding-end",
    "padding-start",
    "perspective",
    "perspective-origin",
    "perspective-origin-x",
    "perspective-origin-y",
    "print-color-adjust",
    "rtl-ordering",
    "ruby-position",
    "shape-image-threshold",
    "shape-margin",
    "shape-outside",
    "tap-highlight-color",
    "text-combine",
    "text-decorations-in-effect",
    "text-emphasis",
    "text-emphasis-color",
    "text-emphasis-position",
    "text-emphasis-style",
    "text-fill-color",
    "text-orientation",
    "text-security",
    "text-size-adjust",
    "text-stroke",
    "text-stroke-color",
    "text-stroke-width",
    "transform",
    "transform-origin",
    "transform-origin-x",
    "transform-origin-y",
    "transform-origin-z",
    "transform-style",
    "transition",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "user-drag",
    "user-modify",
    "user-select",
    "writing-mode",
];

pub(crate) fn is_property(name: &str) -> bool {
    match name.strip_prefix("-webkit-") {
        Some(name) => WEBKIT_PROPERTIES.binary_search(&name).is_ok(),
        None => PROPERTIES.binary_search(&name).is_ok(),
    }
}

/// Every property.
pub(crate) fn properties() -> Vec<String> {
    let webkit = WEBKIT_PROPERTIES.iter().map(|n| format!("-webkit-{n}"));
    PROPERTIES
        .iter()
        .map(|n| (*n).to_owned())
        .chain(webkit)
        .collect()
}

/// Whether a block may hold `name` (Chrome drops what it does not know:
/// `foo: 1`, `-moz-…`).
fn known(name: &str) -> bool {
    name.starts_with("--") || name.starts_with("-webkit-") || is_property(name)
}

/// An attribute and its declarations.
struct Block {
    text: String,
    list: Rc<Vec<CssDecl>>,
    /// Another element has the same attribute, or was about to get it.
    shared: bool,
}

/// What a write made of an attribute.
#[derive(Default)]
struct Written {
    from: String,
    name: String,
    value: String,
    important: bool,
    to: Option<String>,
}

#[derive(Default)]
pub(crate) struct InlineStyles {
    /// The attributes met last, the latest first.
    blocks: Vec<Block>,
    /// The longhands a property name stands for.
    names: HashMap<String, Rc<Vec<String>>>,
    /// The last write: pages do the same to many elements.
    last: Written,
    /// What `blocks` and `last` are right for: `document.open()` can change it.
    quirks: bool,
}

impl InlineStyles {
    const BLOCKS: usize = 32;
    const NAMES: usize = 512;

    fn in_mode(&mut self, quirks: bool) {
        if self.quirks != quirks {
            self.quirks = quirks;
            self.blocks.clear();
            self.last = Written::default();
        }
    }

    fn parsed(&mut self, style: &dyn StyleEngine, quirks: bool, text: &str) -> Rc<Vec<CssDecl>> {
        if let Some(i) = self.blocks.iter().position(|b| b.text == text) {
            self.blocks[..=i].rotate_right(1);
            return self.blocks[0].list.clone();
        }
        let mut list = style.cssom_parse(text, quirks, false);
        list.retain(|d| known(&d.name));
        let list = Rc::new(list);
        self.keep(text.to_owned(), list.clone());
        list
    }

    fn keep(&mut self, text: String, list: Rc<Vec<CssDecl>>) {
        // (A huge one, an image in it, is not worth its memory.)
        if text.len() > 4096 {
            return;
        }
        let shared = match self.blocks.iter().position(|b| b.text == text) {
            Some(i) => {
                self.blocks.remove(i);
                true
            }
            None => false,
        };
        self.blocks.truncate(Self::BLOCKS - 1);
        self.blocks.insert(0, Block { text, list, shared });
    }

    /// The declarations of `text`, to be changed. An attribute that only the
    /// element had that is written to is not met again: they are its own.
    fn taken(&mut self, style: &dyn StyleEngine, quirks: bool, text: &str) -> Vec<CssDecl> {
        if text.is_empty() {
            return Vec::new();
        }
        if let Some(i) = self.blocks.iter().position(|b| b.text == text && !b.shared) {
            let list = self.blocks.remove(i).list;
            return Rc::try_unwrap(list).unwrap_or_else(|list| list.as_ref().clone());
        }
        self.parsed(style, quirks, text).as_ref().clone()
    }

    fn longhands(&mut self, style: &dyn StyleEngine, name: &str) -> Rc<Vec<String>> {
        if let Some(l) = self.names.get(name) {
            return l.clone();
        }
        let set = style.cssom_expand(name, "initial", false, false);
        let l = Rc::new(match set {
            Some(set) => set.into_iter().map(|(name, _)| name).collect(),
            None => vec![name.to_owned()],
        });
        if self.names.len() >= Self::NAMES {
            self.names.clear();
        }
        self.names.insert(name.to_owned(), l.clone());
        l
    }

    /// `getPropertyValue(name)` of the attribute `text`.
    pub fn get(&mut self, style: &dyn StyleEngine, quirks: bool, text: &str, name: &str) -> String {
        self.in_mode(quirks);
        let longhands = self.longhands(style, name);
        let list = self.parsed(style, quirks, text);
        let [name] = &longhands[..] else {
            return style.cssom_value(&list, name).0;
        };
        let found = list.iter().find(|d| d.name == *name);
        found.map_or(String::new(), |d| shown(&d.value))
    }

    /// The attribute `text` after `setProperty(name, value)`; `None`: nothing
    /// is to change. Longhands that are there are replaced in place, new ones
    /// come last; an empty value removes them.
    pub fn set(
        &mut self,
        style: &dyn StyleEngine,
        quirks: bool,
        text: &str,
        (name, value, important): (&str, &str, bool),
    ) -> Option<String> {
        self.in_mode(quirks);
        let last = &self.last;
        if last.from == text
            && last.name == name
            && last.value == value
            && last.important == important
        {
            let to = last.to.clone();
            if let Some(block) = self.blocks.first_mut()
                && Some(&block.text) == to.as_ref()
            {
                block.shared = true;
            }
            return to;
        }
        let to = self.write(style, quirks, text, (name, value, important));
        let last = &mut self.last;
        last.important = important;
        // (Into the buffers that are there.)
        text.clone_into(&mut last.from);
        name.clone_into(&mut last.name);
        value.clone_into(&mut last.value);
        last.to.clone_from(&to);
        to
    }

    fn write(
        &mut self,
        style: &dyn StyleEngine,
        quirks: bool,
        text: &str,
        (name, value, important): (&str, &str, bool),
    ) -> Option<String> {
        if value.is_empty() {
            let names = self.longhands(style, name);
            let has = |list: &[CssDecl]| list.iter().any(|d| names.contains(&d.name));
            if text.is_empty() || !has(&self.parsed(style, quirks, text)) {
                return None;
            }
            let mut list = self.taken(style, quirks, text);
            list.retain(|d| !names.contains(&d.name));
            return Some(self.made(style, list));
        }
        let value = whole(value, name.starts_with("--"))?;
        let set = style.cssom_expand(name, &value, quirks, false)?;
        let mut list = self.taken(style, quirks, text);
        for (name, value) in set {
            let decl = CssDecl {
                name,
                value,
                important,
            };
            match list.iter_mut().find(|d| d.name == decl.name) {
                Some(old) => *old = decl,
                None => list.push(decl),
            }
        }
        Some(self.made(style, list))
    }

    fn made(&mut self, style: &dyn StyleEngine, list: Vec<CssDecl>) -> String {
        let text = style.cssom_serialize(&list);
        self.keep(text.clone(), Rc::new(list));
        text
    }
}

/// A longhand as script reads it. One set by a shorthand holding `var()`
/// starts with \x01 and reads as ''; components a shorthand left out hold
/// \x02 and their initial value.
fn shown(value: &str) -> String {
    if value.starts_with('\x01') {
        return String::new();
    }
    let mut parts = value.split('\x02');
    let mut out = parts.next().unwrap_or("").to_owned();
    for part in parts {
        out.push_str("initial");
        out.push_str(part.find(',').map_or("", |i| &part[i..]));
    }
    out
}

/// `value` as a declaration may hold it; `None`: it holds what would end the
/// declaration.
pub(crate) fn whole(value: &str, custom: bool) -> Option<String> {
    let value = closed(value);
    (!ends_declaration(&value, custom)).then_some(value)
}

/// A value's unclosed strings, `(` and `[` close at its end (CSS syntax EOF
/// rules): `style.width = 'calc(100% - 1px'` stores `calc(100% - 1px)`
/// instead of swallowing the declarations after it in the attribute.
fn closed(value: &str) -> String {
    let mut quote = None;
    let mut open = Vec::new();
    let mut bytes = value.bytes();
    while let Some(c) = bytes.next() {
        match (c, quote) {
            (b'\\', _) => {
                bytes.next();
            }
            (_, Some(q)) => {
                if c == q {
                    quote = None;
                }
            }
            (b'"' | b'\'', None) => quote = Some(c),
            (b'(', None) => open.push(b')'),
            (b'[', None) => open.push(b']'),
            (b')' | b']', None) if open.last() == Some(&c) => {
                open.pop();
            }
            _ => {}
        }
    }
    let end = quote.into_iter().chain(open.into_iter().rev());
    let mut out = value.to_owned();
    out.extend(end.map(char::from));
    out
}

/// Whether `value` holds what would end its declaration. `;` inside strings
/// and `url()` is data (`url(data:image/png;base64,…)`); custom properties may
/// hold `{}` blocks.
fn ends_declaration(value: &str, custom: bool) -> bool {
    let ends = |c: u8| c == b';' || !custom && matches!(c, b'{' | b'}');
    let bytes = value.as_bytes();
    if !bytes.iter().any(|&c| ends(c)) {
        return false;
    }
    let mut i = 0;
    while let Some(&c) = bytes.get(i) {
        let after = match c {
            b'"' | b'\'' => after(bytes, i + 1, c),
            b'u' | b'U'
                if bytes
                    .get(i..i + 4)
                    .is_some_and(|w| w.eq_ignore_ascii_case(b"url(")) =>
            {
                after(bytes, i + 4, b')')
            }
            _ => None,
        };
        match after {
            Some(end) => i = end,
            None if ends(c) => return true,
            None => i += 1,
        }
    }
    false
}

/// What follows the next `end` from `i` that no `\` stands before. A quoted
/// `)` does not end a `url(`.
fn after(bytes: &[u8], mut i: usize, end: u8) -> Option<usize> {
    while let Some(&c) = bytes.get(i) {
        i += match c {
            b'\\' => 2,
            _ if c == end => return Some(i + 1),
            b'"' | b'\'' if end == b')' => after(bytes, i + 1, c)? - i,
            _ => 1,
        };
    }
    None
}

/// The rules of the sheet or block `text`, each trimmed, without comments.
pub(crate) fn rule_texts(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut rule = String::new();
    let (mut depth, mut i, mut from) = (0usize, 0, 0);
    let mut end = |rule: &mut String, least: usize| {
        let r = rule.trim();
        if r.len() >= least {
            out.push(r.to_owned());
        }
        rule.clear();
    };
    while let Some(&c) = bytes.get(i) {
        match c {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                rule.push_str(&text[from..i]);
                i = text[i + 2..].find("*/").map_or(text.len(), |e| i + e + 4);
                from = i;
                continue;
            }
            // (An escaped quote starts no string: Tailwind has them in class
            // names.)
            b'\\' => i += 1,
            b'"' | b'\'' => {
                i = after(bytes, i + 1, c).unwrap_or(text.len());
                continue;
            }
            b'{' => depth += 1,
            b'}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    rule.push_str(&text[from..=i]);
                    from = i + 1;
                    end(&mut rule, 1);
                }
            }
            b';' if depth == 0 => {
                rule.push_str(&text[from..=i]);
                from = i + 1;
                end(&mut rule, 2);
            }
            _ => {}
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_sorted() {
        assert!(PROPERTIES.is_sorted() && WEBKIT_PROPERTIES.is_sorted());
        assert!(is_property("width") && is_property("-webkit-line-clamp"));
        assert!(!is_property("foo") && !is_property("-webkit-width"));
    }

    #[test]
    fn values_end_where_they_end() {
        assert_eq!(closed("calc(100% - (1px"), "calc(100% - (1px))");
        assert_eq!(closed("url(\"a\\\"b"), "url(\"a\\\"b\")");
        assert_eq!(closed("a(b]c[d)"), "a(b]c[d)])");
        assert_eq!(closed("1px"), "1px");
        for value in ["1px; color: red", "a } b", "\"x\"; y"] {
            assert!(ends_declaration(value, false), "{value}");
        }
        for value in [
            "\"a;b\"",
            "url(data:image/png;base64,x)",
            "url( 'a);b' )",
            "URL(a\\);b)",
        ] {
            assert!(!ends_declaration(value, false), "{value}");
        }
        assert!(!ends_declaration("{ a: b }", true));
        assert!(ends_declaration("{ a: b; }", true));
    }

    #[test]
    fn sheets_are_cut_into_rules() {
        let sheet =
            "@import 'a;b';/* } */ .a\\'b { c: \"}\" } @media x { .b { } /* { */ .c { } } ; } .d{}";
        assert_eq!(
            rule_texts(sheet),
            [
                "@import 'a;b';",
                ".a\\'b { c: \"}\" }",
                "@media x { .b { }  .c { } }",
                "} .d{}",
            ]
        );
        assert!(rule_texts(".a { b: c /* ü").is_empty());
        assert_eq!(rule_texts("ü { ö: 'ä' }"), ["ü { ö: 'ä' }"]);
    }
}
