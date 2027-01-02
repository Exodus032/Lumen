//! Selector matching, cascade, custom properties / `var()`, inheritance and
//! computed values, for a whole document (`compute_styles`) or
//! incrementally (`restyle`), with style sharing.
//!
//! Both entry points run the same top-down traversal: an element is
//! recomputed when it is new, marked dirty by the invalidation map
//! ([`crate::deps`]), inside a dirty subtree, or when its parent's computed
//! style changed. A recomputed style equal to the old one keeps the old
//! `Arc`, so unchanged subtrees stop the propagation.
//!
//! Style sharing: an element's computed style is a pure function of its
//! parent's computed style, the parent's auxiliary data (custom properties,
//! grid line names), the rules it matched (with their specificities, and
//! the visited-mode matches for visited links) and its `style` attribute.
//! Elements with an equal key reuse the same `Arc<ComputedStyle>`; the cache
//! lives only for one call.
//!
//! `:visited` privacy: everything is matched with `:visited` never matching
//! and `:link` matching all links; for elements inside a visited link whose
//! visited-mode matches differ, a second style is computed and only its
//! colors are used.

use lumen_common::hash::{KeyedMap as HashMap, KeyedSet as HashSet};
use std::cell::{Cell, RefCell};
use std::sync::{Arc, LazyLock};

use cssparser::Parser;
use lumen_common::Url;
use lumen_common::dom::{
    ChangeLog, Document, DomChange, ElementData, ElementState, Namespace, NodeId,
};
use lumen_common::filter::SvgFilter;
use lumen_common::flow::Flow;
use lumen_common::forms::InputType;
use lumen_common::geom::{Edges, Size};
use lumen_common::hash::QuickMap;
use lumen_common::style::DrivenAnimation;
use lumen_common::style::{
    AnchorLength, AnchorStyle, AnimationDirection, AnimationFillMode, AnimationRun, Appearance,
    AppliedDecoration, BorderImage, BorderImageLength, BorderImageSource, BorderStyle, BoxKinds,
    BoxShadow, ClipPath, Color, ColorScheme, ColorSlot, ColorStop, ComputedStyle, Contain,
    ContainerSize, ContainerType, Containment, Content, ContentItem, CornerRadius,
    DecorationThickness, Display, FilterOp, Float, FontStyle, FontWeight, GapRule, Gradient,
    GradientInterpolation, GradientKind, GradientLayer, GridLineName, ImageLayer, LayerGeometry,
    LayerSize, LengthPercentage, LengthPercentageAuto, LineHeight, MediaContext, MotionTarget,
    Overflow, Position, PseudoElement, RadialSize, ShapeRadius, StyleDamage, StyleInput, StyleMap,
    StyleOrigin, Stylesheet, SvgPaint, TimingFunction, TrackSize, Transform, TransformOp,
    TransformOrigin, TransitionItem, VerticalAlign,
};
use lumen_common::style::{Clear, Direction};
use lumen_common::style::{FontFamily, TextAlign};
use lumen_common::text::{FontDescriptor, TextSystem};

use crate::keyframes::{ANIMATION_LONGHANDS, Keyframe, TRANSITION_LONGHANDS};
use crate::motion::{
    Effect, End, MOp, Motion, MotionProp, MotionValue, Share, Subject, transform_reach,
};

use crate::color_fns::Interpolation;
use crate::customs::{CustomMap, NameSet, SharedPairs};
use crate::deps::{D_PSEUDO, D_SELF, D_SUBTREE, HasAnswers, Invalidation, invalidate};
use crate::gradient::{KindSpec, RadialSizeSpec};
use crate::grid::{GridAreas, GridNames, TrackItem, TrackList, TrackSpec};
use crate::hints::{meta_color_scheme_key, presentational_hints};
use crate::index::{AncestorFilter, RuleIndex};
use crate::known::KnownStyles;
use crate::layers::{self, SizeSpec};
use crate::properties::{
    ALL_PROPS, ClipPathSpec, ContentPart, ContentSpec, EdgeSpec, Expanded, FilterSpec,
    LineHeightSpec, PROP_COUNT, PaintSpec, Prop, PropName, RadiusSpec, SchemeSpec, TransformFn,
    Unparsed, VAlignSpec, Value, ValueCtx, WeightSpec, Wide, parse_value_text,
};
use crate::selectors::{MatchCtx, Selector, ShadowPseudo, Simple};
use crate::sheet::{
    CustomDecl, CustomValue, Decl, DeclBlock, OtherDecl, OtherTarget, OtherValue, QueryContext,
    RegSyntax, Sheet, StyleRule, parse_declaration_list,
};
use crate::subst;
use crate::values::{ColorSpec, LenCtx, LenSpec, Lin, lower};

/// CSS initial values (`ComputedStyle::default()` plus `border-width: medium`).
static INITIAL: LazyLock<ComputedStyle> = LazyLock::new(|| ComputedStyle {
    border_width: Edges::all(3.0),
    ..ComputedStyle::default()
});

fn initial_style() -> &'static ComputedStyle {
    &INITIAL
}

fn origin_level(o: StyleOrigin) -> u8 {
    match o {
        StyleOrigin::UserAgent => 0,
        StyleOrigin::User => 1,
        StyleOrigin::Author => 2,
    }
}

const AUTHOR: u8 = 2;

const PSEUDOS: [PseudoElement; 20] = [
    PseudoElement::Before,
    PseudoElement::After,
    PseudoElement::Marker,
    PseudoElement::FirstLine,
    PseudoElement::FirstLetter,
    PseudoElement::Placeholder,
    PseudoElement::Selection,
    PseudoElement::Backdrop,
    PseudoElement::CalendarPickerIndicator,
    PseudoElement::DateTimeEdit,
    PseudoElement::ColorSwatchWrapper,
    PseudoElement::ColorSwatch,
    PseudoElement::Bar,
    PseudoElement::BarValue,
    PseudoElement::BarFair,
    PseudoElement::BarPoor,
    PseudoElement::SliderTrack,
    PseudoElement::SliderThumb,
    PseudoElement::FileButton,
    PseudoElement::TargetText,
];

/// A rule that survived media filtering.
#[derive(Clone, Copy)]
struct RuleRef<'a> {
    rule: &'a StyleRule,
    origin: u8,
    /// Author-origin cascade layer rank: 0 = unlayered, 2..n = layers in
    /// first-appearance order (see [`layer_ranks`]).
    rank: u32,
}

/// All rules by number: the document's (UA, user, author), then each
/// shadow-tree group's, from `offsets[g]` on. Looked up one by one: a question
/// about one element must not go over the thousands a page has.
struct Rules<'a> {
    sheets: &'a [&'a Sheet],
    index: &'a RuleIndex,
    groups: &'a [ScopeGroup],
    offsets: &'a [u32],
    facts: &'a RuleFacts,
}

impl<'a> Rules<'a> {
    fn get(&self, r: u32) -> RuleRef<'a> {
        let at = |rules: &[(u32, u32)], r: u32| rules[r as usize];
        let (sheet, i, origin) = if (r as usize) < self.index.rules.len() {
            let (s, i) = at(&self.index.rules, r);
            let sheet = self.sheets[s as usize];
            (sheet, i, origin_level(sheet.origin))
        } else {
            let g = self.offsets.partition_point(|&off| off <= r) - 1;
            let group = &self.groups[g];
            let (s, i) = at(&group.index.rules, r - self.offsets[g]);
            (group.sheet(s), i, AUTHOR)
        };
        RuleRef {
            rule: &sheet.rules[i as usize],
            origin,
            rank: self.facts.ranks.get(r as usize).copied().unwrap_or(0),
        }
    }
}

/// What holds for a set of sheets, kept from one restyle to the next.
#[derive(Default)]
struct RuleFacts {
    /// Those sheets (by address) in order, and how many of the document's.
    key: Vec<usize>,
    /// The layer rank of each rule; empty without layers.
    ranks: Vec<u32>,
    /// Author rules give boxes to pseudo-elements that are nodes.
    box_rules: bool,
}

impl RuleFacts {
    fn new(
        key: Vec<usize>,
        sheets: &[&Sheet],
        index: &RuleIndex,
        groups: &[ScopeGroup],
    ) -> RuleFacts {
        let mut all: Vec<&Sheet> = sheets.to_vec();
        for g in groups {
            all.extend((0..g.keep.len() as u32).map(|i| g.sheet(i)));
        }
        let by_name = layer_ranks(&all);
        let mut ranks = Vec::new();
        if !by_name.is_empty() {
            let rank = |sheet: &Sheet, r: u32| {
                let layer = sheet.rules[r as usize].layer.as_deref();
                layer.and_then(|l| by_name.get(l).copied()).unwrap_or(0)
            };
            ranks.extend(
                index
                    .rules
                    .iter()
                    .map(|&(s, r)| rank(sheets[s as usize], r)),
            );
            for g in groups {
                ranks.extend(g.index.rules.iter().map(|&(s, r)| rank(g.sheet(s), r)));
            }
        }
        fn boxes<'s>(index: &RuleIndex, sheet: &dyn Fn(u32) -> &'s Sheet) -> bool {
            index.generated.iter().any(|e| {
                let (s, r) = index.rules[e.rule as usize];
                let sheet = sheet(s);
                let sel = &sheet.rules[r as usize].selectors[e.sel as usize];
                origin_level(sheet.origin) == AUTHOR
                    && matches!(sel.shadow.as_deref(),
                        Some(ShadowPseudo::Generated { name, .. })
                            if !name.starts_with("::view-transition"))
            })
        }
        let box_rules = boxes(index, &|s| sheets[s as usize])
            || groups.iter().any(|g| boxes(&g.index, &|s| g.sheet(s)));
        RuleFacts {
            key,
            ranks,
            box_rules,
        }
    }
}

/// Document-wide author-origin layer ranks (`0` = unlayered, `2..n`; `1` is
/// the `style` attribute's), from
/// the sheets in cascade order. The layers within one follow each other as
/// they first appear, declared names (`@layer a, b;` and block layers) before
/// those only rules use; a layer's own rules come after all layers in it.
fn layer_ranks(sheets: &[&Sheet]) -> HashMap<Box<str>, u32> {
    #[derive(Default)]
    struct Layer<'a> {
        name: &'a str,
        inner: Vec<usize>,
    }
    let mut layers = vec![Layer::default()];
    let mut known: HashMap<&str, usize> = HashMap::default();
    let declared = (sheets.iter()).flat_map(|s| s.layer_decls.iter().map(|d| &**d));
    let used = (sheets.iter()).flat_map(|s| s.rules.iter().filter_map(|r| r.layer.as_deref()));
    for name in declared.chain(used) {
        if known.contains_key(name) {
            continue;
        }
        let mut around = 0;
        let ends = name.match_indices('.').map(|(i, _)| i);
        for end in ends.chain([name.len()]) {
            around = *known.entry(&name[..end]).or_insert_with(|| {
                layers.push(Layer {
                    name: &name[..end],
                    inner: Vec::new(),
                });
                let new = layers.len() - 1;
                layers[around].inner.push(new);
                new
            });
        }
    }
    // From the last layer to the first, each before the ones in it.
    let mut ranks = HashMap::with_capacity_and_hasher(layers.len(), Default::default());
    let mut open = vec![0];
    let mut rank = layers.len() as u32;
    while let Some(i) = open.pop() {
        rank -= 1;
        if i != 0 {
            ranks.insert(layers[i].name.into(), rank + 2);
        }
        open.extend_from_slice(&layers[i].inner);
    }
    ranks
}

/// One matched declaration block with its cascade position.
#[derive(Clone, Copy)]
struct Matched<'a> {
    block: &'a DeclBlock,
    origin: u8,
    /// Cascade layer rank (0 = unlayered); the vector is already in
    /// normal-declaration order, `!important` regroups by rank (see
    /// [`cascade`]).
    rank: u32,
}

/// Data children need from their parent besides its computed style.
#[derive(Clone)]
struct Aux {
    customs: Arc<CustomMap>,
    grid: Option<Arc<GridNames>>,
}

type ContainerSizes = std::collections::HashMap<NodeId, ContainerSize>;

/// The [`Aux`] of the elements a pass visits: all of them, or, for a
/// restyle, a few.
enum Auxes {
    All(Vec<Option<Aux>>),
    Some(QuickMap<NodeId, Aux>),
}

impl Auxes {
    fn new(nodes: usize, few: bool) -> Auxes {
        if few {
            Auxes::Some(QuickMap::default())
        } else {
            Auxes::All(vec![None; nodes])
        }
    }

    fn get(&self, id: NodeId) -> Option<&Aux> {
        match self {
            Auxes::All(v) => v[id.index()].as_ref(),
            Auxes::Some(m) => m.get(&id),
        }
    }

    fn set(&mut self, id: NodeId, aux: Aux) {
        match self {
            Auxes::All(v) => v[id.index()] = Some(aux),
            Auxes::Some(m) => {
                m.insert(id, aux);
            }
        }
    }
}

/// The rule index of one distinct list of shadow-tree sheets, shared by
/// every shadow root with exactly these sheets (all instances of one
/// component).
struct ScopeGroup {
    /// Sheet addresses (the group's identity).
    key: Vec<usize>,
    /// The sheets (only `CssEngine` ones): `index` positions refer to
    /// them, and they keep the addresses unique while cached.
    keep: Vec<Arc<dyn Stylesheet>>,
    index: Arc<RuleIndex>,
}

impl ScopeGroup {
    fn sheet(&self, i: u32) -> &Sheet {
        self.keep[i as usize]
            .as_any()
            .downcast_ref::<Sheet>()
            .expect("only CssEngine sheets are kept")
    }
}

/// The shadow roots with sheets, by their sheet lists.
struct Scopes {
    groups: Vec<ScopeGroup>,
    /// Each shadow root's group.
    of: HashMap<NodeId, usize>,
    /// The same in the order of [`StyleInput::scoped_sheets`].
    order: Vec<(NodeId, usize)>,
}

impl Scopes {
    /// The addresses of the sheets that count.
    fn key(s: &lumen_common::style::ScopedSheets) -> impl Iterator<Item = usize> + '_ {
        s.sheets
            .iter()
            .filter(|x| x.as_any().is::<Sheet>())
            .map(|x| Arc::as_ptr(x) as *const u8 as usize)
    }

    /// The sheets of a shadow root.
    fn key_of(&self, root: &NodeId) -> Option<&[usize]> {
        self.of.get(root).map(|&g| &*self.groups[g].key)
    }

    /// The shadow roots of `input`: `old` while they and their sheets are the
    /// same, which a restyle must find out without looking for groups (a page
    /// may have hundreds of roots, each with sheets of its own, and ask for a
    /// style after every change). Else each distinct list is indexed once,
    /// reusing `old`'s indexes (built with the same media and quirks mode).
    fn new(input: &StyleInput<'_>, quirks: bool, old: Option<&Arc<Scopes>>) -> Arc<Scopes> {
        let scoped = || {
            let counts = |s: &&lumen_common::style::ScopedSheets| Scopes::key(s).next().is_some();
            input.scoped_sheets.iter().filter(counts)
        };
        if let Some(old) = old {
            let mut now = scoped();
            let same = |&(root, g): &(NodeId, usize)| {
                now.next().is_some_and(|s| {
                    s.scope == root && Scopes::key(s).eq(old.groups[g].key.iter().copied())
                })
            };
            if old.order.iter().all(same) && now.next().is_none() {
                return Arc::clone(old);
            }
        }
        let indexed: HashMap<&[usize], &Arc<RuleIndex>> = old
            .iter()
            .flat_map(|o| o.groups.iter().map(|g| (&*g.key, &g.index)))
            .collect();
        let mut groups: Vec<ScopeGroup> = Vec::new();
        let mut by_key: HashMap<Vec<usize>, usize> = HashMap::default();
        let mut of = HashMap::default();
        let mut order = Vec::new();
        for s in scoped() {
            let key: Vec<usize> = Scopes::key(s).collect();
            let g = match by_key.get(&key) {
                Some(&g) => g,
                None => {
                    let sheets = s.sheets.iter().filter(|x| x.as_any().is::<Sheet>());
                    let keep: Vec<Arc<dyn Stylesheet>> = sheets.cloned().collect();
                    let index = match indexed.get(&*key) {
                        Some(&index) => Arc::clone(index),
                        None => {
                            let sheets: Vec<&Sheet> = keep
                                .iter()
                                .filter_map(|x| x.as_any().downcast_ref::<Sheet>())
                                .collect();
                            Arc::new(RuleIndex::build(&sheets, input.media, quirks))
                        }
                    };
                    by_key.insert(key.clone(), groups.len());
                    groups.push(ScopeGroup { key, keep, index });
                    groups.len() - 1
                }
            };
            of.insert(s.scope, g);
            order.push((s.scope, g));
        }
        Arc::new(Scopes { groups, of, order })
    }
}

/// Per-document state kept in the `StyleMap` between (re)styles: the rule
/// index of the sheet set and the fingerprints of elements' [`Aux`] data.
struct DocCache {
    /// The sheets (by address) the index was built from…
    sheets: Vec<usize>,
    /// …kept alive so no other sheet can reuse an address (and so a sheet
    /// diff can still read the removed ones).
    author: Vec<Arc<dyn Stylesheet>>,
    media: MediaContext,
    quirks: bool,
    index: RuleIndex,
    /// [`aux_fingerprint`] of every styled element whose `Aux` is its own,
    /// i.e. not just its parent's custom properties without grid names.
    /// Lets a restyle tell whether an element's children see different
    /// custom properties / grid line names, without keeping the maps.
    aux: QuickMap<NodeId, (u64, Aux)>,
    /// By node: what the element's (and its pseudo-elements') declarations
    /// read of the inherited [`Aux`], so whether a change of it must
    /// recompute the element.
    aux_deps: Vec<NameSet>,
    /// The base URL styles were resolved against (`style`/`background`).
    base: Url,
    /// The document URL `base` was computed with.
    url: Url,
    /// [`meta_color_scheme_key`] the root's hints used.
    scheme: Option<Box<str>>,
    scopes: Arc<Scopes>,
    /// Running CSS animations and transitions (see [`crate::motion`]).
    motion: Motion,
    /// [`StyleInput::container_sizes`] the styles were computed with: a
    /// restyle recomputes what depends on those whose size changed.
    container_sizes: ContainerSizes,
    /// Elements with a `filter: url()`.
    svg_filters: Vec<NodeId>,
    /// Elements whose style reads their attributes or their place among
    /// their siblings (`attr()`, `sibling-index()`).
    tree_deps: HashSet<NodeId>,
    /// Elements whose style depends on the size of a container around them
    /// (`@container`, `cqw`).
    size_deps: HashSet<NodeId>,
    has_answers: HasAnswers,
    known: KnownStyles,
    facts: RuleFacts,
    /// Of the elements that animations style with every frame.
    matches: QuickMap<NodeId, Matches>,
    /// Styles found for elements that are not displayed ([`Mode::Probe`])
    /// since the last change of anything.
    probed: HashMap<NodeId, Arc<ComputedStyle>>,
    /// The custom properties around the root, one map for all passes:
    /// whether an element sees others than before is asked by address.
    initial: Arc<CustomMap>,
}

impl DocCache {
    fn new(sheets: &[&Sheet], input: &StyleInput<'_>, quirks: bool, base: &Url) -> DocCache {
        DocCache {
            sheets: sheet_key(sheets),
            author: input.author_sheets.to_vec(),
            media: *input.media,
            quirks,
            index: RuleIndex::build(sheets, input.media, quirks),
            aux: QuickMap::default(),
            aux_deps: Vec::new(),
            base: base.clone(),
            url: input.document.url.clone(),
            scheme: meta_color_scheme_key(input.document),
            scopes: Scopes::new(input, quirks, None),
            motion: Motion::default(),
            container_sizes: input.container_sizes.clone(),
            svg_filters: Vec::new(),
            tree_deps: HashSet::default(),
            size_deps: HashSet::default(),
            has_answers: HasAnswers::default(),
            known: KnownStyles::default(),
            facts: RuleFacts::default(),
            initial: Arc::default(),
            matches: QuickMap::default(),
            probed: HashMap::default(),
        }
    }

    /// The sheet diff from this cache's sheet set to `sheets`: `Some((added,
    /// removed))` when the sheets both have in common keep their order.
    fn diff<'s>(&'s self, sheets: &[&'s Sheet]) -> Option<(Vec<&'s Sheet>, Vec<&'s Sheet>)> {
        let new = sheet_key(sheets);
        let old_set: HashSet<usize> = self.sheets.iter().copied().collect();
        let new_set: HashSet<usize> = new.iter().copied().collect();
        let kept_old = self.sheets.iter().filter(|a| new_set.contains(a));
        let kept_new = new.iter().filter(|a| old_set.contains(a));
        if !kept_old.eq(kept_new) {
            return None;
        }
        let added = sheets
            .iter()
            .zip(&new)
            .filter(|(_, a)| !old_set.contains(a))
            .map(|(s, _)| *s)
            .collect();
        let removed = self
            .author
            .iter()
            .filter_map(|s| s.as_any().downcast_ref::<Sheet>())
            .filter(|&s| !new_set.contains(&(std::ptr::from_ref(s) as usize)))
            .collect();
        Some((added, removed))
    }
}

/// What an element matched when an animation styled it, for the next frame:
/// that moves on the values of an animation, not what selectors ask for. An
/// element that is styled for another reason loses it.
#[derive(Clone)]
struct Matches {
    /// [`Ctx::match_rules`], also as a visited link.
    rules: Vec<(u32, u32)>,
    visited: Option<Vec<(u32, u32)>>,
    /// The rules of its pseudo-elements, once asked for.
    pseudos: Option<Vec<(PseudoElement, u32, u32)>>,
    /// [`Ctx::has_starting`].
    starting: bool,
    /// The parent's custom properties and what the rules make of them,
    /// unless they read attributes or siblings.
    customs: Option<(Arc<CustomMap>, Arc<CustomMap>)>,
    /// The style without the animations, if only these change it.
    before: Option<Arc<Before>>,
    /// The same of its pseudo-elements.
    befores: Vec<(PseudoElement, Arc<Before>)>,
}

/// An element or pseudo-element whose animations set nothing but
/// [`moves_only`]: its style as far as it is without them, for the next frame,
/// and what it was made of.
struct Before {
    parent: Option<Arc<ComputedStyle>>,
    /// What `parent` was made of, if that moves as well and nothing of it is
    /// inherited.
    of: Option<Arc<Before>>,
    above: Aux,
    customs: Arc<CustomMap>,
    aux: Aux,
    cq: Option<(f32, f32)>,
    /// See [`Ctx::runs`].
    runs: Runs,
    size_dep: bool,
    style: ComputedStyle,
    flags: Flags,
    /// What values of the keyframes, by address (`runs` holds them), come to.
    values: Known,
    /// The last style made from this one: as long as the element has it, the
    /// next one differs in nothing but [`moves_only`] ([`moved`]).
    last: std::sync::Mutex<Option<Arc<ComputedStyle>>>,
}

type Known = std::sync::Mutex<Vec<(usize, Option<MotionValue>)>>;

/// The keyframes of the running animations; whether there are transitions.
type Runs = (Vec<Arc<[Keyframe]>>, bool);

/// Nothing else of a style depends on it.
fn moves_only(prop: MotionProp) -> bool {
    prop == MotionProp::Opacity || prop.transform_part().is_some()
}

fn sheet_key(sheets: &[&Sheet]) -> Vec<usize> {
    sheets
        .iter()
        .map(|s| std::ptr::from_ref(*s) as usize)
        .collect()
}

/// Content hash of what children see of an element's [`Aux`].
fn aux_fingerprint(customs: u64, grid: Option<&GridNames>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = lumen_common::hash::KeyedHasher::default();
    customs.hash(&mut h);
    if let Some(g) = grid {
        g.rows.hash(&mut h);
        g.cols.hash(&mut h);
        (g.open_rows, g.open_cols, g.spans).hash(&mut h);
    }
    h.finish()
}

/// Style-sharing cache key.
#[derive(Hash, PartialEq, Eq)]
struct ShareKey<'d> {
    parent: usize,
    parent_customs: usize,
    parent_grid: usize,
    rules: Vec<(u32, u32)>,
    visited_rules: Option<Vec<(u32, u32)>>,
    inline: Option<&'d str>,
    /// `cqw`/`cqh` bits (container query units depend on ancestor sizes).
    cq: Option<(u32, u32)>,
}

/// Pseudo-style sharing cache key.
#[derive(Hash, PartialEq, Eq)]
struct PseudoKey {
    element: usize,
    customs: usize,
    which: PseudoElement,
    rules: Vec<(u32, u32)>,
    /// `cqw`/`cqh` bits (container query units depend on ancestor sizes).
    cq: Option<(u32, u32)>,
}

/// Font-metrics cache key (`ex`/`ch`).
#[derive(Hash, PartialEq, Eq)]
struct MetricsKey {
    families: usize,
    size: u32,
    weight: u16,
    style: FontStyle,
    script: lumen_common::text::FontScript,
    settings: Option<Arc<lumen_common::text::FontSettings>>,
}

/// Elements an `appearance` applies to (Chrome's effective appearance;
/// `-webkit-appearance: button` on a `<div>` is ignored).
fn is_appearance_control(el: &ElementData) -> bool {
    el.namespace == Namespace::Html
        && matches!(
            el.name.as_str(),
            "input" | "button" | "select" | "textarea" | "meter" | "progress"
        )
}

/// `<input>`/`<textarea>`: the elements that may have `::placeholder` and
/// `::selection` styles (independent of `type`, so changing it never
/// changes which pseudo styles exist).
fn is_text_control(el: &ElementData) -> bool {
    el.namespace == lumen_common::dom::Namespace::Html && (el.is("input") || el.is("textarea"))
}

fn ptr<T: ?Sized>(a: &Arc<T>) -> usize {
    Arc::as_ptr(a) as *const u8 as usize
}

fn is_visited_link(el: &ElementData) -> bool {
    el.state.contains(ElementState::VISITED) && el.link_href().is_some()
}

/// What [`run`] does.
#[derive(Clone, Copy)]
pub(crate) enum Mode<'c> {
    /// Style the whole document into an empty map.
    Compute,
    /// Apply DOM changes; sheets and media as in the last call.
    Restyle(&'c ChangeLog),
    /// Apply DOM changes and a changed sheet set (same media and quirks
    /// mode, else everything is recomputed).
    Sheets(&'c ChangeLog),
    /// Advance the running animations/transitions of some elements
    /// (ascending; `None`: all) and recompute only the elements they
    /// affect.
    Tick(Option<&'c [NodeId]>),
    /// Compute the style of an element inside a `display: none` subtree
    /// (unstyled by the other modes) into the cell, leaving `styles` and the
    /// engine's cache as they are.
    Probe(NodeId, &'c Cell<Option<Arc<ComputedStyle>>>),
}

/// Compute ([`Mode::Compute`], into an empty `styles`) or incrementally
/// update styles. Returns the damage (irrelevant for a full compute into an
/// empty map: callers of `compute_styles` ignore it).
pub(crate) fn run(
    sheets: &[&Sheet],
    input: &StyleInput<'_>,
    styles: &mut StyleMap,
    mode: Mode<'_>,
) -> StyleDamage {
    let doc = input.document;
    let quirks = doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
    let mut steps = Steps::start();
    let tick = matches!(mode, Mode::Tick(_));
    let probe = match mode {
        Mode::Probe(id, out) => Some((id, out)),
        _ => None,
    };
    let changes = match mode {
        Mode::Compute | Mode::Tick(_) | Mode::Probe(..) => None,
        Mode::Restyle(ch) | Mode::Sheets(ch) => Some(ch),
    };
    let incremental = changes.is_some() || tick || probe.is_some();

    // 1. The rule index (media-filtered), reused while the sheet set, media
    // and quirks mode stay the same, else rebuilt. Without a usable cache
    // (first compute, a cloned map, other media) everything is recomputed;
    // with one, the change log and the sheet diff mark what to recompute.
    // What runs goes on either way.
    let cache = styles
        .engine_data()
        .take()
        .and_then(|d| d.downcast::<DocCache>().ok());
    let (old, carried) = match cache {
        Some(c) if incremental && c.quirks == quirks && c.media == *input.media => (Some(c), None),
        c => (None, c.map(|c| c.motion)),
    };
    let old = old.map(|mut old| {
        if probe.is_none() {
            old.probed = HashMap::default();
        }
        old
    });
    let (marks, cache, base) = match (changes, old) {
        (Some(ch), Some(mut old)) => {
            let scopes = Scopes::new(input, quirks, Some(&old.scopes));
            let same = old.sheets == sheet_key(sheets);
            let mut answers = std::mem::take(&mut old.has_answers);
            let diff = match mode {
                Mode::Sheets(_) if !same => old.diff(sheets),
                _ if same => Some((Vec::new(), Vec::new())),
                _ => None,
            };
            match diff {
                None => {
                    let base = doc.base_url();
                    let cache = DocCache {
                        motion: old.motion,
                        ..DocCache::new(sheets, input, quirks, &base)
                    };
                    (None, cache, base)
                }
                Some((added, removed)) => {
                    let mut dep_sheets = sheets.to_vec();
                    dep_sheets.extend(removed.iter().copied());
                    for g in &scopes.groups {
                        dep_sheets.extend((0..g.keep.len() as u32).map(|i| g.sheet(i)));
                    }
                    steps.lap("rules");
                    let inv = invalidate(doc, styles, &dep_sheets, ch, &mut answers);
                    steps.lap("invalidation");
                    drop(dep_sheets);
                    // The base URL moves only with `<base>` or the
                    // document URL (`pushState`).
                    let base = if !inv.head && old.url == doc.url {
                        old.base.clone()
                    } else {
                        doc.base_url()
                    };
                    let mut marks = match inv.inv {
                        Invalidation::Full => None,
                        Invalidation::None => Some((Vec::new(), false)),
                        Invalidation::Marked { marks } => Some((marks, true)),
                    };
                    if let Some((m, any)) = &mut marks {
                        if m.is_empty() {
                            m.resize(doc.len(), 0);
                        }
                        *any |= mark_head(doc, &old, &base, inv.head, m);
                        if !added.is_empty() || !removed.is_empty() {
                            *any |= mark_sheet_diff(doc, styles, &added, &removed, input.media, m);
                        }
                        *any |= mark_shadow(doc, ch, &old, sheets, &scopes, m);
                        *any |= mark_containers(doc, &old, input, m);
                        *any |= mark_svg_filters(doc, styles, &old.svg_filters, m);
                        *any |= mark_tree_deps(doc, ch, &old.tree_deps, m);
                    }
                    old.has_answers = answers;
                    if same && marks.as_ref().is_some_and(|(_, any)| !any) {
                        old.scopes = scopes;
                        *styles.engine_data() = Some(old);
                        return StyleDamage::None;
                    }
                    let marks = marks.map(|(m, _)| m);
                    if inv.head {
                        old.scheme = meta_color_scheme_key(doc);
                    }
                    let cache = if same {
                        DocCache { scopes, ..*old }
                    } else {
                        DocCache {
                            sheets: sheet_key(sheets),
                            author: input.author_sheets.to_vec(),
                            index: RuleIndex::build(sheets, input.media, quirks),
                            scopes,
                            ..*old
                        }
                    };
                    (marks, cache, base)
                }
            }
        }
        (None, Some(mut old)) if tick => {
            // Advance the clock; only the elements whose motion changed
            // need recomputing.
            let only = match mode {
                Mode::Tick(only) => only,
                _ => None,
            };
            let dirty = old.motion.tick(motion_now(), doc, styles, only);
            if dirty.is_empty() {
                *styles.engine_data() = Some(old);
                return StyleDamage::None;
            }
            let mut marks = vec![0u8; doc.len()];
            for of in dirty {
                if let Some(m) = marks.get_mut(of.node.index()) {
                    *m |= of.pseudo.map_or(D_SELF, |_| D_PSEUDO);
                }
            }
            mark_containers(doc, &old, input, &mut marks);
            let base = if old.url == doc.url {
                old.base.clone()
            } else {
                doc.base_url()
            };
            (Some(marks), *old, base)
        }
        (None, Some(old)) if probe.is_some() => {
            let base = if old.url == doc.url {
                old.base.clone()
            } else {
                doc.base_url()
            };
            (Some(Vec::new()), *old, base)
        }
        // Probing needs the rule index of a styled document.
        _ if probe.is_some() => return StyleDamage::None,
        _ => {
            let base = doc.base_url();
            (None, DocCache::new(sheets, input, quirks, &base), base)
        }
    };
    let force_all = marks.is_none();
    steps.lap("marks");
    let marked = marks
        .as_ref()
        .map_or(doc.len(), |m| m.iter().filter(|&&m| m != 0).count());
    let DocCache {
        sheets: sheet_ids,
        author,
        media: _,
        quirks: _,
        index,
        aux: mut store,
        mut aux_deps,
        base: _,
        url: _,
        scheme,
        scopes,
        motion,
        container_sizes,
        mut svg_filters,
        mut tree_deps,
        mut size_deps,
        mut has_answers,
        known,
        mut facts,
        mut matches,
        mut probed,
        initial,
    } = cache;
    if force_all {
        matches.clear();
        store.clear();
        aux_deps.clear();
        tree_deps.clear();
        size_deps.clear();
        has_answers = HasAnswers::default();
    }
    let mut motion = carried.unwrap_or(motion);
    motion.now = motion_now();
    for c in changes.iter().flat_map(|c| &c.changes) {
        if let DomChange::Recycled { node } = c {
            motion.forget(*node);
        }
    }
    if force_all || matches!(mode, Mode::Sheets(_)) {
        motion.forget_effects();
    }
    let motion = RefCell::new(motion);
    let groups = &scopes.groups;
    let mut offsets = Vec::with_capacity(groups.len());
    let mut count = index.rules.len();
    for g in groups {
        offsets.push(count as u32);
        count += g.index.rules.len();
    }
    let mut key = sheet_ids.clone();
    key.push(groups.len());
    key.extend(groups.iter().flat_map(|g| g.key.iter().copied()));
    if facts.key != key {
        matches.clear();
        facts = RuleFacts::new(key, sheets, &index, groups);
    }
    let rules = Rules {
        sheets,
        index: &index,
        groups,
        offsets: &offsets,
        facts: &facts,
    };
    let mut mctx = MatchCtx::new(doc, quirks);
    let mut vctx = MatchCtx::new(doc, quirks);
    (mctx.reveals, vctx.reveals) = (probe.is_some(), probe.is_some());
    vctx.visited_mode = true;
    let has_link_deps = has_link_deps(sheets);

    // `@keyframes` by name across the applying sheets (later ones win).
    let mut keyframes: HashMap<&str, &crate::keyframes::Keyframes> = HashMap::default();
    for sheet in sheets
        .iter()
        .copied()
        .chain(
            groups
                .iter()
                .flat_map(|g| (0..g.keep.len() as u32).map(|i| g.sheet(i))),
        )
        .filter(|s| !s.keyframes.is_empty() && s.applies(input.media))
    {
        for kf in &sheet.keyframes {
            if kf.media.as_ref().is_none_or(|m| m.matches(input.media)) {
                keyframes.insert(&kf.name, kf);
            }
        }
    }
    let mut tries: HashMap<&str, &Arc<DeclBlock>> = HashMap::default();
    for sheet in sheets
        .iter()
        .filter(|s| !s.tries.is_empty() && s.applies(input.media))
    {
        for t in &sheet.tries {
            if t.media.as_ref().is_none_or(|m| m.matches(input.media)) {
                tries.insert(&t.name, &t.block);
            }
        }
    }
    let applying = sheets.iter().filter(|s| s.applies(input.media));
    let feature_values: Vec<&crate::font_settings::FeatureValuesRule> = applying
        .flat_map(|s| s.feature_values.iter())
        .filter(|r| r.media.as_ref().is_none_or(|m| m.matches(input.media)))
        .map(|r| &**r)
        .collect();
    let mut functions: HashMap<&str, &subst::FunctionRule> = HashMap::default();
    for sheet in sheets
        .iter()
        .filter(|s| !s.extras.functions.is_empty() && s.applies(input.media))
    {
        for f in &sheet.extras.functions {
            if f.media.as_ref().is_none_or(|m| m.matches(input.media)) {
                functions.insert(&f.name, f);
            }
        }
    }
    // `@property` registrations (the last one per name wins): the root
    // starts from every initial value; non-inherited ones reset per element.
    let mut registered: HashMap<&str, &crate::sheet::PropertyRule> = HashMap::default();
    for sheet in sheets
        .iter()
        .filter(|s| !s.properties.is_empty() && s.applies(input.media))
    {
        for p in &sheet.properties {
            registered.insert(&p.name, p);
        }
    }
    let reset_customs: Vec<(Arc<str>, Option<Arc<str>>)> = registered
        .values()
        .filter(|p| !p.inherits)
        .map(|p| (p.name.clone(), p.initial.clone()))
        .collect();
    let own_customs: CustomMap = registered
        .values()
        .filter_map(|p| Some((p.name.clone(), p.initial.clone()?)))
        .collect();
    let empty_customs = match own_customs.fingerprint() == initial.fingerprint() {
        true => initial,
        false => Arc::new(own_customs),
    };
    let initial = empty_customs.clone();
    let typed_customs: Vec<&crate::sheet::PropertyRule> = registered
        .values()
        .copied()
        .filter(|p| p.syntax != RegSyntax::Tokens)
        .collect();
    let ctx = Ctx {
        doc,
        rules: &rules,
        index: &index,
        groups,
        offsets: &offsets,
        scopes: &scopes.of,
        has_pseudo_rules: index.has_pseudo_rules()
            || groups.iter().any(|g| g.index.has_pseudo_rules()),
        box_rules: facts.box_rules,
        mctx: &mctx,
        vctx: &vctx,
        base: &base,
        media: input.media,
        text: input.text,
        quirks,
        has_link_deps,
        root_font: Cell::new(16.0),
        root_line_height: Cell::new(19.2),
        cache: HashMap::default(),
        pseudo_cache: HashMap::default(),
        metrics: RefCell::new(HashMap::default()),
        uses_metrics: Cell::new(false),
        reads: Cell::new(NameSet::NONE),
        container_sizes: input.container_sizes,
        has_cq: Cell::new(false),
        size_dep: Cell::new(false),
        has_scroll_cq: Cell::new(false),
        ancestors: Cell::new(None),
        empty: Aux {
            customs: empty_customs.clone(),
            grid: None,
        },
        keyframes: &keyframes,
        reset_customs: &reset_customs,
        typed_customs: &typed_customs,
        motion: &motion,
        query_customs: RefCell::new(empty_customs),
        starting: Cell::new(false),
        has_starting: Cell::new(false),
        tries: &tries,
        feature_values: &feature_values,
        functions: &functions,
        tree_dep: Cell::new(false),
        siblings: RefCell::default(),
        known: RefCell::new(known),
        matches: RefCell::new(matches),
        reuse: Cell::new(false),
        keep: Cell::new(false),
        quick: Cell::new(false),
        moved: Cell::new(None),
        pseudos_moved: RefCell::default(),
        conditional: Cell::new(false),
    };
    if incremental
        && let Some(r) = doc.document_element()
        && let Some(s) = styles.get(r)
    {
        let s = s.plain();
        ctx.root_font.set(s.font_size);
        let lh = ctx.line_height_of(s);
        ctx.root_line_height.set(lh);
    }

    steps.lap("preparing");
    let mut t = Traversal {
        ctx,
        marks,
        incremental,
        tick,
        aux: Auxes::new(doc.len(), incremental),
        store,
        aux_deps,
        hidden: false,
        damage: StyleDamage::None,
        svg_filters: Vec::new(),
        tree_deps,
        size_deps,
        shared_differ: SharedPairs::default(),
    };
    if let Some((id, out)) = probe {
        out.set(t.probe(styles, id));
    } else {
        t.run(styles, force_all);
    }
    if t.ctx.has_cq.get() {
        styles.set_has_container_queries(true);
    }
    if t.ctx.has_scroll_cq.get() {
        styles.set_has_scroll_queries(true);
    }
    if t.ctx.uses_metrics.get() {
        styles.set_uses_font_metrics(true);
    }
    // Nodes can only stop being styled when the tree changed or an element
    // became `display: none`.
    let tree_changed = changes.is_some_and(|c| {
        c.changes.iter().any(|c| match c {
            DomChange::Children { .. } => true,
            DomChange::Recycled { node } => styles.get(*node).is_some(),
            _ => false,
        })
    });
    if incremental && (force_all || tree_changed || t.hidden) && sweep(doc, styles, &mut t.store) {
        t.damage = StyleDamage::Relayout;
    }
    steps.lap("cascade");
    steps.report(marked);
    let store = std::mem::take(&mut t.store);
    let aux_deps = std::mem::take(&mut t.aux_deps);
    let mut tree_deps = std::mem::take(&mut t.tree_deps);
    let mut size_deps = std::mem::take(&mut t.size_deps);
    if tree_changed {
        tree_deps.retain(|&n| styles.get(n).is_some());
        size_deps.retain(|&n| styles.get(n).is_some());
    }
    let damage = t.damage;
    if let Some((id, out)) = probe {
        let style = out.take();
        if let Some(style) = &style
            && probed.len() < MAX_PROBED
        {
            probed.insert(id, style.clone());
        }
        out.set(style);
    } else {
        let mut motion = motion.borrow_mut();
        if !motion.is_empty() {
            motion.drop_undeclared(styles);
            if force_all || tree_changed || t.hidden {
                motion.sweep(doc, styles);
            }
        }
        styles.extend_motion(motion.take_events());
        svg_filters.append(&mut t.svg_filters);
        svg_filters.sort_unstable();
        svg_filters.dedup();
        svg_filters.retain(|&n| {
            styles
                .get(n)
                .is_some_and(|s| svg_filter_ops(s).next().is_some())
        });
    }
    let known = t.ctx.known.take();
    let mut matches = t.ctx.matches.take();
    if motion.borrow().is_empty() {
        matches = QuickMap::default();
    } else if tree_changed || t.hidden {
        matches.retain(|&n, _| styles.get(n).is_some());
    }
    drop(t);
    *styles.engine_data() = Some(Box::new(DocCache {
        sheets: sheet_ids,
        author,
        media: *input.media,
        quirks,
        index,
        aux: store,
        aux_deps,
        base,
        url: doc.url.clone(),
        scheme,
        scopes,
        motion: motion.into_inner().settled(),
        // A probe styles nothing: changed sizes stay pending.
        container_sizes: if probe.is_some() || container_sizes == *input.container_sizes {
            container_sizes
        } else {
            input.container_sizes.clone()
        },
        svg_filters,
        tree_deps,
        size_deps,
        has_answers,
        known,
        facts,
        matches,
        probed,
        initial,
    }));
    damage
}

/// What the parts of a slow style pass took (`LUMEN_TRACE_ENGINE`).
struct Steps(Option<(std::time::Instant, String)>);

impl Steps {
    fn start() -> Steps {
        static ON: std::sync::LazyLock<bool> =
            std::sync::LazyLock::new(|| std::env::var_os("LUMEN_TRACE_ENGINE").is_some());
        Steps(ON.then(|| (std::time::Instant::now(), String::new())))
    }

    fn lap(&mut self, name: &str) {
        if let Some((last, parts)) = &mut self.0 {
            use std::fmt::Write;
            let ms = last.elapsed().as_millis();
            if ms >= 2 {
                let _ = write!(parts, " {name} {ms}");
            }
            *last = std::time::Instant::now();
        }
    }

    fn report(&self, marked: usize) {
        if let Some((_, parts)) = self.0.as_ref().filter(|(_, p)| !p.is_empty()) {
            eprintln!("lumen-css: {marked} elements marked, ms:{parts}");
        }
    }
}

/// So many styles of elements not displayed are kept.
const MAX_PROBED: usize = 4096;

/// The style found before for `id`, which is not displayed, if nothing has
/// changed since.
pub(crate) fn probed(
    input: &StyleInput<'_>,
    styles: &StyleMap,
    id: NodeId,
) -> Option<Arc<ComputedStyle>> {
    let cache = styles.engine_data_ref()?.downcast_ref::<DocCache>()?;
    (cache.media == *input.media)
        .then(|| cache.probed.get(&id).cloned())
        .flatten()
}

/// The SVG filters `s` refers to.
fn svg_filter_ops(s: &ComputedStyle) -> impl Iterator<Item = &SvgFilter> {
    s.filter
        .iter()
        .chain(s.backdrop_filter.iter())
        .filter_map(|op| match op {
            FilterOp::Svg(f) => Some(&**f),
            _ => None,
        })
}

/// Mark the elements of `users` whose attributes or siblings changed.
fn mark_tree_deps(
    doc: &Document,
    changes: &ChangeLog,
    users: &HashSet<NodeId>,
    marks: &mut [u8],
) -> bool {
    let mut any = false;
    if users.is_empty() {
        return any;
    }
    let mut mark = |id: NodeId| {
        if users.contains(&id) {
            marks[id.index()] |= D_SELF;
            any = true;
        }
    };
    let mut parents = HashSet::default();
    for c in &changes.changes {
        match c {
            DomChange::Attribute { element, .. } => mark(*element),
            DomChange::Children { parent } if parents.insert(*parent) => {
                doc.children(*parent).for_each(&mut mark);
            }
            _ => {}
        }
    }
    any
}

/// Mark the elements of `users` whose SVG filters came, went or changed.
fn mark_svg_filters(doc: &Document, styles: &StyleMap, users: &[NodeId], marks: &mut [u8]) -> bool {
    let mut any = false;
    for &id in users {
        let changed = styles
            .get(id)
            .is_some_and(|s| svg_filter_ops(s).any(|f| *f != SvgFilter::find(doc, &f.url)));
        if changed
            && doc.element(id).is_some()
            && let Some(m) = marks.get_mut(id.index())
        {
            *m |= D_SELF;
            any = true;
        }
    }
    any
}

/// Mark what depends on a query container whose size differs between the one
/// `old` was computed with and the input's. Returns whether any was marked.
fn mark_containers(
    doc: &Document,
    old: &DocCache,
    input: &StyleInput<'_>,
    marks: &mut [u8],
) -> bool {
    let (old, new, users) = (&old.container_sizes, input.container_sizes, &old.size_deps);
    let changed: HashSet<NodeId> = old
        .iter()
        .filter(|&(id, s)| new.get(id) != Some(s))
        .map(|(id, _)| *id)
        .chain(new.keys().filter(|id| !old.contains_key(id)).copied())
        .collect();
    if changed.is_empty() {
        return false;
    }
    let mut any = false;
    for &id in users {
        if doc.element(id).is_some()
            && let Some(m) = marks.get_mut(id.index())
            && doc.ancestors(id).any(|a| changed.contains(&a))
        {
            *m |= D_SELF;
            any = true;
        }
    }
    any
}

fn has_link_deps(sheets: &[&Sheet]) -> bool {
    let visited_bit = ElementState::VISITED.bits().trailing_zeros() as usize;
    sheets
        .iter()
        .any(|s| !s.deps.states[visited_bit].is_empty())
}

/// What the parts `names` are called outside a host with `exportparts`
/// `list` (`inner, inner: outer`).
fn exported<'d>(list: &'d str, names: &[&str]) -> Vec<&'d str> {
    list.split(',')
        .filter_map(|entry| {
            let (inner, outer) = entry.split_once(':').unwrap_or((entry, entry));
            names.contains(&inner.trim()).then_some(outer.trim())
        })
        .collect()
}

/// Mark what shadow DOM changes affect beyond the sheets' invalidation maps
/// (which match within one tree): a shadow root whose sheets changed → its
/// host's subtree; a host's attributes/state → its subtree if some rule
/// asks for them (`:host()`, `::part()`), else itself; a host child's attributes/state →
/// itself (`::slotted()`), its `slot` attribute or a slot's `name` →
/// the host's subtree; child list changes that can move slot assignments
/// → the host's subtree. Returns whether anything was marked.
fn mark_shadow(
    doc: &Document,
    changes: &ChangeLog,
    old: &DocCache,
    sheets: &[&Sheet],
    scopes: &Arc<Scopes>,
    marks: &mut [u8],
) -> bool {
    let mut any = false;
    let mut mark = |id: NodeId, f: u8| {
        if let Some(m) = marks.get_mut(id.index()) {
            *m |= f;
            any = true;
        }
    };
    let host_of = |root: NodeId| {
        (root.index() < doc.len())
            .then(|| doc.shadow_host(root))
            .flatten()
    };
    if !Arc::ptr_eq(&old.scopes, scopes) {
        let roots = scopes.order.iter().chain(&old.scopes.order);
        for (root, _) in roots {
            if old.scopes.key_of(root) != scopes.key_of(root)
                && let Some(h) = host_of(*root)
            {
                mark(h, D_SUBTREE);
            }
        }
    }
    if !doc.has_shadow_roots() {
        return any;
    }
    let is_host = |id: NodeId| doc.shadow_root(id).is_some();
    // (`dir` and `lang` go down the flat tree.)
    let reaches_in = |change: &DomChange| {
        matches!(change, DomChange::Attribute { name, .. }
            if ["dir", "lang", "slot", "exportparts"].iter().any(|n| name.eq_ignore_ascii_case(n)))
            || sheets.iter().any(|s| s.deps.reaches_into_shadow(change))
            || scopes.groups.iter().any(|g| {
                (0..g.keep.len() as u32).any(|i| g.sheet(i).deps.reaches_into_shadow(change))
            })
    };
    for c in &changes.changes {
        match c {
            DomChange::Attribute { element: e, .. } | DomChange::State { element: e, .. } => {
                let e = *e;
                if is_host(e) {
                    mark(e, if reaches_in(c) { D_SUBTREE } else { D_SELF });
                }
                let name = match c {
                    DomChange::Attribute { name, .. } => &**name,
                    _ => "",
                };
                let parent = doc.node(e).parent();
                if let Some(p) = parent.filter(|&p| is_host(p)) {
                    if name == "slot" {
                        mark(p, D_SUBTREE);
                    } else {
                        mark(e, D_SELF);
                    }
                }
                // (`::part(x):hover` too.)
                if name == "part" || doc.element(e).is_some_and(|el| el.has_attr("part")) {
                    mark(e, D_SELF);
                }
                if name == "name"
                    && doc.element(e).is_some_and(|el| el.is("slot"))
                    && let Some(h) = doc.containing_shadow_root(e).and_then(host_of)
                {
                    mark(h, D_SUBTREE);
                }
            }
            DomChange::Children { parent } => {
                let p = *parent;
                if is_host(p) {
                    mark(p, D_SUBTREE);
                } else if let Some(h) = doc.containing_shadow_root(p).and_then(host_of)
                    && doc.children(h).next().is_some()
                {
                    // Slots may have come or gone: the host's light
                    // children move.
                    mark(h, D_SUBTREE);
                }
            }
            DomChange::Inserted { node } => {
                if doc.node(*node).parent().is_some_and(is_host) {
                    mark(*node, D_SUBTREE);
                }
            }
            DomChange::Text { .. }
            | DomChange::Texts { .. }
            | DomChange::Removed { .. }
            | DomChange::Recycled { .. } => {}
        }
    }
    any
}

/// Mark what changed in the document-level inputs of styling since `old`:
/// the `<meta name=color-scheme>` (only re-read when `head` says the head
/// or a `<meta>`/`<base>` changed) → the root; the base URL (also moved by
/// `history.pushState`) → elements resolving URLs against it. Returns
/// whether anything was marked.
fn mark_head(doc: &Document, old: &DocCache, base: &Url, head: bool, marks: &mut [u8]) -> bool {
    let mut any = false;
    if head
        && meta_color_scheme_key(doc) != old.scheme
        && let Some(root) = doc.document_element()
    {
        marks[root.index()] |= D_SELF;
        any = true;
    }
    if *base != old.base {
        for id in doc.descendants(doc.root()) {
            if doc
                .element(id)
                .is_some_and(|e| e.has_attr("style") || e.has_attr("background"))
            {
                marks[id.index()] |= D_SELF;
                any = true;
            }
        }
    }
    any
}

/// Mark the styled elements that a rule of an added or removed sheet
/// matches now (with `:visited` too, inside visited links). Removed sheets'
/// rules that matched before the DOM changes but no longer do are covered
/// by their invalidation maps (the caller passes them to `invalidate`).
/// Returns whether anything was marked.
fn mark_sheet_diff(
    doc: &Document,
    styles: &StyleMap,
    added: &[&Sheet],
    removed: &[&Sheet],
    media: &MediaContext,
    marks: &mut [u8],
) -> bool {
    let quirks = doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
    let changed: Vec<&Sheet> = added.iter().chain(removed).copied().collect();
    let index = RuleIndex::build(&changed, media, quirks);
    if index.rules.is_empty() {
        return false;
    }
    let mctx = MatchCtx::new(doc, quirks);
    let mut vctx = MatchCtx::new(doc, quirks);
    vctx.visited_mode = true;
    let link_deps = has_link_deps(&changed);
    let selector = |e: crate::index::Entry| {
        let (s, r) = index.rules[e.rule as usize];
        &changed[s as usize].rules[r as usize].selectors[e.sel as usize]
    };
    let mut any = false;
    // Elements without an old style are new (styled anyway, with their
    // subtrees) or inside `display: none` (styled once that changes).
    let mut stack: Vec<(NodeId, bool)> = doc
        .children(doc.root())
        .filter(|&c| doc.node(c).is_element())
        .map(|c| (c, false))
        .collect();
    while let Some((id, visited)) = stack.pop() {
        let Some(el) = doc.element(id) else { continue };
        let Some(style) = styles.get(id) else {
            continue;
        };
        let visited = visited || is_visited_link(el);
        let mut hit = !index.generated.is_empty() && !doc.generated(id).is_empty();
        let ancestors = crate::index::AncestorFilter::of(doc, id, quirks);
        for ix in [&index.elements, &index.pseudos] {
            ix.for_candidates(el, mctx.is_root(id), quirks, &ancestors, |e| {
                if !hit {
                    let sel = selector(e);
                    hit = mctx.matches(sel, id) || visited && link_deps && vctx.matches(sel, id);
                }
            });
        }
        if hit {
            marks[id.index()] |= D_SELF;
            any = true;
        }
        if style.display != Display::None {
            stack.extend(
                doc.children(id)
                    .filter(|&c| doc.node(c).is_element())
                    .map(|c| (c, visited)),
            );
        }
    }
    any
}

/// Elements around the deepest one that gets a style. What is further down is
/// not displayed: layout and painting recurse over the boxes, and a stack
/// overflow ends the whole process. The HTML parser stops at 513; only
/// script builds deeper trees (which crash Chrome's tab).
const MAX_DEPTH: u32 = 1024;

struct Frame {
    id: NodeId,
    /// Flat-tree elements around it.
    depth: u32,
    /// The flat-tree parent element (what `id` inherits from).
    parent: Option<NodeId>,
    /// The shadow root whose tree `id` is in (`None`: the document tree).
    tree: Option<NodeId>,
    parent_changed: bool,
    /// The parent's custom properties / grid line names changed.
    parent_aux: NameSet,
    force: bool,
    visited: bool,
}

/// The element children of `id` in the flat tree (= the DOM tree without
/// shadow roots).
fn element_children(doc: &Document, id: NodeId, out: &mut Vec<NodeId>) {
    let is_el = |c: &NodeId| doc.node(*c).is_element();
    if doc.has_flat_tree() {
        out.extend(doc.flat_children(id).filter(is_el));
    } else {
        out.extend(doc.children(id).filter(is_el));
    }
}

/// Drop the styles (and aux fingerprints) of nodes no longer styled:
/// removed, recycled, under a `display: none` ancestor or too deep. Returns
/// whether any were dropped.
fn sweep(doc: &Document, styles: &mut StyleMap, store: &mut QuickMap<NodeId, (u64, Aux)>) -> bool {
    let mut reach = vec![false; doc.len()];
    let mut stack: Vec<(NodeId, u32)> = doc.children(doc.root()).map(|c| (c, 0)).collect();
    let mut children = Vec::new();
    while let Some((id, depth)) = stack.pop() {
        if !doc.node(id).is_element() {
            continue;
        }
        reach[id.index()] = true;
        if depth < MAX_DEPTH && styles.get(id).is_some_and(|s| s.display != Display::None) {
            element_children(doc, id, &mut children);
            stack.extend(children.drain(..).map(|c| (c, depth + 1)));
        }
    }
    let mut dropped = false;
    for i in 0..styles.len() {
        let id = NodeId::from_index(i);
        if styles.get(id).is_some() && !reach.get(i).copied().unwrap_or(false) {
            styles.remove(id);
            dropped = true;
        }
    }
    store.retain(|id, _| reach.get(id.index()).copied().unwrap_or(false));
    dropped
}

struct Traversal<'a> {
    ctx: Ctx<'a>,
    marks: Option<Vec<u8>>,
    incremental: bool,
    /// [`Mode::Tick`].
    tick: bool,
    aux: Auxes,
    /// [`DocCache::aux`], updated for every recomputed element.
    store: QuickMap<NodeId, (u64, Aux)>,
    /// [`DocCache::aux_deps`], updated for every recomputed element.
    aux_deps: Vec<NameSet>,
    /// Some element became `display: none` (its descendants lose their
    /// styles).
    hidden: bool,
    /// Elements styled with a `filter: url()`.
    svg_filters: Vec<NodeId>,
    /// [`DocCache::tree_deps`].
    tree_deps: HashSet<NodeId>,
    /// [`DocCache::size_deps`].
    size_deps: HashSet<NodeId>,
    /// [`CustomMap::differing`] of the pairs of shared properties met.
    shared_differ: SharedPairs,
    damage: StyleDamage,
}

/// Computed value of custom property `name` on `element`: the map of the
/// nearest flat-tree ancestor-or-self that has its own custom properties.
pub(crate) fn custom_property(
    doc: &Document,
    styles: &StyleMap,
    element: NodeId,
    name: &str,
) -> Option<String> {
    let cache = styles.engine_data_ref()?.downcast_ref::<DocCache>()?;
    let mut id = Some(element);
    while let Some(e) = id {
        if let Some((_, aux)) = cache.aux.get(&e) {
            return aux
                .customs
                .get(name)
                .map(|v| v.replace(subst::TAINT, "").trim().to_owned());
        }
        id = parent_element(doc, e);
    }
    None
}

/// The flat-tree parent element of `id` (its parent for inheritance).
fn parent_element(doc: &Document, id: NodeId) -> Option<NodeId> {
    doc.flat_parent(id).filter(|&p| doc.node(p).is_element())
}

impl<'a> Traversal<'a> {
    /// [`Mode::Probe`]: style `target` and its unstyled flat-tree ancestors
    /// (below the nearest styled one) top-down, without storing anything.
    fn probe(&mut self, styles: &StyleMap, target: NodeId) -> Option<Arc<ComputedStyle>> {
        let doc = self.ctx.doc;
        let mut chain = vec![target];
        let mut top = parent_element(doc, target);
        // (The styles of what a closed `<details>` hides say just that.)
        while let Some(p) = top
            && (styles.get(p).is_none() || doc.in_closed_details(p))
        {
            chain.push(p);
            top = parent_element(doc, p);
        }
        // (Below a displayed one: deeper than `MAX_DEPTH`, or what a closed
        // `<details>` hides.)
        let hidden = |t: NodeId| styles.get(t).is_some_and(|s| s.display == Display::None);
        let concealed = chain.last().is_some_and(|&c| doc.in_closed_details(c));
        let top = top.filter(|&t| hidden(t) || concealed)?;
        let mut visited = false;
        let mut a = Some(top);
        while let Some(x) = a {
            if doc.element(x).is_some_and(is_visited_link) {
                visited = true;
                break;
            }
            a = parent_element(doc, x);
        }
        let mut parent = styles.get(top).cloned();
        let mut paux = self.aux_of(top);
        for &id in chain.iter().rev() {
            let el = doc.element(id)?;
            visited |= is_visited_link(el);
            let tree = doc.containing_shadow_root(id);
            let (style, aux) =
                self.ctx
                    .style_element(id, styles, el, tree, parent.as_ref(), &paux, visited);
            parent = Some(style);
            paux = aux;
        }
        parent
    }

    fn bump(&mut self, d: StyleDamage) {
        self.damage = self.damage.max(d);
    }

    fn reads(&self, id: NodeId) -> NameSet {
        self.aux_deps.get(id.index()).copied().unwrap_or_default()
    }

    fn set_reads(&mut self, id: NodeId, reads: NameSet) {
        let i = id.index();
        if i >= self.aux_deps.len() {
            if reads.is_empty() {
                return;
            }
            self.aux_deps.resize(i + 1, NameSet::NONE);
        }
        self.aux_deps[i] = reads;
    }

    fn run(&mut self, styles: &mut StyleMap, force_all: bool) {
        let doc = self.ctx.doc;
        let motion = self.ctx.motion;
        // Elements with a marked descendant: the only clean subtrees the
        // walk must enter (unless what they inherit changed).
        let mut dirty_below = vec![false; if self.marks.is_some() { doc.len() } else { 0 }];
        if let Some(marks) = &self.marks {
            for (i, _) in marks.iter().enumerate().filter(|(_, m)| **m != 0) {
                let mut a = parent_element(doc, NodeId::from_index(i));
                while let Some(p) = a {
                    if std::mem::replace(&mut dirty_below[p.index()], true) {
                        break;
                    }
                    a = parent_element(doc, p);
                }
            }
        }
        let mut stack: Vec<Frame> = if self.tick {
            self.outermost_marked(styles, &dirty_below)
        } else {
            Vec::new()
        };
        let whole = doc
            .children(doc.root())
            .filter(|_| !self.tick)
            .map(|id| Frame {
                id,
                depth: 0,
                parent: None,
                tree: None,
                parent_changed: false,
                parent_aux: NameSet::NONE,
                force: force_all,
                visited: false,
            });
        stack.extend(whole);
        stack.reverse();
        let mut children = Vec::new();
        let counted = lumen_common::tally::start();
        let (mut styled, mut first) = (0, None);
        // The walk's current flat-tree path: each element with the ancestor
        // filter of its children (a superset of their DOM ancestors').
        let mut path: Vec<(NodeId, AncestorFilter)> = Vec::new();
        while let Some(f) = stack.pop() {
            let id = f.id;
            let Some(el) = doc.element(id) else { continue };
            let parent = f.parent;
            let mark = self.marks.as_ref().map_or(0, |m| m[id.index()]);
            let visited = f.visited || is_visited_link(el);
            // Children of an element whose custom properties / grid line
            // names changed depend on them only through `var()`, named grid
            // lines or their own custom properties.
            let reads = f.parent_aux.meets(self.reads(id))
                || (!f.parent_aux.is_empty() && self.store.contains_key(&id));
            let need =
                f.force || f.parent_changed || reads || mark != 0 || styles.get(id).is_none();
            if !need
                && f.parent_aux.is_empty()
                && !dirty_below.get(id.index()).copied().unwrap_or(true)
            {
                // Nothing below can change.
                continue;
            }
            let old = styles.get(id).cloned();
            while path.last().is_some_and(|&(n, _)| Some(n) != parent) {
                path.pop();
            }
            let filter = match (parent, path.last()) {
                (None, _) => AncestorFilter::EMPTY,
                (Some(_), Some(&(_, filter))) => filter,
                (Some(_), None) => AncestorFilter::of(doc, id, self.ctx.quirks),
            };
            self.ctx.ancestors.set(Some((id, filter)));
            if need {
                styled += 1;
                first.get_or_insert((id, mark, reads));
            }
            let mut changed = false;
            // Skipped: same aux as the parent, so what children see changed
            // with it.
            let mut aux_changed = f.parent_aux;
            let mut child_force = f.force || mark & D_SUBTREE != 0;
            // (Pseudo-elements that are nodes match with their element.)
            let mut generated_force = need && doc.has_flat_tree();
            let style = if let Some(old) = old.as_ref().filter(|o| {
                let clean = !f.force && !f.parent_changed && !reads;
                self.tick
                    && mark == D_PSEUDO
                    && clean
                    && o.display != Display::None
                    && self.ctx.matches.borrow().contains_key(&id)
            }) {
                // Its own style is as it was.
                let old = old.clone();
                generated_force = false;
                let aux = self.aux_of(id);
                self.ctx.reads.set(NameSet::NONE);
                self.ctx.size_dep.set(false);
                self.ctx.has_starting.set(false);
                self.ctx.reuse.set(true);
                self.ctx.keep.set(true);
                self.update_pseudo(id, el, f.tree, &old, &aux, styles);
                old
            } else if need {
                let paux = match parent {
                    Some(p) => self.aux_of(p),
                    None => self.ctx.empty.clone(),
                };
                let parent_style = parent.and_then(|p| styles.get(p).cloned());
                self.ctx.reads.set(NameSet::NONE);
                self.ctx.size_dep.set(false);
                // (A mark of the clock says nothing about the rules.)
                let shown = old.as_ref().is_some_and(|o| o.display != Display::None);
                let same_rules = shown && !f.force && (mark == 0 || self.tick);
                if !same_rules {
                    self.ctx.matches.get_mut().remove(&id);
                }
                self.ctx.reuse.set(same_rules);
                self.ctx.keep.set(same_rules && self.tick);
                let (mut new, mut aux) = self.ctx.style_element(
                    id,
                    styles,
                    el,
                    f.tree,
                    parent_style.as_ref(),
                    &paux,
                    visited,
                );
                let (quick, damage) = (self.ctx.quick.get(), self.ctx.moved.get());
                generated_force &= !quick;
                if let Some(old) = old.as_ref().filter(|_| new.display == Display::None)
                    && hides_later(id, old, &new, &mut motion.borrow_mut())
                {
                    (new, aux) = self.ctx.style_element(
                        id,
                        styles,
                        el,
                        f.tree,
                        parent_style.as_ref(),
                        &paux,
                        visited,
                    );
                }
                if parent.is_none() && doc.node(id).parent() == Some(NodeId::ROOT) {
                    let old = old.as_ref().map(|o| o.plain());
                    let new = new.plain();
                    if self.incremental && old.map(|o| o.font_size) != Some(new.font_size) {
                        // `rem` changed: everything may depend on it.
                        child_force = true;
                    }
                    self.ctx.root_font.set(new.font_size);
                    let lh = self.ctx.line_height_of(new);
                    if self.incremental && old.map(|o| self.ctx.line_height_of(o)) != Some(lh) {
                        // `rlh` changed: descendants may depend on it.
                        child_force = true;
                    }
                    self.ctx.root_line_height.set(lh);
                }
                if !quick
                    && !self.ctx.typed_customs.is_empty()
                    && let Some(items) = new.transitions.as_deref()
                    && old.as_ref().is_some_and(|o| o.display != Display::None)
                {
                    let before = self.store.get(&id).map(|(_, a)| a.customs.clone());
                    let before = before.unwrap_or_else(|| paux.customs.clone());
                    let ends = (&*before, &*aux.customs);
                    custom_starts(
                        id,
                        ends,
                        items,
                        self.ctx.typed_customs,
                        &mut motion.borrow_mut(),
                    );
                }
                aux_changed = self.record_aux(id, &paux, &aux, f.parent_aux, child_force);
                if svg_filter_ops(&new).next().is_some() {
                    self.svg_filters.push(id);
                }
                // Shown for the first time: transitions start from its
                // `@starting-style`.
                let appears = old.as_ref().is_none_or(|o| o.display == Display::None);
                if self.ctx.has_starting.get()
                    && appears
                    && new.display != Display::None
                    && new.transitions.is_some()
                {
                    self.ctx.starting.set(true);
                    let (before, _) = self.ctx.style_element(
                        id,
                        styles,
                        el,
                        f.tree,
                        parent_style.as_ref(),
                        &paux,
                        visited,
                    );
                    self.ctx.starting.set(false);
                    transition_starts(id.into(), &before, &new, &mut motion.borrow_mut());
                }
                let style = match old {
                    Some(o)
                        if match damage {
                            _ if Arc::ptr_eq(&o, &new) => true,
                            Some(damage) => damage == StyleDamage::None,
                            None => *o == *new,
                        } =>
                    {
                        o
                    }
                    Some(o) => {
                        motion_starts(id.into(), Some(&o), &new, &mut motion.borrow_mut());
                        let alike = damage.is_some();
                        let damage = damage.unwrap_or_else(|| classify(&o, &new));
                        self.bump(damage);
                        self.hidden |= new.display == Display::None && o.display != Display::None;
                        styles.replace(id, new.clone(), damage);
                        // A change to non-inherited properties alone
                        // (opacity/transform/`top`/colors) is not visible to
                        // the children: they inherit nothing new.
                        changed = !alike && inherited_changed(&o, &new);
                        // Container queries see its size before zooming.
                        child_force |=
                            o.zoom() != new.zoom() && new.container_type != ContainerType::Normal;
                        new
                    }
                    None => {
                        if self.incremental {
                            self.bump(StyleDamage::Relayout);
                        }
                        motion_starts(id.into(), None, &new, &mut motion.borrow_mut());
                        styles.set(id, new.clone());
                        changed = true;
                        new
                    }
                };
                // (What moves an element is not inherited.)
                let quick = quick && !changed;
                if !quick || motion.borrow().has_pseudo(id) {
                    self.update_pseudo(id, el, f.tree, &style, &aux, styles);
                }
                if !quick
                    && (self.ctx.box_rules
                        || style.appearance == Appearance::Base
                        || doc.has_flat_tree())
                {
                    let kinds = self.ctx.box_kinds(id, el, f.tree, &style, styles);
                    if !kinds.is_empty() || !doc.generated(id).is_empty() {
                        styles.want_boxes(id, kinds);
                    }
                }
                let reads = self.ctx.reads.get();
                self.set_reads(id, reads);
                if quick {
                    // (These were noted with the whole style.)
                } else if self.ctx.tree_dep.get() {
                    self.tree_deps.insert(id);
                } else if !self.tree_deps.is_empty() {
                    self.tree_deps.remove(&id);
                }
                if self.ctx.size_dep.get() {
                    self.size_deps.insert(id);
                } else if !self.size_deps.is_empty() {
                    self.size_deps.remove(&id);
                }
                self.aux.set(id, aux);
                style
            } else {
                old.expect("checked above")
            };
            let below = changed
                || child_force
                || generated_force
                || !aux_changed.is_empty()
                || dirty_below.get(id.index()).copied().unwrap_or(true);
            if (below || !self.tick) && style.display != Display::None && f.depth < MAX_DEPTH {
                children.clear();
                element_children(doc, id, &mut children);
                if !children.is_empty() {
                    let mut below = filter;
                    below.add_element(el, self.ctx.quirks);
                    path.push((id, below));
                }
                stack.extend(children.iter().rev().map(|&c| {
                    let dom_parent = doc.node(c).parent();
                    let tree = if dom_parent == Some(id) {
                        f.tree
                    } else if doc.has_shadow_roots()
                        && dom_parent.is_some_and(|p| doc.is_shadow_root(p))
                    {
                        dom_parent
                    } else {
                        // Assigned to a slot: in its host's tree.
                        doc.containing_shadow_root(c)
                    };
                    Frame {
                        id: c,
                        depth: f.depth + 1,
                        parent: Some(id),
                        tree,
                        parent_changed: changed,
                        parent_aux: aux_changed,
                        force: child_force || generated_force && doc.is_generated(c),
                        visited,
                    }
                }));
            }
        }
        if let Some((id, mark, vars)) = first.filter(|_| styled > 8) {
            lumen_common::tally::add(counted, styled, || {
                let el = doc.element(id);
                let name = el.map_or("", |e| &*e.name);
                let class = el.and_then(|e| e.attr("class")).unwrap_or("");
                format!("elements styled from {name}.{class} (mark {mark}, variables {vars})")
            });
        }
    }

    /// The styled elements with a mark and none above them, in tree order:
    /// where a tick, which changes nothing else, begins.
    fn outermost_marked(&self, styles: &StyleMap, dirty_below: &[bool]) -> Vec<Frame> {
        let doc = self.ctx.doc;
        let marks = self.marks.as_deref().unwrap_or_default();
        let marked = |id: NodeId| marks.get(id.index()).is_some_and(|&m| m != 0);
        let mut out = Vec::new();
        for (i, _) in marks.iter().enumerate().filter(|(_, m)| **m != 0) {
            let id = NodeId::from_index(i);
            if doc.element(id).is_none() || styles.get(id).is_none() {
                continue;
            }
            let (mut depth, mut visited, mut inside) = (0, false, false);
            let mut above = parent_element(doc, id);
            while let Some(a) = above {
                depth += 1;
                inside |= marked(a);
                visited |= doc.element(a).is_some_and(is_visited_link);
                above = parent_element(doc, a);
            }
            if inside {
                continue;
            }
            out.push(Frame {
                id,
                depth,
                parent: parent_element(doc, id),
                tree: doc.containing_shadow_root(id),
                parent_changed: false,
                parent_aux: NameSet::NONE,
                force: false,
                visited,
            });
        }
        debug_assert!(out.is_empty() || !dirty_below.is_empty());
        out
    }

    /// Record `id`'s recomputed aux data (its parent's is `paux`) in the
    /// store; returns what of it its children see changed (`parent`: what it
    /// saw changed itself; `forced`: they are all styled anew anyway).
    fn record_aux(
        &mut self,
        id: NodeId,
        paux: &Aux,
        aux: &Aux,
        parent: NameSet,
        forced: bool,
    ) -> NameSet {
        let own = !Arc::ptr_eq(&aux.customs, &paux.customs) || aux.grid.is_some();
        if own
            && let Some((_, old)) = self.store.get_mut(&id)
            && Arc::ptr_eq(&old.customs, &aux.customs)
            && old.grid == aux.grid
        {
            return NameSet::NONE;
        }
        let new = own.then(|| aux_fingerprint(aux.customs.fingerprint(), aux.grid.as_deref()));
        let old = match new {
            Some(fp) => self.store.insert(id, (fp, aux.clone())),
            None => self.store.remove(&id),
        };
        // (No names of its own then: the parent's custom properties.)
        let grid = |a: &Aux| {
            if a.grid.is_some() {
                NameSet::GRID
            } else {
                NameSet::NONE
            }
        };
        let known = &mut self.shared_differ;
        match (&old, new) {
            _ if forced => NameSet::ALL,
            (Some((o, _)), Some(n)) if *o == n => NameSet::NONE,
            (Some((_, old)), _) => {
                old.customs.differing(&aux.customs, known) | grid(old) | grid(aux)
            }
            (None, Some(_)) => parent | paux.customs.differing(&aux.customs, known) | grid(aux),
            (None, None) => parent,
        }
    }

    /// Aux data of `id` when this pass did not style it: its own from the
    /// store, else its parent's custom properties and no grid names.
    fn aux_of(&mut self, id: NodeId) -> Aux {
        if let Some(a) = self.aux.get(id) {
            return a.clone();
        }
        if self.store.is_empty() {
            return self.ctx.empty.clone();
        }
        let aux = match self.store.get(&id) {
            Some((_, a)) => a.clone(),
            None => Aux {
                customs: match parent_element(self.ctx.doc, id) {
                    Some(p) => self.aux_of(p).customs,
                    None => self.ctx.empty.customs.clone(),
                },
                grid: None,
            },
        };
        self.aux.set(id, aux.clone());
        aux
    }

    fn update_pseudo(
        &mut self,
        id: NodeId,
        el: &'a ElementData,
        tree: Option<NodeId>,
        style: &Arc<ComputedStyle>,
        aux: &Aux,
        styles: &mut StyleMap,
    ) {
        let has_rules = self.ctx.has_pseudo_rules;
        if !has_rules && !styles.has_pseudo_styles() {
            return;
        }
        let new: Vec<(PseudoElement, Arc<ComputedStyle>)> =
            if has_rules && style.display != Display::None {
                self.ctx.pseudo_styles(id, styles, el, tree, style, aux)
            } else {
                Vec::new()
            };
        let old: Vec<(PseudoElement, Arc<ComputedStyle>)> = if styles.has_pseudo_styles() {
            PSEUDOS
                .iter()
                .chain(styles.highlights())
                .filter_map(|&k| styles.pseudo(id, k).map(|s| (k, s.clone())))
                .collect()
        } else {
            Vec::new()
        };
        self.pseudo_motion(id, el, tree, (style, aux), (&old, &new), styles);
        let same = old.len() == new.len()
            && old
                .iter()
                .zip(&new)
                .all(|((k1, a), (k2, b))| {
                    let moved = || self.ctx.pseudos_moved.borrow().iter().any(|(k, _)| k == k1);
                    k1 == k2 && (Arc::ptr_eq(a, b) || !moved() && **a == **b)
                });
        if same {
            return;
        }
        if old.len() == new.len() && old.iter().zip(&new).all(|((a, _), (b, _))| a == b) {
            for ((k, o), (_, s)) in old.into_iter().zip(new) {
                if !Arc::ptr_eq(&o, &s) {
                    let moved = (self.ctx.pseudos_moved.borrow().iter())
                        .find(|(m, _)| *m == k)
                        .map(|m| m.1);
                    let damage = moved.unwrap_or_else(|| classify(&o, &s));
                    self.bump(damage);
                    styles.replace_pseudo(id, k, s, damage);
                }
            }
            return;
        }
        self.bump(StyleDamage::Relayout);
        if !old.is_empty() {
            styles.remove_pseudo(id);
        }
        for (k, s) in new {
            styles.set_pseudo(id, k, s);
        }
    }
}

/// Whether `v` is the value a transition goes to. (An element's `display`
/// may be blockified by now.)
fn same_end(v: &MotionValue, end: &MotionValue) -> bool {
    let shown = |v: &MotionValue| match v {
        MotionValue::Display(d) => Some(*d != Display::None),
        _ => None,
    };
    v == end || shown(v).is_some_and(|s| shown(end) == Some(s))
}

/// The declaration of the unmodelled property `i` that wins the cascade:
/// important ones by reversed origin, then the normal ones.
fn other_winner<'m>(matched: &[Matched<'m>], i: u8) -> Option<&'m OtherDecl> {
    let sets = |d: &&OtherDecl| match d.target {
        OtherTarget::One(k) => k == i,
        OtherTarget::ResetBy("all") => true,
        OtherTarget::ResetBy(s) => crate::other::reset_by(s).contains(&i),
    };
    (0..3)
        .find_map(|origin| {
            important_order(matched, origin)
                .into_iter()
                .rev()
                .find_map(|m| {
                    let mut list = m.block.others.iter().rev().filter(|d| d.important);
                    list.find(sets)
                })
        })
        .or_else(|| {
            matched.iter().rev().find_map(|m| {
                let mut list = m.block.others.iter().rev().filter(|d| !d.important);
                list.find(sets)
            })
        })
}

impl<'a> Traversal<'a> {
    /// The animations and transitions that start or end on the
    /// pseudo-elements of `id` as their styles go from `old` to `new`.
    fn pseudo_motion(
        &mut self,
        id: NodeId,
        el: &'a ElementData,
        tree: Option<NodeId>,
        (style, aux): (&Arc<ComputedStyle>, &Aux),
        (old, new): (&[PseudoStyle], &[PseudoStyle]),
        styles: &StyleMap,
    ) {
        let cell = self.ctx.motion;
        for (k, _) in old {
            if new.iter().all(|(n, _)| n != k) && !cell.borrow().is_empty() {
                let pseudo = Some(*k);
                cell.borrow_mut().cancel(Subject { node: id, pseudo });
            }
        }
        let mut first: Option<Vec<PseudoStyle>> = None;
        for (k, s) in new {
            let subject = Subject {
                node: id,
                pseudo: Some(*k),
            };
            if k.selector().is_none()
                || (s.animations.is_none()
                    && s.transitions.is_none()
                    && !cell.borrow().has(subject))
            {
                continue;
            }
            let before = old.iter().find(|(o, _)| o == k).map(|(_, s)| &**s);
            motion_starts(subject, before, s, &mut cell.borrow_mut());
            let appears = before.is_none_or(|b| b.display == Display::None);
            if appears && s.transitions.is_some() && self.ctx.has_starting.get() {
                let first = first.get_or_insert_with(|| {
                    self.ctx.starting.set(true);
                    let of = self.ctx.pseudo_styles(id, styles, el, tree, style, aux);
                    self.ctx.starting.set(false);
                    of
                });
                if let Some((_, from)) = first.iter().find(|(o, _)| o == k) {
                    transition_starts(subject, from, s, &mut cell.borrow_mut());
                }
            }
        }
    }
}

type PseudoStyle = (PseudoElement, Arc<ComputedStyle>);

/// Whether a child's computed style can differ because `old` and `new`
/// (its parent's styles) differ: some inherited property changed, or one of
/// the parent's properties that feeds a child's computation
/// (`display` blockifies floats, text decorations pass down to children
/// that inherit them) changed. `false` keeps the children's styles: a
/// repaint-only change (opacity, transform, `top`, colors) stops here.
fn inherited_changed(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    if old == new {
        return false;
    }
    if old.zoom() != new.zoom() {
        return true;
    }
    // (Children inherit what was not zoomed.)
    let (old, new) = (old.plain(), new.plain());
    // `new` with every non-inherited property (except the ones children
    // read) taken from `old`: unequal only when an inherited one differs.
    let mut t = new.clone();
    for &p in ALL_PROPS {
        if p.inherited()
            || matches!(
                p,
                Prop::Display
                    | Prop::TextDecorationLine
                    | Prop::TextDecorationColor
                    | Prop::TextDecorationStyle
                    | Prop::TextDecorationThickness
            )
        {
            continue;
        }
        copy_prop(p, &mut t, old);
    }
    if t.texts != old.texts {
        let inherited = |s: &ComputedStyle| ComputedStyle::inherit_from(s).texts;
        if inherited(&t) != inherited(old) {
            return true;
        }
        t.texts.clone_from(&old.texts);
    }
    t != *old
}

/// Record the animations and transitions that start when `id`'s style
/// goes from `old` to `new`: animations not running before, and
/// transitions of listed properties whose value changed (none when the
/// element is or was `display: none`).
fn motion_starts(
    id: Subject,
    old: Option<&ComputedStyle>,
    new: &ComputedStyle,
    motion: &mut Motion,
) {
    if new.display == Display::None {
        motion.cancel(id);
        return;
    }
    match &new.animations {
        Some(runs) => {
            motion.retain_anims(id, |name| runs.iter().any(|r| &*r.name == name));
            let before = old.and_then(|o| o.animations.as_deref()).unwrap_or(&[]);
            for run in runs.iter() {
                let known = before.iter().any(|b| b.name == run.name);
                motion.declare_anim(id, run, known);
            }
        }
        None => motion.retain_anims(id, |_| false),
    }
    if let Some(old) = old.filter(|o| o.display != Display::None) {
        transition_starts(id, old, new, motion);
    }
}

/// The transitions that start when `id`'s style goes from `old` to `new`.
fn transition_starts(id: Subject, old: &ComputedStyle, new: &ComputedStyle, motion: &mut Motion) {
    // (That a link was visited starts none.)
    let rescaled = old.zoom() != new.zoom();
    let (old, new) = (old.told().plain(), new.told().plain());
    let Some(items) = &new.transitions else {
        return;
    };
    for &(name, changed) in TRANSITIONABLE {
        if !changed(old, new) {
            continue;
        }
        // (Other fractions of a pixel are cut off at another zoom.)
        if rescaled
            && (name.starts_with("outline-")
                || name.starts_with("border-") && name.ends_with("-width"))
        {
            continue;
        }
        let (Some(item), Some(prop)) = (transition_item(items, name), MotionProp::from_name(name))
        else {
            continue;
        };
        // The value a transition itself produced must not start another one:
        // while it runs, or in the restyle after it ends, the change is the
        // transition's, not a style change. Nor is an animation's.
        if motion.has_trans(id, prop) || motion.take_finished(id, prop) || motion.animates(id, name)
        {
            continue;
        }
        let ends = (
            computed_motion_value(old, prop),
            computed_motion_value(new, prop),
        );
        if let (Some(from), Some(to)) = ends
            && (item.discrete
                || sized(new, prop, from.clone()).interpolates_to(&sized(new, prop, to.clone())))
        {
            motion.start_trans(id, (name, prop), item, from, to);
        }
    }
    let (a, b) = (
        old.texts.as_deref().unwrap_or_default(),
        new.texts.as_deref().unwrap_or_default(),
    );
    if a == b {
        return;
    }
    let mut names: Vec<&'static str> = (a.iter().filter(|t| !b.contains(t)))
        .chain(b.iter().filter(|t| !a.contains(t)))
        .map(|t| t.name)
        .collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        let timing = name.starts_with("transition-") || name.starts_with("animation-");
        let Some(item) = transition_item(items, name).filter(|_| !timing) else {
            continue;
        };
        if crate::other::find(name).is_none() {
            continue;
        }
        let prop = MotionProp::Text(name);
        if motion.has_trans(id, prop) || motion.take_finished(id, prop) || motion.animates(id, name)
        {
            continue;
        }
        let value = |s: &ComputedStyle| MotionValue::Text(name, s.property_text(name).cloned());
        let (from, to) = (value(old), value(new));
        if item.discrete || from.interpolates_to(&to) {
            motion.start_trans(id, (name, prop), item, from, to);
        }
    }
}

/// The transitions of registered custom properties that start when the
/// element's go from `old` to `new` (computed values).
fn custom_starts(
    id: NodeId,
    (old, new): (&CustomMap, &CustomMap),
    items: &[TransitionItem],
    typed: &[&crate::sheet::PropertyRule],
    motion: &mut Motion,
) {
    for p in typed {
        let (Some(a), Some(b)) = (old.get(&p.name), new.get(&p.name)) else {
            continue;
        };
        if a == b {
            continue;
        }
        let Some(item) = transition_item(items, &p.name) else {
            continue;
        };
        if crate::mix::mix_numbers(a, b, 0.5.into()).is_none() && !item.discrete {
            continue;
        }
        let name = custom_name(&p.name);
        let (id, prop) = (Subject::from(id), MotionProp::Custom(name));
        if motion.has_trans(id, prop) || motion.take_finished(id, prop) {
            continue;
        }
        let value = |v: &Arc<str>| MotionValue::Text(name, Some(v.clone()));
        motion.start_trans(id, (name, prop), item, value(a), value(b));
    }
}

/// What `block` sets the unmodelled property `i` to.
fn other_value(block: &DeclBlock, i: u8) -> Option<&OtherValue> {
    let mut list = block.others.iter().rev();
    Some(&list.find(|d| d.target == OtherTarget::One(i))?.value)
}

/// What `block` sets the custom property `name` to, if that is fixed.
fn custom_tokens<'b>(block: &'b DeclBlock, name: &str) -> Option<&'b Arc<str>> {
    let d = block.customs.iter().rev().find(|d| *d.name == *name)?;
    match &d.value {
        CustomValue::Tokens(t) if !t.contains("var(") => Some(t),
        _ => None,
    }
}

/// `name`, kept for good: a page registers a handful of them.
fn custom_name(name: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    match names.iter().find(|n| **n == name) {
        Some(n) => n,
        None => {
            let n: &'static str = Box::leak(name.into());
            names.push(n);
            n
        }
    }
}

/// The transition that keeps an element shown that `display: none` hides
/// (`transition-behavior: allow-discrete`).
fn hides_later(id: NodeId, old: &ComputedStyle, new: &ComputedStyle, motion: &mut Motion) -> bool {
    if old.display == Display::None || new.display != Display::None {
        return false;
    }
    let items = new.transitions.as_deref().unwrap_or(&[]);
    let Some(item) = transition_item(items, "display").filter(|t| t.discrete) else {
        return false;
    };
    let id = Subject::from(id);
    if item.duration.max(0.0) + item.delay <= 0.0
        || motion.has_trans(id, MotionProp::Display)
        || motion.take_finished(id, MotionProp::Display)
    {
        return false;
    }
    let prop = ("display", MotionProp::Display);
    let ends = [old, new].map(|s| MotionValue::Display(s.display));
    let [from, to] = ends;
    motion.start_trans(id, prop, item, from, to);
    true
}

/// `v` of `prop` as an animation uses it: with `interpolate-size:
/// allow-keywords` an automatic size is a size.
fn sized(style: &ComputedStyle, prop: MotionProp, v: MotionValue) -> MotionValue {
    use MotionProp as P;
    let MotionValue::LengthAuto(l) = v else {
        return v;
    };
    let size = match prop {
        P::Width | P::Height | P::MinWidth | P::MinHeight => true,
        // (`none`.)
        P::MaxWidth | P::MaxHeight => !l.is_auto(),
        _ => false,
    };
    match l.basis().filter(|_| size) {
        Some((basis, c))
            if style
                .property_text("interpolate-size")
                .is_some_and(|t| &**t == "allow-keywords") =>
        {
            MotionValue::LengthAuto(LengthPercentageAuto::Size(basis, c))
        }
        _ => v,
    }
}

/// The item that applies to property `name`: the last one naming it (or
/// `all`).
fn transition_item<'t>(items: &'t [TransitionItem], name: &str) -> Option<&'t TransitionItem> {
    let border = |end: &str| name.starts_with("border-") && name.ends_with(end);
    items.iter().rev().find(|t| {
        &*t.property == name
            || name
                .strip_prefix(&*t.property)
                .is_some_and(|rest| rest.starts_with('-'))
            || match &*t.property {
                "all" => true,
                // The individual transform properties compose into
                // `transform`.
                "translate" | "scale" | "rotate" => name == "transform",
                "border-color" => border("-color"),
                "border-width" => border("-width"),
                "border-radius" => border("-radius"),
                "gap" => matches!(name, "row-gap" | "column-gap"),
                "flex" => matches!(name, "flex-grow" | "flex-shrink" | "flex-basis"),
                "font" => matches!(name, "font-size" | "line-height"),
                "inset" => matches!(name, "top" | "right" | "bottom" | "left"),
                "inline-size" => name == "width",
                "block-size" => name == "height",
                _ => false,
            }
    })
}

/// Item `i` of a comma-separated list, repeating as the spec requires;
/// `default` when the property is unset.
fn nth<'x>(list: Option<&'x [Box<str>]>, i: usize, default: &'x str) -> &'x str {
    match list {
        Some(l) if !l.is_empty() => &l[i % l.len()],
        _ => default,
    }
}

/// The interpolable property a keyframe longhand drives.
fn motion_prop_for(prop: Prop) -> Option<MotionProp> {
    Some(match prop {
        Prop::Opacity => MotionProp::Opacity,
        Prop::Visibility => MotionProp::Visibility,
        Prop::Transform => MotionProp::Transform,
        Prop::Translate => MotionProp::Translate,
        Prop::Rotate => MotionProp::Rotate,
        Prop::Scale => MotionProp::Scale,
        Prop::Color => MotionProp::Color,
        Prop::BackgroundColor => MotionProp::BackgroundColor,
        Prop::BorderTopColor => MotionProp::BorderTopColor,
        Prop::BorderRightColor => MotionProp::BorderRightColor,
        Prop::BorderBottomColor => MotionProp::BorderBottomColor,
        Prop::BorderLeftColor => MotionProp::BorderLeftColor,
        Prop::Width => MotionProp::Width,
        Prop::Height => MotionProp::Height,
        Prop::MaxWidth => MotionProp::MaxWidth,
        Prop::MaxHeight => MotionProp::MaxHeight,
        Prop::Top => MotionProp::Top,
        Prop::Right => MotionProp::Right,
        Prop::Bottom => MotionProp::Bottom,
        Prop::Left => MotionProp::Left,
        Prop::MarginTop => MotionProp::MarginTop,
        Prop::MarginRight => MotionProp::MarginRight,
        Prop::MarginBottom => MotionProp::MarginBottom,
        Prop::MarginLeft => MotionProp::MarginLeft,
        Prop::PaddingTop => MotionProp::PaddingTop,
        Prop::PaddingRight => MotionProp::PaddingRight,
        Prop::PaddingBottom => MotionProp::PaddingBottom,
        Prop::PaddingLeft => MotionProp::PaddingLeft,
        _ => return None,
    })
}

/// The computed value of `prop` in `style`, for transitions and implicit
/// keyframes.
fn computed_motion_value(style: &ComputedStyle, prop: MotionProp) -> Option<MotionValue> {
    let color = |c: Color, slot: ColorSlot| MotionValue::Color(c, style.color_origin(slot));
    Some(match prop {
        MotionProp::Opacity => MotionValue::Opacity(style.opacity),
        MotionProp::Visibility => MotionValue::Visibility(style.visibility),
        MotionProp::Transform => MotionValue::Transform(transform_ops_from_style(style)),
        // (Only known composed; [`Builder::own_motion_value`].)
        MotionProp::Translate | MotionProp::Rotate | MotionProp::Scale => return None,
        MotionProp::Color => color(style.color, ColorSlot::Color),
        MotionProp::BackgroundColor => color(style.background_color, ColorSlot::BackgroundColor),
        MotionProp::BorderTopColor => color(style.border_color.top, ColorSlot::BorderTop),
        MotionProp::BorderRightColor => color(style.border_color.right, ColorSlot::BorderRight),
        MotionProp::BorderBottomColor => color(style.border_color.bottom, ColorSlot::BorderBottom),
        MotionProp::BorderLeftColor => color(style.border_color.left, ColorSlot::BorderLeft),
        MotionProp::Width => MotionValue::LengthAuto(style.width),
        MotionProp::Height => MotionValue::LengthAuto(style.height),
        MotionProp::Top => MotionValue::LengthAuto(style.inset.top),
        MotionProp::Right => MotionValue::LengthAuto(style.inset.right),
        MotionProp::Bottom => MotionValue::LengthAuto(style.inset.bottom),
        MotionProp::Left => MotionValue::LengthAuto(style.inset.left),
        MotionProp::MarginTop => MotionValue::LengthAuto(style.margin.top),
        MotionProp::MarginRight => MotionValue::LengthAuto(style.margin.right),
        MotionProp::MarginBottom => MotionValue::LengthAuto(style.margin.bottom),
        MotionProp::MarginLeft => MotionValue::LengthAuto(style.margin.left),
        MotionProp::PaddingTop => MotionValue::Length(style.padding.top),
        MotionProp::PaddingRight => MotionValue::Length(style.padding.right),
        MotionProp::PaddingBottom => MotionValue::Length(style.padding.bottom),
        MotionProp::PaddingLeft => MotionValue::Length(style.padding.left),
        MotionProp::MaxWidth => MotionValue::LengthAuto(style.max_width),
        MotionProp::MaxHeight => MotionValue::LengthAuto(style.max_height),
        MotionProp::MinWidth => MotionValue::LengthAuto(style.min_width),
        MotionProp::MinHeight => MotionValue::LengthAuto(style.min_height),
        MotionProp::BorderWidth(i) => {
            let w = &style.border_width;
            MotionValue::Number([w.top, w.right, w.bottom, w.left][usize::from(i)])
        }
        MotionProp::Radius(i) => {
            let r = style.border_radius[usize::from(i)];
            MotionValue::Pair(r.x, r.y)
        }
        MotionProp::BoxShadow => MotionValue::Shadows(style.box_shadow.clone()),
        MotionProp::Filter => MotionValue::Filters(style.filter.clone()),
        MotionProp::BackdropFilter => MotionValue::Filters(style.backdrop_filter.clone()),
        MotionProp::FontSize => MotionValue::Number(style.font_size),
        MotionProp::LetterSpacing => MotionValue::Number(style.letter_spacing),
        MotionProp::FlexGrow => MotionValue::Number(style.flex_grow),
        MotionProp::RowGap => MotionValue::Length(style.row_gap),
        MotionProp::ColumnGap => MotionValue::Length(style.column_gap),
        MotionProp::Fill | MotionProp::Stroke => {
            let paint = if prop == MotionProp::Fill {
                style.fill
            } else {
                style.stroke
            };
            let c = match paint {
                SvgPaint::Color(c) => c,
                SvgPaint::CurrentColor => style.color,
                SvgPaint::None | SvgPaint::Url => return None,
            };
            MotionValue::Color(c, None)
        }
        MotionProp::StrokeWidth => MotionValue::Number(style.stroke_width.unwrap_or(1.0)),
        MotionProp::Display => MotionValue::Display(style.display),
        MotionProp::LineHeight => MotionValue::LineHeight(style.line_height),
        MotionProp::WordSpacing => MotionValue::Number(style.word_spacing),
        MotionProp::TextIndent => MotionValue::Length(style.text_indent),
        MotionProp::TextShadow => MotionValue::Shadows(style.text_shadow.clone()),
        MotionProp::TextDecorationColor => {
            color(style.text_decoration_color, ColorSlot::TextDecorationColor)
        }
        MotionProp::OutlineColor => color(style.outline_color, ColorSlot::OutlineColor),
        MotionProp::OutlineWidth => MotionValue::Number(style.outline_width),
        MotionProp::OutlineOffset => MotionValue::Number(style.outline_offset),
        MotionProp::ObjectPosition => {
            MotionValue::Pair(style.object_position.0, style.object_position.1)
        }
        MotionProp::FlexShrink => MotionValue::Number(style.flex_shrink),
        MotionProp::FlexBasis => MotionValue::LengthAuto(style.flex_basis),
        MotionProp::ZIndex => MotionValue::Number(style.z_index? as f32),
        MotionProp::Order => MotionValue::Number(style.order as f32),
        MotionProp::Text(name) => MotionValue::Text(name, style.property_text(name).cloned()),
        // (`Ctx::motion_customs`.)
        MotionProp::Custom(_) => return None,
    })
}

/// A computed style's transform as an interpolable function list: the
/// painted list when it rotates/skews, else the axis scale + translation.
fn transform_ops_from_style(style: &ComputedStyle) -> Vec<MOp> {
    if let Some(ops) = &style.transform_matrix {
        return ops
            .iter()
            .map(|op| match op {
                TransformOp::Translate(x, y) => {
                    MOp::Translate(crate::motion::lp_to_lin(*x), crate::motion::lp_to_lin(*y))
                }
                TransformOp::Scale(a, b) => MOp::Scale(*a, *b),
                TransformOp::Linear(m) => linear_op(*m),
                TransformOp::TranslateZ(z) => MOp::TranslateZ(*z),
                TransformOp::ScaleZ(s) => MOp::ScaleZ(*s),
                TransformOp::RotateAxis(axis, deg) => MOp::RotateAxis(*axis, *deg),
                TransformOp::Perspective(k) => MOp::Perspective(*k),
                TransformOp::Matrix3d(m) => MOp::Matrix3d(**m),
            })
            .collect();
    }
    let mut out = Vec::new();
    if let Some(t) = &style.transform {
        if t.scale_x != 1.0 || t.scale_y != 1.0 {
            out.push(MOp::Scale(t.scale_x, t.scale_y));
        }
        if !lp_is_zero(t.translate_x) || !lp_is_zero(t.translate_y) {
            // The axis transform's translation is already scaled; the
            // function list keeps it before the scale.
            let (sx, sy) = (t.scale_x, t.scale_y);
            let x = if sx != 0.0 {
                lp_scale(t.translate_x, 1.0 / sx)
            } else {
                t.translate_x
            };
            let y = if sy != 0.0 {
                lp_scale(t.translate_y, 1.0 / sy)
            } else {
                t.translate_y
            };
            out.push(MOp::Translate(
                crate::motion::lp_to_lin(x),
                crate::motion::lp_to_lin(y),
            ));
        }
    }
    out
}

/// The slot of a sizing property in `Flags::stretch`.
fn stretch_slot(prop: Prop) -> usize {
    [
        Prop::Width,
        Prop::Height,
        Prop::MinWidth,
        Prop::MinHeight,
        Prop::MaxWidth,
        Prop::MaxHeight,
    ]
    .iter()
    .position(|p| *p == prop)
    .unwrap_or(0)
}

/// `stretch` for the sizing property in slot `k`: the margin box fills the
/// containing block (percentage margins and paddings count as zero).
fn stretch_size(s: &mut ComputedStyle, k: usize, zoom: f32) {
    let horizontal = k.is_multiple_of(2);
    let margin = |m: LengthPercentageAuto| match m {
        LengthPercentageAuto::Px(v) => v,
        _ => 0.0,
    };
    let padding = |p: LengthPercentage| match p {
        LengthPercentage::Px(v) => v,
        _ => 0.0,
    };
    let (m, p, b) = (&s.margin, &s.padding, s.border_width.map(|w| w / zoom));
    let mut around = if horizontal {
        margin(m.left) + margin(m.right)
    } else {
        margin(m.top) + margin(m.bottom)
    };
    if s.box_sizing == lumen_common::style::BoxSizing::ContentBox {
        around += if horizontal {
            padding(p.left) + padding(p.right) + b.left + b.right
        } else {
            padding(p.top) + padding(p.bottom) + b.top + b.bottom
        };
    }
    let size = if around == 0.0 {
        LengthPercentageAuto::Percent(1.0)
    } else {
        LengthPercentageAuto::Calc(lumen_common::style::CalcLength::linear(-around, 1.0))
    };
    *match k {
        0 => &mut s.width,
        1 => &mut s.height,
        2 => &mut s.min_width,
        3 => &mut s.min_height,
        4 => &mut s.max_width,
        _ => &mut s.max_height,
    } = size;
}

/// A length and percentage as computed text.
fn lin_text(l: Lin) -> String {
    use crate::cssom_value::num;
    let (px, pct) = (num(f64::from(l.px)), num(f64::from(l.pct * 100.0)));
    if l.pct == 0.0 {
        format!("{px}px")
    } else if l.px == 0.0 {
        format!("{pct}%")
    } else if l.px < 0.0 {
        format!("calc({pct}% - {}px)", num(f64::from(-l.px)))
    } else {
        format!("calc({pct}% + {px}px)")
    }
}

/// The linear part of a 2D rotation by `deg` (quarter turns exact, as
/// Chrome serializes them).
pub(crate) fn rotation_matrix(deg: f32) -> [f32; 4] {
    let (sin, cos) = if deg % 90.0 == 0.0 {
        match ((deg / 90.0) as i64).rem_euclid(4) {
            0 => (0.0, 1.0),
            1 => (1.0, 0.0),
            2 => (0.0, -1.0),
            _ => (-1.0, 0.0),
        }
    } else {
        deg.to_radians().sin_cos()
    };
    [cos, sin, -sin, cos]
}

/// Classify a computed linear part as a pure rotation (kept as an angle,
/// so interpolating `rotate(0)` → `rotate(360deg)` turns) or a general
/// matrix.
fn linear_op(m: [f32; 4]) -> MOp {
    let [a, b, c, d] = m;
    let rotation =
        (a - d).abs() < 1e-5 && (b + c).abs() < 1e-5 && (a * a + b * b - 1.0).abs() < 1e-3;
    if rotation {
        MOp::Rotate(b.atan2(a).to_degrees())
    } else {
        MOp::Linear(m)
    }
}

fn lp_is_zero(l: LengthPercentage) -> bool {
    match l {
        LengthPercentage::Px(v) => v == 0.0,
        LengthPercentage::Percent(p) => p == 0.0,
        LengthPercentage::Calc(c) => c.px == 0.0 && c.percent == 0.0,
    }
}

fn lp_scale(l: LengthPercentage, k: f32) -> LengthPercentage {
    match l {
        LengthPercentage::Px(v) => LengthPercentage::Px(v * k),
        LengthPercentage::Percent(p) => LengthPercentage::Percent(p * k),
        LengthPercentage::Calc(c) => LengthPercentage::Calc(c.scale(k, k)),
    }
}

/// The engine's running animations.
fn motion_of(styles: &mut StyleMap) -> Option<&mut Motion> {
    let cache = styles.engine_data().as_mut()?.downcast_mut::<DocCache>()?;
    cache.motion.now = motion_now();
    Some(&mut cache.motion)
}

/// See [`StyleEngine::set_animation`].
///
/// [`StyleEngine::set_animation`]: lumen_common::style::StyleEngine
pub(crate) fn set_animation(
    styles: &mut StyleMap,
    base: &Url,
    a: lumen_common::style::ScriptAnimation,
) {
    let Some(motion) = motion_of(styles) else {
        return;
    };
    let frames = a.frames.map(|frames| {
        frames
            .into_iter()
            .map(|f| {
                let mut block = parse_declaration_list(&f.css, Some(base), false);
                block.decls.retain(|d| {
                    !d.important && !crate::keyframes::ANIMATION_LONGHANDS.contains(&d.prop)
                });
                Keyframe {
                    offset: f.offset,
                    block: Arc::new(block),
                    easing: Some(f.easing),
                    add: f.add,
                }
            })
            .collect()
    });
    let clock = (a.time, a.rate);
    let subject = Subject {
        node: a.node,
        pseudo: a.pseudo,
    };
    motion.set_scripted(subject, a.id, frames, &a.run, a.iteration_start, clock);
}

/// See [`StyleEngine::remove_animation`].
///
/// [`StyleEngine::remove_animation`]: lumen_common::style::StyleEngine
pub(crate) fn remove_animation(
    styles: &mut StyleMap,
    node: NodeId,
    pseudo: Option<PseudoElement>,
    id: u32,
) {
    if let Some(motion) = motion_of(styles) {
        motion.remove_scripted(Subject { node, pseudo }, id);
    }
}

/// See [`StyleEngine::control_motion`].
///
/// [`StyleEngine::control_motion`]: lumen_common::style::StyleEngine
pub(crate) fn control_motion(
    styles: &mut StyleMap,
    (node, pseudo): (NodeId, Option<PseudoElement>),
    name: &str,
    transition: bool,
    control: lumen_common::style::MotionControl,
) {
    let events = motion_of(styles).map(|motion| {
        motion.control(Subject { node, pseudo }, name, transition, control);
        motion.take_events()
    });
    styles.extend_motion(events.unwrap_or_default());
}

/// The elements with running CSS animations/transitions.
pub(crate) fn motion_targets(styles: &StyleMap) -> Vec<MotionTarget> {
    styles
        .engine_data_ref()
        .and_then(|d| d.downcast_ref::<DocCache>())
        .map_or_else(Vec::new, |c| c.motion.targets())
}

/// The running animations that scrolling drives.
pub(crate) fn driven_animations(styles: &StyleMap) -> Vec<DrivenAnimation> {
    let cache = styles
        .engine_data_ref()
        .and_then(|d| d.downcast_ref::<DocCache>());
    let mut out: Vec<DrivenAnimation> = Vec::new();
    for (&node, runs) in cache.iter().flat_map(|c| &c.motion.anims) {
        out.extend(runs.iter().filter_map(|a| {
            Some(DrivenAnimation {
                node: node.node,
                pseudo: node.pseudo,
                name: a.name.clone(),
                drive: a.drive.clone()?,
            })
        }));
    }
    out
}

/// Set how far they are ([`StyleEngine::set_animation_positions`]).
///
/// [`StyleEngine::set_animation_positions`]: lumen_common::style::StyleEngine
pub(crate) fn set_animation_positions(
    styles: &mut StyleMap,
    animations: &[DrivenAnimation],
    positions: &[Option<f32>],
) -> Vec<NodeId> {
    let cache = styles
        .engine_data()
        .as_mut()
        .and_then(|d| d.downcast_mut::<DocCache>());
    let Some(cache) = cache else {
        return Vec::new();
    };
    let mut changed = Vec::new();
    for (d, &position) in animations.iter().zip(positions) {
        let subject = Subject {
            node: d.node,
            pseudo: d.pseudo,
        };
        let runs = cache.motion.anims.get_mut(&subject).into_iter().flatten();
        for a in runs.filter(|a| a.name == d.name && a.position != position) {
            // (A paused one stays where it is.)
            if a.paused.is_some() && a.position.is_some() {
                continue;
            }
            let before = a.progress_at(0.0);
            a.position = position;
            if a.progress_at(0.0) != before {
                changed.push(d.node);
            }
        }
    }
    changed.sort_unstable();
    changed.dedup();
    changed
}

/// Animatable longhands whose change starts a transition, with their
/// change test (shorthand items such as `margin` match by prefix).
type Changed = fn(&ComputedStyle, &ComputedStyle) -> bool;
const TRANSITIONABLE: &[(&str, Changed)] = &[
    ("opacity", |a, b| a.opacity != b.opacity),
    ("transform", |a, b| {
        a.transform != b.transform || a.transform_matrix != b.transform_matrix
    }),
    ("color", |a, b| a.color != b.color),
    ("background-color", |a, b| {
        a.background_color != b.background_color
    }),
    ("visibility", |a, b| a.visibility != b.visibility),
    ("width", |a, b| a.width != b.width),
    ("height", |a, b| a.height != b.height),
    ("max-height", |a, b| a.max_height != b.max_height),
    ("max-width", |a, b| a.max_width != b.max_width),
    ("top", |a, b| a.inset.top != b.inset.top),
    ("right", |a, b| a.inset.right != b.inset.right),
    ("bottom", |a, b| a.inset.bottom != b.inset.bottom),
    ("left", |a, b| a.inset.left != b.inset.left),
    ("margin-top", |a, b| a.margin.top != b.margin.top),
    ("margin-right", |a, b| a.margin.right != b.margin.right),
    ("margin-bottom", |a, b| a.margin.bottom != b.margin.bottom),
    ("margin-left", |a, b| a.margin.left != b.margin.left),
    ("padding-top", |a, b| a.padding.top != b.padding.top),
    ("padding-right", |a, b| a.padding.right != b.padding.right),
    ("padding-bottom", |a, b| {
        a.padding.bottom != b.padding.bottom
    }),
    ("padding-left", |a, b| a.padding.left != b.padding.left),
    ("border-top-color", |a, b| {
        a.border_color.top != b.border_color.top
    }),
    ("border-right-color", |a, b| {
        a.border_color.right != b.border_color.right
    }),
    ("border-bottom-color", |a, b| {
        a.border_color.bottom != b.border_color.bottom
    }),
    ("border-left-color", |a, b| {
        a.border_color.left != b.border_color.left
    }),
    ("box-shadow", |a, b| a.box_shadow != b.box_shadow),
    ("filter", |a, b| a.filter != b.filter),
    ("font-size", |a, b| a.font_size != b.font_size),
    ("fill", |a, b| a.fill != b.fill),
    ("stroke", |a, b| a.stroke != b.stroke),
    ("stroke-width", |a, b| a.stroke_width != b.stroke_width),
    ("min-width", |a, b| a.min_width != b.min_width),
    ("min-height", |a, b| a.min_height != b.min_height),
    ("border-top-width", |a, b| {
        a.border_width.top != b.border_width.top
    }),
    ("border-right-width", |a, b| {
        a.border_width.right != b.border_width.right
    }),
    ("border-bottom-width", |a, b| {
        a.border_width.bottom != b.border_width.bottom
    }),
    ("border-left-width", |a, b| {
        a.border_width.left != b.border_width.left
    }),
    ("border-top-left-radius", |a, b| {
        a.border_radius[0] != b.border_radius[0]
    }),
    ("border-top-right-radius", |a, b| {
        a.border_radius[1] != b.border_radius[1]
    }),
    ("border-bottom-right-radius", |a, b| {
        a.border_radius[2] != b.border_radius[2]
    }),
    ("border-bottom-left-radius", |a, b| {
        a.border_radius[3] != b.border_radius[3]
    }),
    ("backdrop-filter", |a, b| {
        a.backdrop_filter != b.backdrop_filter
    }),
    ("letter-spacing", |a, b| {
        a.letter_spacing != b.letter_spacing
    }),
    ("flex-grow", |a, b| a.flex_grow != b.flex_grow),
    ("row-gap", |a, b| a.row_gap != b.row_gap),
    ("column-gap", |a, b| a.column_gap != b.column_gap),
    ("line-height", |a, b| a.line_height != b.line_height),
    ("word-spacing", |a, b| a.word_spacing != b.word_spacing),
    ("text-indent", |a, b| a.text_indent != b.text_indent),
    ("text-shadow", |a, b| a.text_shadow != b.text_shadow),
    ("text-decoration-color", |a, b| {
        a.text_decoration_color != b.text_decoration_color
    }),
    ("outline-color", |a, b| a.outline_color != b.outline_color),
    ("outline-width", |a, b| a.outline_width != b.outline_width),
    ("outline-offset", |a, b| {
        a.outline_offset != b.outline_offset
    }),
    ("object-position", |a, b| {
        a.object_position != b.object_position
    }),
    ("flex-shrink", |a, b| a.flex_shrink != b.flex_shrink),
    ("flex-basis", |a, b| a.flex_basis != b.flex_basis),
    ("z-index", |a, b| a.z_index != b.z_index),
    ("order", |a, b| a.order != b.order),
];

/// Damage between two computed styles of one element.
/// See [`ComputedStyle::contains_fixed`].
fn contains_fixed(s: &ComputedStyle) -> bool {
    let text = |name| s.property_text(name).map_or("", |t| &**t);
    let promised = |name: &str| {
        [
            "transform",
            "translate",
            "rotate",
            "scale",
            "perspective",
            "filter",
            "backdrop-filter",
            "contain",
        ]
        .iter()
        .any(|p| name.trim().eq_ignore_ascii_case(p))
    };
    s.containment.layout
        || s.containment.paint
        || !s.filter.is_empty()
        || !s.backdrop_filter.is_empty()
        || s.space.is_some()
        || text("will-change").split(',').any(promised)
}

/// See [`Containment`]. Inline boxes contain nothing.
fn containment(s: &ComputedStyle) -> Containment {
    let text = |name| s.property_text(name).map_or("", |t| &**t);
    if matches!(s.display, Display::Inline | Display::Contents) {
        return Containment::default();
    }
    let bits = s.contain.0;
    let has = |flags: u8| bits & (flags | Contain::STRICT) != 0;
    let visibility = text("content-visibility");
    let skips = visibility == "hidden";
    let skippable = skips || visibility == "auto";
    let size = has(Contain::SIZE) || s.container_type == ContainerType::Size || skips;
    let layout = has(Contain::LAYOUT | Contain::CONTENT) || skippable;
    let paint = has(Contain::PAINT | Contain::CONTENT) || skippable;
    // `auto 300px`: the remembered size, before the first rendering 300px.
    let intrinsic = |name| {
        let length = text(name).rsplit(' ').next();
        let px = length.and_then(|l| l.strip_suffix("px"));
        px.and_then(|n| n.parse::<f32>().ok()).unwrap_or(0.0)
    };
    Containment {
        size,
        inline_size: size
            || has(Contain::INLINE_SIZE)
            || s.container_type == ContainerType::InlineSize,
        intrinsic: if size {
            (
                intrinsic("contain-intrinsic-width"),
                intrinsic("contain-intrinsic-height"),
            )
        } else {
            (0.0, 0.0)
        },
        layout,
        paint,

        skips_contents: skips,
    }
}

pub(crate) fn classify(old: &ComputedStyle, new: &ComputedStyle) -> StyleDamage {
    if old == new {
        return StyleDamage::None;
    }
    if old.zoom() != new.zoom() {
        // (Natural sizes change, too.)
        return StyleDamage::Relayout;
    }
    // Copy the paint-only properties over; if what remains is equal, only
    // painting changed.
    let mut t = new.clone();
    t.unvisited.clone_from(&old.unvisited);
    // (What it says is in the other fields as well.)
    t.zoomed.clone_from(&old.zoomed);
    t.color = old.color;
    t.background_color = old.background_color;
    t.background_image.clone_from(&old.background_image);
    t.background_layers.clone_from(&old.background_layers);
    t.background_geometry.clone_from(&old.background_geometry);
    t.background_gradients.clone_from(&old.background_gradients);
    t.box_shadow.clone_from(&old.box_shadow);
    t.container_name.clone_from(&old.container_name);
    t.mask_image.clone_from(&old.mask_image);
    t.mask_layers.clone_from(&old.mask_layers);
    t.mask_geometry.clone_from(&old.mask_geometry);
    t.border_color = old.border_color;
    t.border_style = old.border_style;
    t.visibility = old.visibility;
    t.opacity = old.opacity;
    t.cursor = old.cursor;
    t.pointer_events = old.pointer_events;
    t.user_select = old.user_select;
    t.text_decoration_line = old.text_decoration_line;
    t.text_decoration_color = old.text_decoration_color;
    t.text_decoration_style = old.text_decoration_style;
    t.text_decoration_thickness = old.text_decoration_thickness;
    t.text_underline_offset = old.text_underline_offset;
    t.text_underline_position = old.text_underline_position;
    t.text_decoration_ink = old.text_decoration_ink;
    t.decorations.clone_from(&old.decorations);
    if t.texts != old.texts {
        // The ones layout reads.
        let same = |name: &str| t.property_text(name) == old.property_text(name);
        if !LAYOUT_TEXTS.iter().all(|name| same(name)) {
            return StyleDamage::Relayout;
        }
        t.texts.clone_from(&old.texts);
    }
    t.color_scheme = old.color_scheme;
    t.accent_color = old.accent_color;
    t.caret_color = old.caret_color;
    t.text_fill_color = old.text_fill_color;
    t.text_shadow.clone_from(&old.text_shadow);
    t.background_clip = old.background_clip;
    t.filter.clone_from(&old.filter);
    t.backdrop_filter.clone_from(&old.backdrop_filter);
    t.clip_path.clone_from(&old.clip_path);
    t.clip = old.clip;
    t.mix_blend_mode = old.mix_blend_mode;
    t.backface_hidden = old.backface_hidden;
    if t.space.is_some() == old.space.is_some() {
        t.space.clone_from(&old.space);
    }
    t.isolate = old.isolate;
    t.animations.clone_from(&old.animations);
    t.transitions.clone_from(&old.transitions);
    t.outline_width = old.outline_width;
    t.outline_style = old.outline_style;
    t.outline_color = old.outline_color;
    t.outline_offset = old.outline_offset;
    t.native_frame = old.native_frame;
    if t == *old {
        return StyleDamage::Repaint;
    }
    // Another transform value moves painted boxes; `none` or not decides
    // about containing blocks, which layout places boxes against.
    if t.transform.is_some() == old.transform.is_some() {
        t.transform = old.transform;
        t.transform_matrix.clone_from(&old.transform_matrix);
        t.transform_origin = old.transform_origin;
        if t == *old {
            return StyleDamage::Transform;
        }
    }
    StyleDamage::Relayout
}

/// Whether a pseudo-element with the rules `matched` may take a value of
/// [`moves_only`] from its element.
fn inherits_moves(matched: &[Matched<'_>]) -> bool {
    matched.iter().flat_map(|m| m.block.decls.iter()).any(|d| {
        motion_prop_for(d.prop).is_some_and(moves_only)
            && match &d.value {
                Value::Wide(w) => !matches!(w, Wide::Initial),
                Value::Unparsed(u) => ["inherit", "unset", "revert"]
                    .iter()
                    .any(|w| u.text.to_ascii_lowercase().contains(w)),
                _ => false,
            }
    })
}

/// [`classify`] for two styles that differ in nothing but [`moves_only`].
fn moved(old: &ComputedStyle, new: &ComputedStyle) -> StyleDamage {
    let damage = if old.transform.is_some() != new.transform.is_some()
        || old.space.is_some() != new.space.is_some()
    {
        classify(old, new)
    } else if old.transform != new.transform || old.transform_matrix != new.transform_matrix {
        StyleDamage::Transform
    } else if old.opacity != new.opacity || old.space != new.space || old.isolate != new.isolate {
        StyleDamage::Repaint
    } else {
        StyleDamage::None
    };
    debug_assert_eq!(damage, classify(old, new));
    debug_assert!(!inherited_changed(old, new));
    damage
}

/// Unmodelled properties ([`crate::other`]) that layout reads.
const LAYOUT_TEXTS: [&str; 6] = [
    "anchor-scope",
    "field-sizing",
    "initial-letter",
    "object-view-box",
    "overlay",
    "position-visibility",
];

struct Ctx<'a> {
    doc: &'a Document,
    rules: &'a Rules<'a>,
    /// The document's rule index (UA, user and author sheets).
    index: &'a RuleIndex,
    /// Shadow-tree sheet groups, their rules' offsets in `rules`, and each
    /// shadow root's group.
    groups: &'a [ScopeGroup],
    offsets: &'a [u32],
    scopes: &'a HashMap<NodeId, usize>,
    /// Some index has pseudo-element selectors.
    has_pseudo_rules: bool,
    /// An author's rule is for a pseudo-element that comes and goes with
    /// its element's style.
    box_rules: bool,
    mctx: &'a MatchCtx<'a>,
    vctx: &'a MatchCtx<'a>,
    base: &'a Url,
    media: &'a MediaContext,
    text: &'a dyn TextSystem,
    quirks: bool,
    has_link_deps: bool,
    root_font: Cell<f32>,
    /// Used `line-height` of the root element in px (for `rlh`).
    root_line_height: Cell<f32>,
    /// (And whether they depend on the size of a container.)
    cache: HashMap<ShareKey<'a>, (Arc<ComputedStyle>, Aux, bool)>,
    pseudo_cache: HashMap<PseudoKey, (Option<Arc<ComputedStyle>>, bool)>,
    metrics: RefCell<HashMap<MetricsKey, (f32, f32, f32, f32)>>,
    /// A computed value used font metrics (`ex`/`ch`, `lh` of a `normal`
    /// line height): see [`StyleMap::set_uses_font_metrics`].
    uses_metrics: Cell<bool>,
    /// Set by [`Ctx::style_element`]/[`Ctx::pseudo_styles`] when a used
    /// declaration depends on the inherited [`Aux`].
    reads: Cell<NameSet>,
    /// Container sizes from the layout pass, for `@container` queries.
    container_sizes: &'a ContainerSizes,
    /// A matched rule carries `@container` queries (see
    /// [`StyleMap::set_has_container_queries`]).
    has_cq: Cell<bool>,
    /// The style of the element at hand depends on the size of a container.
    size_dep: Cell<bool>,
    /// One of them asks for `scroll-state()`.
    has_scroll_cq: Cell<bool>,
    /// The [`AncestorFilter`] of the element being styled, kept by the
    /// top-down walk (else computed per element).
    ancestors: Cell<Option<(NodeId, AncestorFilter)>>,
    /// `@keyframes` rules by name (settled CSS animations).
    keyframes: &'a HashMap<&'a str, &'a crate::keyframes::Keyframes>,
    /// Registered (`@property`) custom properties that do not inherit, with
    /// their initial values: every element starts from these.
    reset_customs: &'a [(Arc<str>, Option<Arc<str>>)],
    /// Registered custom properties with a typed syntax (`<length>` …):
    /// their values compute per element ([`Ctx::compute_registered`]).
    typed_customs: &'a [&'a crate::sheet::PropertyRule],
    /// Running animations and transitions (`crate::motion`).
    motion: &'a RefCell<Motion>,
    empty: Aux,
    /// Custom properties of the container that `style()` queries ask: the
    /// parent's (for a pseudo-element its element's).
    query_customs: RefCell<Arc<CustomMap>>,
    /// Match `@starting-style` rules too.
    starting: Cell<bool>,
    /// The element matched last has some.
    has_starting: Cell<bool>,
    /// `@position-try` blocks by name.
    tries: &'a HashMap<&'a str, &'a Arc<DeclBlock>>,
    feature_values: &'a [&'a crate::font_settings::FeatureValuesRule],
    /// `@function` rules by name.
    functions: &'a HashMap<&'a str, &'a subst::FunctionRule>,
    /// The style of the element at hand depends on its attributes or its
    /// place among its siblings beyond what selectors say.
    tree_dep: Cell<bool>,
    /// The parent asked last and the places of its children.
    known: RefCell<KnownStyles>,
    matches: RefCell<QuickMap<NodeId, Matches>>,
    /// The element at hand matches what it did, if [`Self::matches`] has it;
    /// it is to be kept there.
    reuse: Cell<bool>,
    keep: Cell<bool>,
    /// The style of the element at hand came from its [`Before`].
    quick: Cell<bool>,
    /// … and the element's present style was made so as well: how the two
    /// differ ([`moved`]).
    moved: Cell<Option<StyleDamage>>,
    /// The same of its pseudo-elements.
    pseudos_moved: RefCell<Vec<(PseudoElement, StyleDamage)>>,
    /// Whether a rule matches that was looked at depends on more than what
    /// marks an element when it changes: on custom properties around it, on
    /// what is in the top layer.
    conditional: Cell<bool>,
    siblings: RefCell<(Option<NodeId>, HashMap<NodeId, u32>)>,
}

impl<'a> Ctx<'a> {
    /// Every selector of an applicable rule that matches `id` (`pseudos`:
    /// those styling a pseudo-element, else those without), as `f(rule,
    /// selector, key)`. `key` is the specificity with the tree context in
    /// its top bits, so contexts sort first: 0 = rules of the inner trees
    /// (`:host`, `::slotted()`; further in is lower), 1 = the element's own tree, 2 = an outer
    /// tree's `::part()` (normal declarations of outer contexts win).
    /// Author rules of the document reach shadow trees only via
    /// `::part()`; UA rules apply everywhere.
    ///
    /// Whether every `@container` query of `rule` holds for element `id`:
    /// each query looks at the nearest ancestor with a non-`Normal`
    /// `container-type` (skipping containers whose `container-name` does
    /// not match when the query is named), whose size comes from
    /// [`StyleInput::container_sizes`]; a missing size or no query
    /// container fails it. Also records that container queries are used.
    fn container_ok(&self, styles: &StyleMap, id: NodeId, rule: &StyleRule) -> bool {
        if rule.container.is_empty() {
            return true;
        }
        for q in &rule.container {
            let mut size = None;
            let (sized, scrolled) = (q.needs_size(), q.needs_scroll());
            if sized || scrolled {
                self.asks_size();
                if scrolled {
                    self.has_scroll_cq.set(true);
                }
                let container = self.doc.ancestors(id).find(|&a| {
                    styles.get(a).is_some_and(|s| {
                        let named = |name| s.container_name.iter().any(|n| n == name);
                        (!sized || s.container_type != ContainerType::Normal)
                            && (!scrolled || s.queries_scroll_state())
                            && q.name.as_ref().is_none_or(named)
                    })
                });
                size = container.and_then(|a| self.container_size(styles, a));
                if size.is_none() {
                    return false;
                }
            }
            if q.needs_style() {
                // Whether it matches depends on what the parent passes on.
                self.reads.set(NameSet::ALL);
                self.conditional.set(true);
            }
            let customs = self.query_customs.borrow();
            let custom = |name: &str| customs.get(name).cloned();
            let ctx = QueryContext {
                size,
                custom: &custom,
                media: self.media,
                root_font: self.root_font.get(),
            };
            if !q.matches(&ctx) {
                return false;
            }
        }
        true
    }

    fn asks_size(&self) {
        self.has_cq.set(true);
        self.size_dep.set(true);
    }

    /// The measured content box of container `id`, before zooming.
    fn container_size(&self, styles: &StyleMap, id: NodeId) -> Option<ContainerSize> {
        let size = *self.container_sizes.get(&id)?;
        let zoom = styles.get(id).map_or(1.0, |s| s.zoom());
        Some(ContainerSize {
            width: size.width / zoom,
            height: size.height / zoom,
            ..size
        })
    }

    /// Reference px sizes for container query length units (`cqw`/`cqi`
    /// and `cqh`/`cqb`) of element `id`: the nearest ancestor query
    /// container eligible for each axis, from its measured content box, or
    /// the viewport when no eligible container exists. `None` when layout
    /// has measured no containers at all (then every `cq` unit uses the
    /// viewport and no per-element walk is needed).
    fn cq_ref(&self, styles: &StyleMap, id: NodeId) -> Option<(f32, f32)> {
        if self.container_sizes.is_empty() {
            return None;
        }
        let vp = self.media.viewport;
        let (mut w, mut h) = (None, None);
        for a in self.doc.ancestors(id) {
            let Some(st) = styles.get(a) else { continue };
            match st.container_type {
                // `size` answers both axes.
                ContainerType::Size => {
                    if w.is_none() {
                        w = Some(self.container_size(styles, a).map_or(vp.width, |s| s.width));
                    }
                    if h.is_none() {
                        h = Some(
                            self.container_size(styles, a)
                                .map_or(vp.height, |s| s.height),
                        );
                    }
                }
                // `inline-size` answers only the inline axis.
                ContainerType::InlineSize => {
                    if w.is_none() {
                        w = Some(self.container_size(styles, a).map_or(vp.width, |s| s.width));
                    }
                }
                ContainerType::Normal => {}
            }
            if w.is_some() && h.is_some() {
                break;
            }
        }
        Some((w.unwrap_or(vp.width), h.unwrap_or(vp.height)))
    }

    /// Whether `id` is in the top layer.
    fn has_backdrop(&self, id: NodeId) -> bool {
        self.doc.element_state(id).intersects(
            ElementState::MODAL
                .union(ElementState::POPOVER_OPEN)
                .union(ElementState::FULLSCREEN),
        ) || self.doc.leaves_top_layer(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn for_matches(
        &self,
        mctx: &MatchCtx<'_>,
        styles: &StyleMap,
        id: NodeId,
        el: &ElementData,
        tree: Option<NodeId>,
        pseudos: bool,
        mut f: impl FnMut(u32, &'a Selector, u32),
    ) {
        // (The inner trees among each other, the element's own shadow tree
        // lowest: four bits, taken from the count of ids.)
        const HOST: u32 = 0;
        const SLOTTED: u32 = 15;
        let inner = |level: u32, specificity: u32| {
            let ids = (specificity >> 20).min(63);
            level << 26 | ids << 20 | specificity & 0xF_FFFF
        };
        const OWN: u32 = 1 << 30;
        const OUTER: u32 = 2 << 30;
        let rules = self.rules;
        let sel_of = |r: u32, s: u32| -> &'a Selector { &rules.get(r).rule.selectors[s as usize] };
        if self.doc.is_generated(id) {
            return self.for_generated(mctx, styles, id, el, pseudos, f);
        }
        let doc_ix = if pseudos {
            &self.index.pseudos
        } else {
            &self.index.elements
        };
        let ancestors = match self.ancestors.get() {
            Some((n, filter)) if n == id => filter,
            _ => AncestorFilter::of(self.doc, id, self.quirks),
        };
        let is_root = mctx.is_root(id);
        doc_ix.for_candidates(el, is_root, self.quirks, &ancestors, |e| {
            if tree.is_some() && rules.get(e.rule).origin == AUTHOR {
                return;
            }
            let sel = sel_of(e.rule, e.sel);
            if mctx.matches(sel, id) && self.container_ok(styles, id, rules.get(e.rule).rule) {
                f(e.rule, sel, sel.specificity | OWN);
            }
        });
        if self.scopes.is_empty() {
            return;
        }
        let doc = self.doc;
        let group = |root: NodeId| {
            self.scopes
                .get(&root)
                .map(|&g| (&*self.groups[g].index, self.offsets[g]))
        };
        let kind = |sel: &Selector| sel.pseudo.is_some() == pseudos;
        let prev = mctx.shadow.get();
        // The element's own shadow tree.
        if let Some(root) = tree
            && let Some((ix, off)) = group(root)
            && let Some(host) = doc.shadow_host(root)
        {
            mctx.shadow.set(Some((root, host)));
            let list = if pseudos { &ix.pseudos } else { &ix.elements };
            list.for_candidates(el, is_root, self.quirks, &ancestors, |e| {
                let sel = sel_of(off + e.rule, e.sel);
                if mctx.matches(sel, id)
                    && self.container_ok(styles, id, rules.get(off + e.rule).rule)
                {
                    f(off + e.rule, sel, sel.specificity | OWN);
                }
            });
        }
        // `:host` rules of its own shadow root.
        if let Some(root) = doc.shadow_root(id)
            && let Some((ix, off)) = group(root)
        {
            mctx.shadow.set(Some((root, id)));
            for e in &ix.hosts {
                let sel = sel_of(off + e.rule, e.sel);
                if kind(sel)
                    && mctx.matches(sel, id)
                    && self.container_ok(styles, id, rules.get(off + e.rule).rule)
                {
                    f(off + e.rule, sel, inner(HOST, sel.specificity));
                }
            }
        }
        // `::slotted()` rules of the shadow trees it is assigned into: that
        // of its slot, and further in those the slot itself is handed on to
        // (a component that puts its slot into another component).
        // (Not the rules of a slot itself: what it passes on takes its place.)
        let passed_on = tree.is_some() && el.namespace == Namespace::Html && el.is("slot");
        let slots = std::iter::successors(doc.assigned_slot(id).filter(|_| !passed_on), |&slot| {
            doc.assigned_slot(slot)
        });
        for (depth, slot) in slots.enumerate() {
            let Some(root) = doc.containing_shadow_root(slot) else {
                break;
            };
            let Some(host) = doc.shadow_host(root) else {
                break;
            };
            let Some((ix, off)) = group(root).filter(|(ix, _)| !ix.slotted.is_empty()) else {
                continue;
            };
            let level = SLOTTED.saturating_sub(depth as u32).max(HOST + 1);
            mctx.shadow.set(Some((root, host)));
            for e in &ix.slotted {
                let sel = sel_of(off + e.rule, e.sel);
                if let Some(ShadowPseudo::Slotted(arg)) = sel.shadow.as_deref()
                    && kind(sel)
                    && mctx.matches(sel, slot)
                    && mctx.unscoped(|| arg.iter().any(|a| mctx.matches(a, id)))
                    && self.container_ok(styles, id, rules.get(off + e.rule).rule)
                {
                    f(off + e.rule, sel, inner(level, sel.specificity));
                }
            }
        }
        // `::part()` rules: of its own tree (`:host::part()`), of the tree
        // around its host, and of those further out while the hosts between
        // hand the part on (`exportparts`).
        if let (Some(mut root), Some(part)) = (tree, el.attr("part")) {
            let mut names: Vec<&str> = part.split_ascii_whitespace().collect();
            // How many trees out `root` is.
            let mut depth = 0u32;
            // (Trees further out win, whatever the ids.)
            let rank = |depth: u32, specificity: u32| match depth {
                0 => specificity | OWN,
                n => inner((n - 1).min(15), specificity) | OUTER,
            };
            while let Some(host) = doc.shadow_host(root) {
                let outer = doc.containing_shadow_root(host);
                let around = match outer {
                    Some(o) => group(o)
                        .zip(doc.shadow_host(o))
                        .map(|((ix, off), h)| (ix, off, Some((o, h)))),
                    None => Some((self.index, 0, None)),
                };
                let own = group(root).map(|(ix, off)| (ix, off, Some((root, host))));
                for (depth, (ix, off, scope)) in [(depth, own), (depth + 1, around)]
                    .into_iter()
                    .filter_map(|(depth, rules)| Some((depth, rules?)))
                {
                    mctx.shadow.set(scope);
                    for e in &ix.parts {
                        let sel = sel_of(off + e.rule, e.sel);
                        if let Some(ShadowPseudo::Part(want, own)) = sel.shadow.as_deref()
                            && kind(sel)
                            && want.iter().all(|w| names.contains(&&**w))
                            && mctx.matches(sel, host)
                            && (own.is_empty() || mctx.unscoped(|| mctx.match_compound(own, id)))
                            && self.container_ok(styles, id, rules.get(off + e.rule).rule)
                        {
                            f(off + e.rule, sel, rank(depth, sel.specificity));
                        }
                    }
                }
                let (Some(o), Some(list)) =
                    (outer, doc.element(host).and_then(|h| h.attr("exportparts")))
                else {
                    break;
                };
                names = exported(list, &names);
                if names.is_empty() {
                    break;
                }
                (root, depth) = (o, depth + 1);
            }
        }
        mctx.shadow.set(prev);
    }

    /// [`Self::for_matches`] for a pseudo-element that is a node: the rules
    /// naming it whose compounds match its originating element.
    /// The pseudo-element nodes `id` has with `style`.
    fn box_kinds(
        &self,
        id: NodeId,
        el: &ElementData,
        tree: Option<NodeId>,
        style: &ComputedStyle,
        styles: &StyleMap,
    ) -> BoxKinds {
        let mut kinds = BoxKinds::default();
        let doc = self.doc;
        if doc.is_generated(id) || style.display == Display::None {
            return kinds;
        }
        let html = el.namespace == Namespace::Html;
        if html && el.is("select") {
            if style.appearance == Appearance::Base {
                kinds.insert(BoxKinds::LABEL);
                kinds.insert(BoxKinds::ICON);
                kinds.insert(BoxKinds::PICKER);
            }
            return kinds;
        }
        if html && (el.is("option") || el.is("optgroup")) {
            let select = doc
                .ancestors(id)
                .find(|&a| doc.element(a).is_some_and(|e| e.is("select")));
            let base = |s: NodeId| {
                styles
                    .get(s)
                    .is_some_and(|s| s.appearance == Appearance::Base)
            };
            if select.is_some_and(base) {
                kinds.insert(if el.is("option") {
                    BoxKinds::CHECK
                } else {
                    BoxKinds::GROUP_LABEL
                });
            }
            return kinds;
        }
        if !self.box_rules {
            return kinds;
        }
        let scrolls = !matches!(style.overflow_x, Overflow::Visible | Overflow::Clip)
            || !matches!(style.overflow_y, Overflow::Visible | Overflow::Clip)
            || doc.document_element() == Some(id);
        if scrolls && let Some(place) = style.property_text("scroll-marker-group") {
            if place.contains("before") {
                kinds.insert(BoxKinds::GROUP_BEFORE);
            } else if place.contains("after") {
                kinds.insert(BoxKinds::GROUP_AFTER);
            }
        }
        self.generated_rules(self.mctx, id, tree, |r, sel, name, compound| {
            let rule = self.rules.get(r);
            if rule.origin != AUTHOR {
                return;
            }
            let all = [
                ("up", BoxKinds::BUTTON_UP),
                ("left", BoxKinds::BUTTON_LEFT),
                ("right", BoxKinds::BUTTON_RIGHT),
                ("down", BoxKinds::BUTTON_DOWN),
            ];
            let kind = match name {
                "::details-content" if html && el.is("details") => BoxKinds::DETAILS,
                "::scroll-marker" if rule.rule.has_content => BoxKinds::MARKER,
                "::scroll-button" if scrolls && rule.rule.has_content => {
                    let to = compound.iter().find_map(|s| match s {
                        Simple::Attr(a) => Some(&*a.value),
                        _ => None,
                    });
                    let mut on = BoxKinds::default();
                    for (dir, kind) in all {
                        if to.is_none_or(|t| t == dir) {
                            on.insert(kind);
                        }
                    }
                    on
                }
                _ => return,
            };
            if !kinds.contains(kind)
                && self.mctx.matches(sel, id)
                && self.container_ok(styles, id, rule.rule)
            {
                kinds.insert(kind);
            }
        });
        kinds
    }

    /// The rules for pseudo-element nodes of `owner` (in shadow tree
    /// `tree`): rule, selector, the pseudo-element's name and what else it
    /// has to match. The shadow scope is the rule's meanwhile.
    fn generated_rules(
        &self,
        mctx: &MatchCtx<'_>,
        owner: NodeId,
        tree: Option<NodeId>,
        mut f: impl FnMut(u32, &'a Selector, &'static str, &'a [Simple]),
    ) {
        let rules = self.rules;
        let mut each = |off: u32, list: &[crate::index::Entry], ua: bool| {
            for e in list {
                let r = off + e.rule;
                let rule = rules.get(r);
                if ua && rule.origin == AUTHOR {
                    continue;
                }
                let sel: &'a Selector = &rule.rule.selectors[e.sel as usize];
                if let Some(ShadowPseudo::Generated { name, compound }) = sel.shadow.as_deref() {
                    f(r, sel, name, compound);
                }
            }
        };
        let group = |root: NodeId| {
            self.scopes
                .get(&root)
                .map(|&g| (&*self.groups[g].index, self.offsets[g]))
        };
        each(0, &self.index.generated, tree.is_some());
        let prev = mctx.shadow.get();
        for root in [tree, self.doc.shadow_root(owner)].into_iter().flatten() {
            if let Some((ix, off)) = group(root)
                && let Some(host) = self.doc.shadow_host(root)
            {
                mctx.shadow.set(Some((root, host)));
                each(off, &ix.generated, false);
            }
        }
        mctx.shadow.set(prev);
    }

    fn for_generated(
        &self,
        mctx: &MatchCtx<'_>,
        styles: &StyleMap,
        id: NodeId,
        el: &ElementData,
        pseudos: bool,
        mut f: impl FnMut(u32, &'a Selector, u32),
    ) {
        let owner = self.doc.originating_element(id);
        let tree = self.doc.containing_shadow_root(owner);
        self.generated_rules(mctx, owner, tree, |r, sel, name, compound| {
            if el.name == name
                && sel.pseudo.is_some() == pseudos
                && mctx.matches(sel, owner)
                && mctx.unscoped(|| mctx.match_compound(compound, id))
                && self.container_ok(styles, id, self.rules.get(r).rule)
            {
                f(r, sel, sel.specificity);
            }
        });
    }

    /// Matching rules for `id` (no pseudo-element), one entry per rule
    /// (highest matching specificity), in cascade order.
    fn match_rules(
        &self,
        mctx: &MatchCtx<'_>,
        styles: &StyleMap,
        id: NodeId,
        el: &ElementData,
        tree: Option<NodeId>,
    ) -> Vec<(u32, u32)> {
        let mut buf = Vec::new();
        self.for_matches(mctx, styles, id, el, tree, false, |r, _, s| {
            if self.rules.get(r).rule.starting {
                self.has_starting.set(true);
                if !self.starting.get() {
                    return;
                }
            }
            buf.push((r, s))
        });
        sort_matches(&mut buf, self.rules);
        buf
    }

    /// Declaration blocks in cascade order: rules, presentational hints
    /// (author level, before author rules) and the inline style.
    fn matched<'m>(
        &self,
        buf: &[(u32, u32)],
        hints: Option<&'m DeclBlock>,
        inline: Option<&'m DeclBlock>,
    ) -> Vec<Matched<'m>>
    where
        'a: 'm,
    {
        let rules = self.rules;
        let mut matched: Vec<Matched<'m>> = Vec::with_capacity(buf.len() + 2);
        let first_author = buf
            .iter()
            .position(|&(r, _)| rules.get(r).origin == AUTHOR)
            .unwrap_or(buf.len());
        for (i, &(r, _s)) in buf.iter().enumerate() {
            if i == first_author
                && let Some(h) = hints
            {
                matched.push(Matched {
                    block: h,
                    origin: AUTHOR,
                    rank: 0,
                });
            }
            let rr = rules.get(r);
            matched.push(Matched {
                block: &rr.rule.block,
                origin: rr.origin,
                rank: rr.rank,
            });
        }
        if first_author == buf.len()
            && let Some(h) = hints
        {
            matched.push(Matched {
                block: h,
                origin: AUTHOR,
                rank: 0,
            });
        }
        if let Some(b) = inline {
            // The `style` attribute wins normal declarations by position;
            // for `!important` it must also beat every layered important
            // rule, so it has the lowest rank of the layered ones.
            matched.push(Matched {
                block: b,
                origin: AUTHOR,
                rank: 1,
            });
        }
        matched
    }

    /// The styles of the `@position-try` options `style` names: `with`
    /// computes the element's style with a rule's block on top.
    fn position_tries(
        &self,
        style: &mut ComputedStyle,
        with: impl Fn(&'a DeclBlock) -> ComputedStyle,
    ) {
        use lumen_common::style::TryOption;
        let Some(a) = style.anchor.as_mut().filter(|_| !self.tries.is_empty()) else {
            return;
        };
        let rules: Vec<(Arc<str>, Arc<ComputedStyle>)> = a
            .try_fallbacks
            .iter()
            .filter_map(|o| match o {
                TryOption::Tactics { rule, .. } => rule.clone(),
                TryOption::Area(_) => None,
            })
            .filter_map(|name| {
                let block = self.tries.get(&*name)?;
                Some((name, Arc::new(with(block))))
            })
            .collect();
        if !rules.is_empty() {
            Arc::make_mut(a).rules = rules.into();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn style_element(
        &mut self,
        id: NodeId,
        styles: &StyleMap,
        el: &'a ElementData,
        tree: Option<NodeId>,
        parent: Option<&Arc<ComputedStyle>>,
        paux: &Aux,
        visited: bool,
    ) -> (Arc<ComputedStyle>, Aux) {
        #[cfg(test)]
        STYLED.with(|c| c.set(c.get() + 1));
        self.has_starting.set(false);
        self.tree_dep.set(false);
        self.quick.set(false);
        self.moved.set(None);
        if self.keep.get()
            && !self.starting.get()
            && let Some(found) = self.moved_on(id, el, styles, parent, paux)
        {
            return found;
        }
        if !Arc::ptr_eq(&self.query_customs.borrow(), &paux.customs) {
            *self.query_customs.borrow_mut() = paux.customs.clone();
        }
        let (reuse, keep) = match self.starting.get() {
            true => (false, false),
            false => (self.reuse.get(), self.keep.get()),
        };
        let kept = reuse.then(|| self.matches.borrow().get(&id).cloned());
        let (buf, visited_buf, kept_customs) = match kept.flatten() {
            Some(m) => {
                self.has_starting.set(m.starting);
                (m.rules, m.visited, m.customs)
            }
            None => {
                #[cfg(test)]
                MATCHED.with(|c| c.set(c.get() + 1));
                self.conditional.set(false);
                let buf = self.match_rules(self.mctx, styles, id, el, tree);
                let visited_buf = (visited && self.has_link_deps)
                    .then(|| self.match_rules(self.vctx, styles, id, el, tree))
                    .filter(|v| *v != buf);
                if keep && !self.conditional.get() {
                    let matches = Matches {
                        rules: buf.clone(),
                        visited: visited_buf.clone(),
                        pseudos: None,
                        starting: self.has_starting.get(),
                        customs: None,
                        before: None,
                        befores: Vec::new(),
                    };
                    self.matches.borrow_mut().insert(id, matches);
                }
                (buf, visited_buf, None)
            }
        };

        let inline = el.inline_style().filter(|s| !s.trim().is_empty());
        let mut reads = self.reads.get();
        if let Some(text) = inline {
            reads |= NameSet::in_text(text) | NameSet::GRID;
        }
        for &(r, _) in buf.iter().chain(visited_buf.iter().flatten()) {
            reads |= self.rules.get(r).rule.reads;
        }
        self.reads.set(reads);
        let hints = presentational_hints(self.doc, id, el, self.base);
        let cq = self.cq_ref(styles, id);
        let own = el.has_attr("inert") || el.has_attr("lang");
        let key = (hints.is_none() && !own).then(|| ShareKey {
            parent: parent.map_or(0, ptr),
            parent_customs: ptr(&paux.customs),
            parent_grid: paux.grid.as_ref().map_or(0, ptr),
            rules: buf.clone(),
            visited_rules: visited_buf.clone(),
            inline,
            cq: cq.map(|(w, h)| (w.to_bits(), h.to_bits())),
        });
        // An element whose style is animated depends on the node itself:
        // it must neither reuse nor seed the shared-style cache.
        let animated = self.motion.borrow().has(id.into());
        if animated {
            // (Keyframes may read any.)
            self.reads.set(NameSet::ALL);
        }
        if !animated
            && let Some(k) = &key
            && let Some((style, aux, sized)) = self.cache.get(k)
        {
            if style.display == Display::Contents {
                self.reads.set(reads | NameSet::GRID);
            }
            self.size_dep.set(self.size_dep.get() || *sized);
            return (style.clone(), aux.clone());
        }
        // (Whether what follows, which sharing skips, does.)
        let matching_sized = self.size_dep.replace(false);

        let inline_block = inline.map(|s| parse_declaration_list(s, Some(self.base), self.quirks));
        let matched = self.matched(&buf, hints.as_ref(), inline_block.as_ref());
        let kept_customs = kept_customs.filter(|(of, _)| Arc::ptr_eq(of, &paux.customs));
        let mut customs = match kept_customs {
            Some((_, customs)) => customs,
            None => {
                let customs =
                    compute_customs(&paux.customs, &matched, self.reset_customs, &self.host(id));
                if keep
                    && !self.tree_dep.get()
                    && let Some(m) = self.matches.borrow_mut().get_mut(&id)
                {
                    m.customs = Some((paux.customs.clone(), customs.clone()));
                }
                customs
            }
        };
        if animated {
            let before = styles.get(id).map(|s| &**s);
            self.motion_customs(id.into(), &mut customs, before, cq);
        }
        let is_root = self.doc.node(id).parent() == Some(NodeId::ROOT);
        let parent_style: &ComputedStyle = parent.map_or(initial_style(), |p| p.told());
        let grid_parent = paux.grid.as_deref();
        let painted_parent = parent.filter(|p| p.unvisited.is_some());
        let runs = (animated && keep && visited_buf.is_none() && painted_parent.is_none())
            .then(|| self.runs(id.into()))
            .flatten();
        let mut builder = Builder::new(
            parent_style,
            is_root,
            self,
            &customs,
            id,
            el,
            None,
            grid_parent,
            cq,
        );
        if keep && let Some(m) = self.matches.borrow_mut().get_mut(&id) {
            // (What it was made of is not so any more.)
            m.before = None;
        }
        builder.keep = runs.is_some();
        builder.build_only(&matched);
        let before = builder.before.take();
        let own_customs = customs.clone();
        let (mut style, grid, zoom) = builder.finish();
        self.position_tries(&mut style, |block| {
            let mut matched = self.matched(&buf, hints.as_ref(), inline_block.as_ref());
            matched.push(Matched {
                block,
                origin: AUTHOR,
                rank: 0,
            });
            let b = Builder::new(
                parent_style,
                is_root,
                self,
                &customs,
                id,
                el,
                None,
                grid_parent,
                cq,
            );
            b.build(&matched).0
        });
        if !self.typed_customs.is_empty() {
            self.compute_registered(&mut customs, &paux.customs, &style, is_root, cq, id);
        }
        // The colors in a visited link: painted, never told to scripts.
        if visited_buf.is_some() || painted_parent.is_some() {
            let vbuf = visited_buf.as_ref().unwrap_or(&buf);
            let vmatched = self.matched(vbuf, hints.as_ref(), inline_block.as_ref());
            let vcustoms =
                compute_customs(&paux.customs, &vmatched, self.reset_customs, &self.host(id));
            let (v, ..) = Builder {
                only_colors: true,
                ..Builder::new(
                    parent.map_or(initial_style(), |p| p),
                    is_root,
                    self,
                    &vcustoms,
                    id,
                    el,
                    None,
                    grid_parent,
                    cq,
                )
            }
            .build(&vmatched);
            style = recolored(style, &v);
        }
        let style = style.zoomed_by(zoom);
        let style = if animated {
            Arc::new(style)
        } else {
            self.known.borrow_mut().share(style)
        };
        let customs = if customs.is_empty() && paux.customs.is_empty() {
            paux.customs.clone()
        } else {
            customs
        };
        // A `display: contents` element generates no grid container of its
        // own: its children are items of the parent's grid and resolve
        // `grid-area` names against it. It depends on the parent's names.
        let grid = match grid {
            Some(g) => Some(Arc::new(g)),
            None if style.display == Display::Contents => {
                self.reads.set(self.reads.get() | NameSet::GRID);
                paux.grid.clone()
            }
            None => None,
        };
        let aux = Aux { customs, grid };
        if !animated
            && !self.tree_dep.get()
            && let Some(k) = key
        {
            let sized = self.size_dep.get();
            self.cache.insert(k, (style.clone(), aux.clone(), sized));
        }
        self.size_dep.set(self.size_dep.get() || matching_sized);
        if let (Some(runs), Some(before)) = (runs, before)
            && !self.tree_dep.get()
            && (style.anchor.is_none() || self.tries.is_empty())
        {
            let (unmoved, flags) = *before;
            let mut matches = self.matches.borrow_mut();
            let of = parent_element(self.doc, id)
                .filter(|_| !inherits_moves(&matched))
                .and_then(|of| matches.get(&of)?.before.clone());
            let before = Before {
                parent: parent.cloned(),
                of,
                above: paux.clone(),
                customs: own_customs,
                aux: aux.clone(),
                cq,
                runs,
                size_dep: self.size_dep.get(),
                style: unmoved,
                flags,
                values: Known::default(),
                last: std::sync::Mutex::new(Some(style.clone())),
            };
            if let Some(m) = matches.get_mut(&id) {
                m.before = Some(Arc::new(before));
            }
        }
        (style, aux)
    }

    /// The running animations of `subject`; `None` if they set more than
    /// [`moves_only`].
    fn runs(&self, subject: Subject) -> Option<Runs> {
        let motion = self.motion.borrow();
        let named = motion.anims.get(&subject).into_iter().flatten();
        let mut all: Vec<Arc<[Keyframe]>> = Vec::new();
        for a in named {
            all.push(self.keyframes.get(&*a.name)?.frames.clone());
        }
        let scripted = motion.scripted.get(&subject).into_iter().flatten();
        all.extend(scripted.map(|s| s.frames.clone()));
        let blocks = all.iter().flat_map(|f| f.iter()).map(|f| &f.block);
        let mut moves = blocks.map(|b| {
            b.customs.is_empty()
                && b.others.is_empty()
                && (b.decls.iter()).all(|d| motion_prop_for(d.prop).is_some_and(moves_only))
        });
        let trans = motion.trans.get(&subject);
        let still = trans
            .into_iter()
            .flatten()
            .all(|t| moves_only(t.prop) && t.progress(motion.now).is_some());
        (moves.all(|m| m) && still).then_some((all, trans.is_some()))
    }

    /// The style of `id` from what it is without its animations, if nothing
    /// but these changed since the last frame.
    fn moved_on(
        &self,
        id: NodeId,
        el: &ElementData,
        styles: &StyleMap,
        parent: Option<&Arc<ComputedStyle>>,
        paux: &Aux,
    ) -> Option<(Arc<ComputedStyle>, Aux)> {
        let before = self.matches.borrow().get(&id)?.before.clone()?;
        let fits = match (&before.parent, parent) {
            (Some(a), Some(b)) => {
                let of = || parent_element(self.doc, id);
                Arc::ptr_eq(a, b) || of().is_some_and(|of| self.only_moved(&before, of, b))
            }
            (None, None) => true,
            _ => false,
        };
        if !fits {
            return None;
        }
        let above = parent.map_or(initial_style(), |p| p.told());
        let old = styles.get(id);
        let (style, moved) = self.step(&before, id.into(), el, old, above, paux, styles)?;
        self.reads.set(NameSet::ALL);
        self.size_dep.set(before.size_dep);
        self.quick.set(true);
        self.moved.set(moved);
        Some((style, before.aux.clone()))
    }

    /// [`Self::moved_on`] for the pseudo-element `which` of an element with
    /// `style`.
    #[allow(clippy::too_many_arguments)]
    fn pseudo_moved_on(
        &self,
        id: NodeId,
        which: PseudoElement,
        el: &ElementData,
        styles: &StyleMap,
        style: &Arc<ComputedStyle>,
        aux: &Aux,
    ) -> Option<(Arc<ComputedStyle>, Option<StyleDamage>)> {
        let before = {
            let matches = self.matches.borrow();
            let mut all = matches.get(&id)?.befores.iter();
            all.find(|(k, _)| *k == which)?.1.clone()
        };
        let same = |a: &Arc<ComputedStyle>| Arc::ptr_eq(a, style);
        if !before.parent.as_ref().is_some_and(same) && !self.only_moved(&before, id, style) {
            return None;
        }
        let old = styles.pseudo(id, which);
        let subject = Subject {
            node: id,
            pseudo: Some(which),
        };
        let made = self.step(&before, subject, el, old, style.told(), aux, styles)?;
        self.size_dep.set(self.size_dep.get() || before.size_dep);
        Some(made)
    }

    /// Whether `style`, which `parent` has now, differs from the one `before`
    /// was made with in nothing that `before` has of it.
    fn only_moved(&self, before: &Before, parent: NodeId, style: &Arc<ComputedStyle>) -> bool {
        let matches = self.matches.borrow();
        let now = matches.get(&parent).and_then(|m| m.before.as_ref());
        before.of.as_ref().zip(now).is_some_and(|(of, now)| {
            let last = now.last.lock();
            Arc::ptr_eq(of, now)
                && last.is_ok_and(|last| last.as_ref().is_some_and(|last| Arc::ptr_eq(last, style)))
        })
    }

    /// The style `before` is one of with the animations of `subject` as they
    /// are now, if it was made for these: that of `old`, if it looks the
    /// same. And how it differs from `old`, if that was made so as well.
    #[allow(clippy::too_many_arguments)]
    fn step(
        &self,
        before: &Before,
        subject: Subject,
        el: &ElementData,
        old: Option<&Arc<ComputedStyle>>,
        above: &ComputedStyle,
        paux: &Aux,
        styles: &StyleMap,
    ) -> Option<(Arc<ComputedStyle>, Option<StyleDamage>)> {
        let same = |a: &Option<Arc<GridNames>>, b: &Option<Arc<GridNames>>| match (a, b) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let cq = self.cq_ref(styles, subject.node);
        let (runs, trans) = self.runs(subject)?;
        let fits = Arc::ptr_eq(&before.above.customs, &paux.customs)
            && same(&before.above.grid, &paux.grid)
            && before.cq == cq
            && before.runs.1 == trans
            && before.runs.0.len() == runs.len()
            && (before.runs.0.iter().zip(&runs)).all(|(a, b)| Arc::ptr_eq(a, b));
        if !fits {
            return None;
        }
        let mut b = Builder {
            parent: above.plain(),
            zoom_above: above.zoom(),
            is_root: subject.pseudo.is_none()
                && self.doc.node(subject.node).parent() == Some(NodeId::ROOT),
            ctx: self,
            customs: &before.customs,
            id: subject.node,
            el,
            pseudo: subject.pseudo,
            parent_grid: paux.grid.as_deref(),
            s: before.style.clone(),
            f: before.flags.clone(),
            used_attr: Cell::new(false),
            cq,
            only_colors: false,
            keep: false,
            before: None,
            values: Some(&before.values),
        };
        let playing = b.playing();
        b.apply_motion(&playing);
        let (style, _, zoom) = b.finish();
        let style = style.zoomed_by(zoom);
        let mut last = before.last.lock().ok()?;
        let alike = old.filter(|old| last.as_ref().is_some_and(|last| Arc::ptr_eq(last, old)));
        let moved = alike.map(|old| moved(old, &style));
        let style = match (moved, alike) {
            (Some(StyleDamage::None), Some(old)) => old.clone(),
            _ => Arc::new(style),
        };
        *last = Some(style.clone());
        Some((style, moved))
    }

    /// Pseudo-element styles of `id` that exist per the `StyleMap`
    /// invariant.
    #[allow(clippy::too_many_arguments)]
    fn pseudo_styles(
        &mut self,
        id: NodeId,
        styles: &StyleMap,
        el: &'a ElementData,
        tree: Option<NodeId>,
        style: &Arc<ComputedStyle>,
        aux: &Aux,
    ) -> Vec<(PseudoElement, Arc<ComputedStyle>)> {
        *self.query_customs.borrow_mut() = aux.customs.clone();
        self.pseudos_moved.borrow_mut().clear();
        let rules = self.rules;
        let (reuse, keep) = match self.starting.get() {
            true => (false, false),
            false => (self.reuse.get(), self.keep.get()),
        };
        let keep_moving = keep;
        let kept = |matches: &QuickMap<NodeId, Matches>| {
            let m = matches.get(&id)?;
            Some((m.pseudos.clone()?, m.starting))
        };
        let kept = reuse.then(|| kept(&self.matches.borrow())).flatten();
        let found = match kept {
            Some((found, starting)) => {
                self.has_starting.set(self.has_starting.get() || starting);
                found
            }
            None => {
                let mut found: Vec<(PseudoElement, u32, u32)> = Vec::new();
                self.conditional.set(false);
                self.for_matches(self.mctx, styles, id, el, tree, true, |r, sel, s| {
                    if let Some(p) = sel.pseudo {
                        // (The UA sheet has a rule for that of any element.)
                        if p == PseudoElement::Backdrop && !self.has_backdrop(id) {
                            return;
                        }
                        let starting = rules.get(r).rule.starting;
                        self.has_starting.set(self.has_starting.get() || starting);
                        if !starting || self.starting.get() {
                            found.push((p, r, s));
                        }
                    }
                });
                if keep
                    && !self.conditional.get()
                    && let Some(m) = self.matches.borrow_mut().get_mut(&id)
                {
                    m.pseudos = Some(found.clone());
                    m.starting |= self.has_starting.get();
                }
                found
            }
        };
        if found.is_empty() {
            return Vec::new();
        }
        let reads = (found.iter())
            .map(|&(_, r, _)| rules.get(r).rule.reads)
            .fold(self.reads.get(), |a, b| a | b);
        self.reads.set(reads);
        let cq = self.cq_ref(styles, id);
        let mut out = Vec::new();
        // (Highlights in the order `StyleMap::highlights` lists them.)
        let mut kinds: Vec<PseudoElement> = Vec::new();
        for &which in styles.highlights() {
            if found.iter().any(|(p, ..)| *p == which) {
                kinds.push(which);
            }
        }
        for &(p, ..) in &found {
            if matches!(p, PseudoElement::Highlight(_)) && !kinds.contains(&p) {
                kinds.push(p);
            }
        }
        let present = PSEUDOS
            .into_iter()
            .filter(|which| found.iter().any(|(p, ..)| p == which));
        for which in present.chain(kinds) {
            let mut buf: Vec<(u32, u32)> = found
                .iter()
                .filter(|(p, ..)| *p == which)
                .map(|&(_, r, s)| (r, s))
                .collect();
            let eligible = match which {
                PseudoElement::Before | PseudoElement::After => {
                    buf.iter().any(|&(r, _)| rules.get(r).rule.has_content)
                }
                PseudoElement::Marker => {
                    style.display == Display::ListItem || style.inline_list_item
                }
                PseudoElement::FirstLine | PseudoElement::FirstLetter => matches!(
                    style.display,
                    Display::Block
                        | Display::ListItem
                        | Display::InlineBlock
                        | Display::TableCell
                        | Display::TableCaption
                ),
                PseudoElement::Placeholder => {
                    is_text_control(el) && el.attr("placeholder").is_some_and(|p| !p.is_empty())
                }
                // Text controls and page text selections use author
                // `::selection` styles.
                PseudoElement::Selection
                | PseudoElement::TargetText
                | PseudoElement::Highlight(_) => {
                    buf.iter().any(|&(r, _)| rules.get(r).origin >= AUTHOR)
                }
                // Only top-layer elements have a backdrop.
                // (The others are not in `found`.)
                PseudoElement::Backdrop => true,
                // Style sheets fold it into `scrollbar-width`.
                PseudoElement::Scrollbar | PseudoElement::Unseen => false,
                // (The UA rule knows which.)
                PseudoElement::FileButton => el.is("input"),
                // Any `<input>` (independent of `type`, so changing it never
                // restyles); computed only where author rules match, layout
                // falls back to Chrome's look otherwise.
                PseudoElement::CalendarPickerIndicator
                | PseudoElement::DateTimeEdit
                | PseudoElement::ColorSwatchWrapper
                | PseudoElement::ColorSwatch
                | PseudoElement::SliderTrack
                | PseudoElement::SliderThumb => {
                    el.namespace == Namespace::Html
                        && el.is("input")
                        && buf.iter().any(|&(r, _)| rules.get(r).origin >= AUTHOR)
                }
                PseudoElement::Bar
                | PseudoElement::BarValue
                | PseudoElement::BarFair
                | PseudoElement::BarPoor => el.is("progress") || el.is("meter"),
            };
            if !eligible {
                continue;
            }
            sort_matches(&mut buf, rules);
            let key = PseudoKey {
                element: ptr(style),
                customs: ptr(&aux.customs),
                which,
                rules: buf.clone(),
                cq: cq.map(|(w, h)| (w.to_bits(), h.to_bits())),
            };
            let animated = self.motion.borrow().has(Subject {
                node: id,
                pseudo: Some(which),
            });
            if animated
                && keep
                && let Some((s, moved)) = self.pseudo_moved_on(id, which, el, styles, style, aux)
            {
                let mut all = self.pseudos_moved.borrow_mut();
                all.extend(moved.map(|moved| (which, moved)));
                out.push((which, s));
                continue;
            }
            let s = match self.pseudo_cache.get(&key).filter(|_| !animated) {
                Some((hit, sized)) => {
                    self.size_dep.set(self.size_dep.get() || *sized);
                    hit.clone()
                }
                None => {
                    let before = self.size_dep.replace(false);
                    let matched = self.matched(&buf, None, None);
                    let host = self.host(id);
                    let mut customs =
                        compute_customs(&aux.customs, &matched, self.reset_customs, &host);
                    if animated {
                        let subject = Subject {
                            node: id,
                            pseudo: Some(which),
                        };
                        self.motion_customs(subject, &mut customs, Some(style), cq);
                    }
                    let subject = Subject {
                        node: id,
                        pseudo: Some(which),
                    };
                    let runs = (animated && keep && style.unvisited.is_none())
                        .then(|| self.runs(subject))
                        .flatten();
                    let build = |parent, only_colors| {
                        let mut b = Builder {
                            only_colors,
                            keep: runs.is_some(),
                            ..Builder::new(
                                parent,
                                false,
                                self,
                                &customs,
                                id,
                                el,
                                Some(which),
                                aux.grid.as_deref(),
                                cq,
                            )
                        };
                        b.build_only(&matched);
                        let used_attr = b.used_attr.get();
                        let before = b.before.take();
                        let (s, _, zoom) = b.finish();
                        (s, zoom, used_attr, before)
                    };
                    let (mut s, zoom, used_attr, unmoved) = build(style.told(), false);
                    if style.unvisited.is_some() {
                        s = recolored(s, &build(style, true).0);
                    }
                    let s = s.zoomed_by(zoom);
                    let keep = match which {
                        PseudoElement::Before | PseudoElement::After => {
                            matches!(s.content, Content::Items(_)) && s.display != Display::None
                        }
                        _ => true,
                    };
                    let s = keep.then(|| self.known.borrow_mut().share(s));
                    if !used_attr && !animated && !self.tree_dep.get() {
                        let sized = self.size_dep.get();
                        self.pseudo_cache.insert(key, (s.clone(), sized));
                    }
                    if keep_moving && let Some(m) = self.matches.borrow_mut().get_mut(&id) {
                        m.befores.retain(|(k, _)| *k != which);
                        if let (Some(s), Some(runs), Some(unmoved)) = (&s, runs, unmoved)
                            && !self.tree_dep.get()
                        {
                            let (unmoved, flags) = *unmoved;
                            let of = m.before.clone().filter(|_| !inherits_moves(&matched));
                            let before = Before {
                                parent: Some(style.clone()),
                                of,
                                above: aux.clone(),
                                customs: customs.clone(),
                                aux: aux.clone(),
                                cq,
                                runs,
                                size_dep: self.size_dep.get(),
                                style: unmoved,
                                flags,
                                values: Known::default(),
                                last: std::sync::Mutex::new(Some(s.clone())),
                            };
                            m.befores.push((which, Arc::new(before)));
                        }
                    }
                    self.size_dep.set(self.size_dep.get() || before);
                    s
                }
            };
            if let Some(s) = s {
                out.push((which, s));
            }
        }
        out
    }

    /// What the animations and transitions of `subject` make of its custom
    /// properties. `like`: a style to resolve lengths with.
    fn motion_customs(
        &self,
        subject: Subject,
        customs: &mut Arc<CustomMap>,
        like: Option<&ComputedStyle>,
        cq: Option<(f32, f32)>,
    ) {
        let motion = self.motion.borrow();
        let now = motion.now;
        let like: &ComputedStyle = match like {
            Some(s) => s.plain(),
            None => initial_style(),
        };
        let typed = |name: &str, text: &str| {
            let rule = self.typed_customs.iter().find(|p| *p.name == *name)?;
            compute_typed(text, rule.syntax, |spec| {
                self.len_ctx(like, false, cq, spec)
            })
        };
        let between = |name: &str, a: &str, b: &str, t: f32| -> Arc<str> {
            let ends = typed(name, a).zip(typed(name, b));
            match ends.and_then(|(a, b)| crate::mix::mix_numbers(&a, &b, t.into())) {
                Some(v) => v.into(),
                None => if t < 0.5 { a } else { b }.into(),
            }
        };
        let mut set: Vec<(Arc<str>, Arc<str>)> = Vec::new();
        let css = motion
            .anims
            .get(&subject)
            .into_iter()
            .flatten()
            .filter_map(|a| {
                let frames = self.keyframes.get(&*a.name)?.frames.clone();
                Some((frames, a.progress(now)?, a.timing, true))
            });
        let scripted = motion.scripted.get(&subject).into_iter().flatten();
        let scripted = scripted.filter_map(|s| {
            Some((
                s.frames.clone(),
                s.progress(now)?,
                TimingFunction::Linear,
                false,
            ))
        });
        for (frames, p, easing, css) in css.chain(scripted) {
            let mut names: Vec<&Arc<str>> = Vec::new();
            for d in frames.iter().flat_map(|f| &f.block.customs) {
                if !names.contains(&&d.name) {
                    names.push(&d.name);
                }
            }
            for name in names {
                let get = |b| custom_tokens(b, name);
                let Some(step) = crate::mix::step_of(&frames, get, p, easing, css) else {
                    continue;
                };
                let own = customs.get(name).cloned();
                let end = |v: Option<(&Arc<str>, bool)>| v.map(|v| v.0.clone()).or(own.clone());
                if let (Some(a), Some(b)) = (end(step.from), end(step.to)) {
                    set.push((name.clone(), between(name, &a, &b, step.t)));
                }
            }
        }
        let mut retargets = Vec::new();
        let mut over: Vec<MotionProp> = Vec::new();
        for t in motion.trans.get(&subject).into_iter().flatten() {
            let (
                MotionProp::Custom(name),
                MotionValue::Text(_, Some(a)),
                MotionValue::Text(_, Some(b)),
            ) = (t.prop, &t.from, &t.to)
            else {
                continue;
            };
            let to = customs.get(name).and_then(|v| typed(name, v));
            let Some(p) = t.progress(now) else {
                over.push(t.prop);
                continue;
            };
            let current = between(name, a, b, p);
            set.push((name.into(), current.clone()));
            if let Some(to) = to.filter(|to| **to != **b) {
                retargets.push((t.prop, name, current, to));
            }
        }
        drop(motion);
        if !set.is_empty() {
            let map = Arc::make_mut(customs);
            for (name, v) in set {
                map.insert(name, v);
            }
        }
        let items = like.transitions.as_deref().unwrap_or(&[]);
        for (prop, name, from, to) in retargets {
            let value = |v: Arc<str>| MotionValue::Text(name, Some(v));
            let mut motion = self.motion.borrow_mut();
            match transition_item(items, name) {
                Some(item) => {
                    motion.retarget_trans(subject, prop, item, value(from), value(to.into()));
                }
                None => motion.end_trans(subject, prop, End::Canceled),
            }
        }
        for prop in over {
            self.motion
                .borrow_mut()
                .end_trans(subject, prop, End::Arrived);
        }
    }

    /// Element `id` for substitution functions.
    fn host(&self, id: NodeId) -> ElementHost<'_, 'a> {
        ElementHost { ctx: self, id }
    }

    /// `(ex, ch, normal line height, cap)` in px for the primary font of
    /// `style`. The normal line height is the font's ascent + descent +
    /// line gap, like Chrome's used line spacing for `line-height: normal`.
    fn font_metrics(&self, style: &ComputedStyle) -> (f32, f32, f32, f32) {
        self.uses_metrics.set(true);
        self.metrics_of(style)
    }

    /// [`Self::font_metrics`] without marking the styles as depending on
    /// them (the root line height kept for `rlh`, which marks on use).
    fn metrics_of(&self, style: &ComputedStyle) -> (f32, f32, f32, f32) {
        let key = MetricsKey {
            families: ptr(&style.font_family),
            size: style.font_size.to_bits(),
            weight: style.font_weight.0,
            style: style.font_style,
            script: style.font_script,
            settings: style.font_settings.clone(),
        };
        if let Some(&m) = self.metrics.borrow().get(&key) {
            return m;
        }
        let desc = FontDescriptor::from_style(style);
        let half = style.font_size * 0.5;
        let metrics = self.text.font_metrics(&desc);
        let ex = metrics.x_height;
        let ch = self.text.shape("0", &desc).width;
        let normal = metrics.ascent + metrics.descent + metrics.line_gap;
        let m = (
            if ex > 0.0 { ex } else { half },
            if ch > 0.0 { ch } else { half },
            if normal > 0.0 {
                normal
            } else {
                style.font_size * 1.2
            },
            if metrics.cap_height > 0.0 {
                metrics.cap_height
            } else {
                style.font_size * 0.7
            },
        );
        self.metrics.borrow_mut().insert(key, m);
        m
    }

    /// Computed values of the typed registered custom properties set on
    /// this element (`style` is its computed style): `<length>` →
    /// absolute px, `<number>`/`<integer>` evaluated. A value that does not
    /// match its syntax is invalid at computed-value time: the inherited
    /// value (inheriting) or the initial value. Inherited entries (the
    /// parent's `Arc`) are already computed.
    fn compute_registered(
        &self,
        customs: &mut Arc<CustomMap>,
        parent: &CustomMap,
        style: &ComputedStyle,
        is_root: bool,
        cq: Option<(f32, f32)>,
        id: NodeId,
    ) {
        let mut out: Vec<(&Arc<str>, Option<Arc<str>>)> = Vec::new();
        for p in self.typed_customs {
            let Some(v) = customs.get(&p.name) else {
                continue;
            };
            if parent.get(&p.name).is_some_and(|pv| Arc::ptr_eq(pv, v)) {
                continue;
            }
            // Numbers of the element (`sibling-index()`) count here.
            let numbers = subst::contains(v) == subst::Contains::Numbers;
            let own = numbers
                .then(|| subst::substitute_for(v, &mut |_| None, &self.host(id), &p.name))
                .flatten();
            let text = own.as_deref().unwrap_or(v);
            let computed = match compute_typed(text, p.syntax, |spec| {
                self.len_ctx(style, is_root, cq, spec)
            }) {
                Some(c) if *c == **v => continue,
                Some(c) => Some(Arc::from(c)),
                None if p.inherits => parent.get(&p.name).cloned(),
                None => p.initial.clone(),
            };
            out.push((&p.name, computed));
        }
        if out.is_empty() {
            return;
        }
        let map = Arc::make_mut(customs);
        for (name, v) in out {
            match v {
                Some(v) => map.insert(name.clone(), v),
                None => map.remove(name),
            };
        }
    }

    /// Length context for an element's own values (`em` = its font size;
    /// on the root, `rem` is its own font size too). Font metrics and line
    /// heights are only looked up when `spec` uses them.
    fn len_ctx(
        &self,
        style: &ComputedStyle,
        is_root: bool,
        cq: Option<(f32, f32)>,
        spec: &LenSpec,
    ) -> LenCtx {
        let (ex, ch, _, cap) = if spec.needs_metrics() {
            self.font_metrics(style)
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };
        let (vw, vh) = (self.media.viewport.width, self.media.viewport.height);
        let (cqw, cqh) = if spec.uses_cq_units() {
            self.asks_size();
            cq.unwrap_or((vw, vh))
        } else {
            (vw, vh)
        };
        // `lh` is the element's computed line height (`normal` = font
        // metrics); on the root, `rlh` is its own line height.
        let (lh, rlh) = if spec.uses_lh_units() {
            // `rlh` reads the root's line height, possibly font metrics.
            self.uses_metrics.set(true);
            let lh = self.used_line_height(style);
            (
                lh,
                if is_root {
                    lh
                } else {
                    self.root_line_height.get()
                },
            )
        } else {
            (0.0, 0.0)
        };
        LenCtx {
            em: style.font_size,
            rem: if is_root {
                style.font_size
            } else {
                self.root_font.get()
            },
            ex,
            ch,
            cap,
            vw,
            vh,
            cqw,
            cqh,
            lh,
            rlh,
        }
    }

    /// Used `line-height` of `style` in px: its declared value, or the
    /// font-metrics based normal one.
    fn used_line_height(&self, style: &ComputedStyle) -> f32 {
        match style.line_height {
            LineHeight::Normal => self.font_metrics(style).2,
            other => other.resolve(style.font_size),
        }
    }

    /// [`Self::used_line_height`] without marking a font-metrics dependence.
    fn line_height_of(&self, style: &ComputedStyle) -> f32 {
        match style.line_height {
            LineHeight::Normal => self.metrics_of(style).2,
            other => other.resolve(style.font_size),
        }
    }
}

/// What substitution functions read of an element ([`subst::Host`]).
struct ElementHost<'c, 'a> {
    ctx: &'c Ctx<'a>,
    id: NodeId,
}

impl ElementHost<'_, '_> {
    /// The element itself, noting that the style depends on more of it than
    /// the rules it matches.
    fn element(&self) -> NodeId {
        self.ctx.tree_dep.set(true);
        self.ctx.doc.originating_element(self.id)
    }
}

impl subst::Host for ElementHost<'_, '_> {
    fn attribute(&self, name: &str) -> Option<String> {
        let el = self.ctx.doc.element(self.element())?;
        let value = match el.namespace {
            Namespace::Html => el.attr(&lower(name)),
            _ => el.attr(name),
        };
        value.map(str::to_owned)
    }

    fn siblings(&self) -> (u32, u32) {
        let (doc, id) = (self.ctx.doc, self.element());
        let Some(parent) = doc.node(id).parent() else {
            return (1, 1);
        };
        let mut seen = self.ctx.siblings.borrow_mut();
        if seen.0 != Some(parent) {
            // One pass for all children of a parent.
            let children = doc.children(parent).filter(|&c| doc.node(c).is_element());
            seen.1 = children.zip(1..).collect();
            seen.0 = Some(parent);
        }
        let count = seen.1.len() as u32;
        (seen.1.get(&id).copied().unwrap_or(1), count.max(1))
    }

    fn media(&self, list: &crate::media::MediaList) -> bool {
        list.matches(self.ctx.media)
    }

    fn style(
        &self,
        query: &crate::sheet::QueryCondition,
        custom: &dyn Fn(&str) -> Option<Arc<str>>,
    ) -> bool {
        let ctx = QueryContext {
            size: None,
            custom,
            media: self.ctx.media,
            root_font: self.ctx.root_font.get(),
        };
        query.matches(&ctx) == Some(true)
    }

    fn function(&self, name: &str) -> Option<&subst::FunctionRule> {
        self.ctx.functions.get(name).copied()
    }

    fn random(&self, key: &str, shared: bool) -> f32 {
        use std::hash::{BuildHasher, Hash, Hasher};
        // (Another page load has other numbers.)
        static SEED: LazyLock<std::hash::RandomState> = LazyLock::new(Default::default);
        let id = self.element();
        let mut h = SEED.build_hasher();
        self.ctx.doc.font_scope.hash(&mut h);
        key.hash(&mut h);
        (!shared).then_some(id.index()).hash(&mut h);
        (h.finish() >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// One entry per rule (highest matching specificity), in cascade order.
fn sort_matches(buf: &mut Vec<(u32, u32)>, rules: &Rules<'_>) {
    buf.sort_unstable_by_key(|&(r, s)| (r, std::cmp::Reverse(s)));
    buf.dedup_by_key(|e| e.0);
    // Layers in declaration order (a later layer beats an earlier one),
    // then unlayered rules (rank 0), applied last so they win normal
    // declarations; `!important` regroups by layer (see
    // [`important_order`]).
    buf.sort_unstable_by_key(|&(r, s)| {
        let rank = rules.get(r).rank;
        (rules.get(r).origin, rank == 0, rank, s, r)
    });
}

// ---------------------------------------------------------------------------
// Custom properties and var() substitution
// ---------------------------------------------------------------------------

/// The last declaration of each custom property, in order of the first ones.
#[derive(Default)]
struct CustomWinners<'a> {
    list: Vec<&'a CustomDecl>,
    /// Name → place in `list`, once that is long: a design system's root has
    /// a thousand.
    places: HashMap<&'a str, usize>,
}

impl<'a> CustomWinners<'a> {
    fn put(&mut self, d: &'a CustomDecl) {
        const SHORT: usize = 12;
        let found = if self.list.len() < SHORT {
            self.list.iter().position(|w| w.name == d.name)
        } else {
            if self.places.is_empty() {
                let places = self.list.iter().enumerate();
                self.places.extend(places.map(|(i, w)| (&*w.name, i)));
            }
            self.places.get(&*d.name).copied()
        };
        match found {
            Some(i) => self.list[i] = d,
            None => {
                if !self.places.is_empty() {
                    self.places.insert(&d.name, self.list.len());
                }
                self.list.push(d);
            }
        }
    }
}

fn compute_customs(
    parent: &Arc<CustomMap>,
    matched: &[Matched<'_>],
    reset: &[(Arc<str>, Option<Arc<str>>)],
    host: &dyn subst::Host,
) -> Arc<CustomMap> {
    // Cascade: normal declarations in order, then important ones in reverse
    // (origin and layer order reversed, so UA/layer winners come last).
    let mut winners = CustomWinners::default();
    for m in matched {
        for d in m.block.customs.iter().filter(|d| !d.important) {
            winners.put(d);
        }
    }
    // Important: reverse origin order, unlayered before layers (loses), the
    // earliest-declared layer last (wins).
    for origin in (0..=2u8).rev() {
        for m in important_order(matched, origin) {
            for d in m.block.customs.iter().filter(|d| d.important) {
                winners.put(d);
            }
        }
    }
    // Non-inherited registered properties start from their initial value.
    let resets = reset
        .iter()
        .any(|(name, init)| parent.get(name) != init.as_ref());
    let winners = winners.list;
    if winners.is_empty() && !resets {
        return parent.clone();
    }
    let mut map: CustomMap = (**parent).clone();
    if resets {
        for (name, init) in reset {
            match init {
                Some(v) => map.insert(name.clone(), v.clone()),
                None => map.remove(name),
            };
        }
    }
    let mut pending: HashMap<Arc<str>, Arc<str>> = HashMap::default();
    for d in winners {
        match &d.value {
            CustomValue::Tokens(t) => {
                if subst::contains(t) == subst::Contains::Anything {
                    map.remove(&d.name);
                    pending.insert(d.name.clone(), t.clone());
                } else {
                    map.insert(d.name.clone(), t.clone());
                }
            }
            CustomValue::Wide(Wide::Initial) => {
                map.remove(&d.name);
            }
            CustomValue::Wide(_) => match parent.get(&d.name) {
                Some(v) => {
                    map.insert(d.name.clone(), v.clone());
                }
                None => {
                    map.remove(&d.name);
                }
            },
        }
    }
    if !pending.is_empty() {
        let mut r = CustomResolver {
            base: &map,
            host,
            pending: &pending,
            done: HashMap::default(),
            stack: Vec::new(),
            cyclic: Vec::new(),
        };
        let names: Vec<Arc<str>> = pending.keys().cloned().collect();
        for n in &names {
            r.resolve(n);
        }
        let done = std::mem::take(&mut r.done);
        for (name, v) in done {
            match v {
                Some(v) => map.insert(name, v),
                None => map.remove(&name),
            };
        }
    }
    // (`* { --tw-ring: … }` says the same on every element.)
    if map.fingerprint() == parent.fingerprint() {
        return parent.clone();
    }
    Arc::new(map.settled())
}

/// `value` computed for a typed registered syntax (`None`: it does not
/// match, invalid at computed-value time). `lctx` builds the length context
/// for the parsed length.
fn compute_typed(
    value: &str,
    syntax: RegSyntax,
    lctx: impl FnOnce(&LenSpec) -> LenCtx,
) -> Option<String> {
    let mut p = Parser::new(value);
    let num = |v: f32| {
        let v = (v * 10_000.0).round() / 10_000.0;
        if v == 0.0 { 0.0 } else { v }
    };
    match syntax {
        RegSyntax::Tokens => None,
        RegSyntax::Percentage => {
            let v =
                p.parse_entirely(|i| Ok::<_, cssparser::ParseError<()>>(i.expect_percentage()?));
            Some(format!("{}%", num(v.ok()? * 100.0)))
        }
        RegSyntax::Angle => {
            let v = p.parse_entirely(crate::values::parse_angle).ok()?;
            Some(format!("{}deg", num(v)))
        }
        RegSyntax::Color => {
            let c = p.parse_entirely(crate::values::parse_color).ok()?;
            Some(match c {
                ColorSpec::Rgba(c) => crate::cssom_value::rgb_text(
                    f64::from(c.r),
                    f64::from(c.g),
                    f64::from(c.b),
                    f64::from(c.a) / 255.0,
                ),
                ColorSpec::Modern(o, _) => o.css_text(),
                _ => value.trim().to_owned(),
            })
        }
        RegSyntax::Length | RegSyntax::LengthPercentage => {
            let opts = if syntax == RegSyntax::Length {
                crate::values::L
            } else {
                crate::values::LP
            };
            let spec = p
                .parse_entirely(|i| crate::values::parse_length(i, opts))
                .ok()?;
            let l = spec.eval(&lctx(&spec))?;
            let (px, pct) = (num(l.resolve(0.0)), num(l.pct * 100.0));
            Some(if l.pct == 0.0 {
                format!("{px}px")
            } else if l.is_clamped() {
                // A clamp around a percentage cannot resolve without its
                // basis: keep the expression.
                value.trim().to_owned()
            } else if px == 0.0 {
                format!("{pct}%")
            } else {
                format!("calc({pct}% + {px}px)")
            })
        }
        RegSyntax::Number => {
            let n = p.parse_entirely(crate::values::parse_number).ok()?;
            Some(num(n).to_string())
        }
        RegSyntax::Integer => {
            let n = p.parse_entirely(crate::values::parse_integer).ok()?;
            Some(n.to_string())
        }
    }
}

struct CustomResolver<'m> {
    base: &'m CustomMap,
    host: &'m dyn subst::Host,
    pending: &'m HashMap<Arc<str>, Arc<str>>,
    done: HashMap<Arc<str>, Option<Arc<str>>>,
    stack: Vec<Arc<str>>,
    cyclic: Vec<Arc<str>>,
}

impl CustomResolver<'_> {
    fn resolve(&mut self, name: &str) -> Option<Arc<str>> {
        if let Some(v) = self.done.get(name) {
            return v.clone();
        }
        if let Some(pos) = self.stack.iter().position(|n| &**n == name) {
            let cycle: Vec<Arc<str>> = self.stack[pos..].to_vec();
            self.cyclic.extend(cycle);
            return None;
        }
        let (key, text) = self
            .pending
            .get_key_value(name)
            .map(|(k, v)| (k.clone(), v.clone()))?;
        self.stack.push(key.clone());
        let host = self.host;
        let out = subst::substitute_custom(&text, &mut |r| self.lookup(r), host);
        self.stack.pop();
        let out = if self.cyclic.contains(&key) {
            None
        } else {
            out.map(Arc::from)
        };
        self.done.insert(key, out.clone());
        out
    }

    fn lookup(&mut self, name: &str) -> Option<Arc<str>> {
        if self.pending.contains_key(name) {
            self.resolve(name)
        } else {
            self.base.get(name).cloned()
        }
    }
}

// ---------------------------------------------------------------------------
// Computed values
// ---------------------------------------------------------------------------

/// Per-element state not representable in `ComputedStyle` while building it.
#[derive(Clone)]
struct Flags {
    /// Border color sides still at their initial `currentColor`.
    border_color_current: [bool; 4],
    /// `outline-color` still `currentColor`.
    outline_color_current: bool,
    /// `text-decoration-color` still `currentColor`.
    deco_color_current: bool,
    /// Specified track lists and areas (for line names).
    rows: Option<Arc<TrackList>>,
    cols: Option<Arc<TrackList>>,
    areas: Option<Arc<GridAreas>>,
    /// Further `background-image` layers (computed in `finish`).
    image_extras: Option<Arc<layers::ImageExtras>>,
    /// `LayerGeometry::density` of the first URL layer.
    image_density: f32,
    /// Background geometry longhands given as lists (position-x,
    /// position-y, size, repeat), for layers after the first.
    bg_lists: [Option<Arc<[Value]>>; 4],
    /// Specified gradient layers of `background-image` (computed in
    /// `finish`, when the color and the longhand geometry are final).
    gradient: Option<Arc<[layers::GradientLayerSpec]>>,
    /// Specified `translate`, `scale` and `transform` functions: composed
    /// in that order in `finish` when either individual property is set.
    transform_parts: [Option<Arc<[TransformFn]>>; 4],
    /// Animated values of [`Self::transform_parts`].
    motion_parts: [Option<Vec<MOp>>; 4],
    /// The composed list a transition is at.
    motion_transform: Option<Vec<MOp>>,
    /// `isolation`, `will-change` and `contain` each asking for a
    /// stacking context (combined into `ComputedStyle::isolate`).
    isolate_parts: [bool; 3],
    /// Sizes given as `stretch` ([`stretch_slot`]).
    stretch: [bool; 6],
}

struct Builder<'b, 'a> {
    /// The parent's style before zooming ([`lumen_common::zoom`]), like the
    /// one being built.
    parent: &'b ComputedStyle,
    /// How much the parent is zoomed.
    zoom_above: f32,
    is_root: bool,
    ctx: &'b Ctx<'a>,
    customs: &'b CustomMap,
    /// The element's node.
    id: NodeId,
    /// The element (or the originating element of a pseudo-element).
    el: &'b ElementData,
    pseudo: Option<PseudoElement>,
    /// Line names of the grid container the box is placed in.
    parent_grid: Option<&'b GridNames>,
    s: ComputedStyle,
    f: Flags,
    /// `attr()` was resolved (result depends on the element's attributes).
    used_attr: Cell<bool>,
    /// `cqw`/`cqh` reference sizes (nearest query containers) in px, or
    /// `None` when layout has measured no containers (viewport fallback).
    cq: Option<(f32, f32)>,
    /// Only the colors `:visited` may set are wanted: nothing of it is
    /// noted for animations and transitions.
    only_colors: bool,
    /// Wanted: the style before the animations.
    keep: bool,
    before: Option<Box<(ComputedStyle, Flags)>>,
    /// See [`Before::values`].
    values: Option<&'b Known>,
}

/// `style` painted in the colors of `visited`.
fn recolored(style: ComputedStyle, visited: &ComputedStyle) -> ComputedStyle {
    let mut painted = style.clone();
    painted.take_visited_colors(visited);
    if painted == style {
        return style;
    }
    painted.unvisited = Some(Arc::new(style));
    painted
}

fn side(p: Prop) -> usize {
    use Prop as P;
    match p {
        P::Top
        | P::MarginTop
        | P::PaddingTop
        | P::BorderTopWidth
        | P::BorderTopStyle
        | P::BorderTopColor => 0,
        P::Right
        | P::MarginRight
        | P::PaddingRight
        | P::BorderRightWidth
        | P::BorderRightStyle
        | P::BorderRightColor => 1,
        P::Bottom
        | P::MarginBottom
        | P::PaddingBottom
        | P::BorderBottomWidth
        | P::BorderBottomStyle
        | P::BorderBottomColor => 2,
        P::BorderTopLeftRadius => 0,
        P::BorderTopRightRadius => 1,
        P::BorderBottomRightRadius => 2,
        P::BorderBottomLeftRadius => 3,
        _ => 3,
    }
}

fn edge<T>(e: &mut Edges<T>, i: usize) -> &mut T {
    match i {
        0 => &mut e.top,
        1 => &mut e.right,
        2 => &mut e.bottom,
        _ => &mut e.left,
    }
}

fn edge_get<T: Copy>(e: &Edges<T>, i: usize) -> T {
    match i {
        0 => e.top,
        1 => e.right,
        2 => e.bottom,
        _ => e.left,
    }
}

/// Update one component of an optional layer geometry, keeping `None` for
/// the initial values (so styles that only repeat defaults stay equal).
fn set_geometry(slot: &mut Option<Arc<LayerGeometry>>, f: impl FnOnce(&mut LayerGeometry)) {
    match slot {
        Some(g) => f(Arc::make_mut(g)),
        None => {
            let mut g = LayerGeometry::INITIAL;
            f(&mut g);
            *slot = Some(Arc::new(g));
        }
    }
    if slot.as_deref() == Some(&LayerGeometry::INITIAL) {
        *slot = None;
    }
}

/// Index of a background geometry longhand in `Flags::bg_lists`.
fn bg_list_slot(prop: Prop) -> usize {
    match prop {
        Prop::BackgroundPositionX => 0,
        Prop::BackgroundPositionY => 1,
        Prop::BackgroundSize => 2,
        _ => 3,
    }
}

/// Copy one component of a layer geometry (`prop` is a `*-position-x/y`,
/// `*-size` or `*-repeat` longhand).
fn copy_geometry(prop: Prop, dst: &mut Option<Arc<LayerGeometry>>, src: &LayerGeometry) {
    use Prop as P;
    set_geometry(dst, |g| match prop {
        P::BackgroundPositionX | P::MaskPositionX => g.position_x = src.position_x,
        P::BackgroundPositionY | P::MaskPositionY => g.position_y = src.position_y,
        P::BackgroundSize | P::MaskSize => g.size = src.size,
        _ => (g.repeat_x, g.repeat_y) = (src.repeat_x, src.repeat_y),
    });
}

/// Copy the computed value of `prop` from `src` into `dst`.
/// Initial `border-image-*` values are stored as `None` (so styles stay
/// comparable and allocate nothing).
fn initial_border_image_is_none(slot: &mut Option<Arc<BorderImage>>) {
    if slot.as_deref() == Some(&BorderImage::INITIAL) {
        *slot = None;
    }
}

/// Index of a sizing property in [`AnchorStyle::size`].
fn size_slot(p: Prop) -> usize {
    match p {
        Prop::Width => 0,
        Prop::Height => 1,
        Prop::MinWidth => 2,
        Prop::MinHeight => 3,
        Prop::MaxWidth => 4,
        _ => 5,
    }
}

/// Copy one anchor positioning property (`f`) from `src` to `dst`; an
/// all-initial result drops the struct.
fn copy_anchor(
    dst: &mut ComputedStyle,
    src: &ComputedStyle,
    f: impl FnOnce(&mut AnchorStyle, &AnchorStyle),
) {
    if dst.anchor.is_none() && src.anchor.is_none() {
        return;
    }
    let initial;
    let from = match src.anchor.as_deref() {
        Some(a) => a,
        None => {
            initial = AnchorStyle::default();
            &initial
        }
    };
    let slot = dst.anchor.get_or_insert_with(Default::default);
    f(Arc::make_mut(slot), from);
    if **slot == AnchorStyle::default() {
        dst.anchor = None;
    }
}

fn copy_prop(prop: Prop, dst: &mut ComputedStyle, src: &ComputedStyle) {
    use Prop as P;
    let i = side(prop);
    match prop {
        P::Display => {
            dst.display = src.display;
            dst.flow_root = src.flow_root;
            dst.inline_list_item = src.inline_list_item;
        }
        P::Position => dst.position = src.position,
        P::Float => dst.float = src.float,
        P::Clear => dst.clear = src.clear,
        P::BoxSizing => dst.box_sizing = src.box_sizing,
        P::OverflowX => dst.overflow_x = src.overflow_x,
        P::OverflowY => dst.overflow_y = src.overflow_y,
        P::OverscrollBehaviorX => dst.overscroll_x = src.overscroll_x,
        P::OverscrollBehaviorY => dst.overscroll_y = src.overscroll_y,
        P::Visibility => dst.visibility = src.visibility,
        P::Opacity => dst.opacity = src.opacity,
        P::Filter => dst.filter = src.filter.clone(),
        P::BackdropFilter => dst.backdrop_filter = src.backdrop_filter.clone(),
        P::MixBlendMode => dst.mix_blend_mode = src.mix_blend_mode,
        P::ClipPath => dst.clip_path.clone_from(&src.clip_path),
        P::Clip => dst.clip = src.clip,
        P::BorderImageSource
        | P::BorderImageSlice
        | P::BorderImageWidth
        | P::BorderImageOutset
        | P::BorderImageRepeat => {
            let from = src.border_image.as_deref().unwrap_or(&BorderImage::INITIAL);
            let to = Arc::make_mut(
                dst.border_image
                    .get_or_insert_with(|| Arc::new(BorderImage::INITIAL)),
            );
            match prop {
                P::BorderImageSource => to.source.clone_from(&from.source),
                P::BorderImageSlice => {
                    to.slice = from.slice;
                    to.fill = from.fill;
                }
                P::BorderImageWidth => to.width = from.width,
                P::BorderImageOutset => to.outset = from.outset,
                _ => {}
            }
            initial_border_image_is_none(&mut dst.border_image);
        }
        P::ScrollbarWidth => dst.scrollbar_width = src.scrollbar_width,
        P::ZIndex => dst.z_index = src.z_index,
        P::Transform => {
            dst.transform = src.transform;
            dst.transform_matrix.clone_from(&src.transform_matrix);
        }
        // Composed into `transform` (`Builder::finish`).
        P::Translate | P::Rotate | P::Scale => {}
        P::TransformOrigin => dst.transform_origin = src.transform_origin,
        P::BackfaceVisibility => dst.backface_hidden = src.backface_hidden,
        // Combined into `isolate` in `Builder::finish`.
        P::Isolation | P::WillChange => {}
        P::Contain => dst.contain = src.contain,
        P::Top | P::Right | P::Bottom | P::Left => {
            *edge(&mut dst.inset, i) = edge_get(&src.inset, i);
            copy_anchor(dst, src, |d, s| d.inset[i].clone_from(&s.inset[i]));
        }
        P::Width | P::Height | P::MinWidth | P::MinHeight | P::MaxWidth | P::MaxHeight => {
            match prop {
                P::Width => dst.width = src.width,
                P::Height => dst.height = src.height,
                P::MinWidth => dst.min_width = src.min_width,
                P::MinHeight => dst.min_height = src.min_height,
                P::MaxWidth => dst.max_width = src.max_width,
                _ => dst.max_height = src.max_height,
            }
            let k = size_slot(prop);
            copy_anchor(dst, src, |d, s| d.size[k].clone_from(&s.size[k]));
        }
        P::AnchorName => copy_anchor(dst, src, |d, s| d.names.clone_from(&s.names)),
        P::PositionAnchor => copy_anchor(dst, src, |d, s| {
            d.position_anchor.clone_from(&s.position_anchor)
        }),
        P::PositionArea => copy_anchor(dst, src, |d, s| d.area = s.area),
        P::PositionTryFallbacks => copy_anchor(dst, src, |d, s| {
            d.try_fallbacks.clone_from(&s.try_fallbacks)
        }),
        P::PositionTryOrder => copy_anchor(dst, src, |d, s| d.try_order = s.try_order),
        P::AspectRatio => dst.aspect_ratio = src.aspect_ratio,
        P::MarginTop | P::MarginRight | P::MarginBottom | P::MarginLeft => {
            *edge(&mut dst.margin, i) = edge_get(&src.margin, i);
            copy_anchor(dst, src, |d, s| d.margin[i].clone_from(&s.margin[i]));
        }
        P::PaddingTop | P::PaddingRight | P::PaddingBottom | P::PaddingLeft => {
            *edge(&mut dst.padding, i) = edge_get(&src.padding, i)
        }
        P::BorderTopWidth | P::BorderRightWidth | P::BorderBottomWidth | P::BorderLeftWidth => {
            *edge(&mut dst.border_width, i) = edge_get(&src.border_width, i)
        }
        P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle => {
            *edge(&mut dst.border_style, i) = edge_get(&src.border_style, i)
        }
        P::BorderTopColor | P::BorderRightColor | P::BorderBottomColor | P::BorderLeftColor => {
            *edge(&mut dst.border_color, i) = edge_get(&src.border_color, i)
        }
        P::BorderTopLeftRadius
        | P::BorderTopRightRadius
        | P::BorderBottomRightRadius
        | P::BorderBottomLeftRadius => dst.border_radius[i] = src.border_radius[i],
        P::BackgroundColor => dst.background_color = src.background_color,
        P::BackgroundImage => {
            dst.background_image.clone_from(&src.background_image);
            dst.background_layers.clone_from(&src.background_layers);
            dst.background_gradients
                .clone_from(&src.background_gradients);
        }
        P::BoxShadow => dst.box_shadow.clone_from(&src.box_shadow),
        P::TextShadow => dst.text_shadow.clone_from(&src.text_shadow),
        P::ContainerType => dst.container_type = src.container_type,
        P::BackgroundClip => dst.background_clip = src.background_clip,
        P::ContainerName => dst.container_name.clone_from(&src.container_name),
        P::BackgroundPositionX
        | P::BackgroundPositionY
        | P::BackgroundSize
        | P::BackgroundRepeat => copy_geometry(
            prop,
            &mut dst.background_geometry,
            src.background_geometry(),
        ),
        P::MaskImage => {
            dst.mask_image.clone_from(&src.mask_image);
            dst.mask_layers.clone_from(&src.mask_layers);
        }
        P::MaskPositionX | P::MaskPositionY | P::MaskSize | P::MaskRepeat => {
            copy_geometry(prop, &mut dst.mask_geometry, src.mask_geometry())
        }
        P::Color => dst.color = src.color,
        P::FontFamily => dst.font_family = src.font_family.clone(),
        P::FontSize => {
            dst.font_size = src.font_size;
            dst.font_size_fixed = src.font_size_fixed;
        }
        P::FontWeight => dst.font_weight = src.font_weight,
        P::FontStyle => dst.font_style = src.font_style,
        P::LineHeight => dst.line_height = src.line_height,
        P::LetterSpacing => dst.letter_spacing = src.letter_spacing,
        P::WordSpacing => dst.word_spacing = src.word_spacing,
        P::TextAlign => dst.text_align = src.text_align,
        P::TextWrapStyle => dst.text_wrap_style = src.text_wrap_style,
        P::TextBoxTrim => dst.text_box_trim = src.text_box_trim,
        P::TextBoxEdge => dst.text_box_edge = src.text_box_edge,
        P::TextDecorationLine => dst.text_decoration_line = src.text_decoration_line,
        P::TextDecorationColor => dst.text_decoration_color = src.text_decoration_color,
        P::TextDecorationStyle => dst.text_decoration_style = src.text_decoration_style,
        P::TextDecorationThickness => {
            dst.text_decoration_thickness = src.text_decoration_thickness;
        }
        P::TextDecorationSkipInk => dst.text_decoration_ink = src.text_decoration_ink,
        P::TextUnderlineOffset => dst.text_underline_offset = src.text_underline_offset,
        P::TextUnderlinePosition => dst.text_underline_position = src.text_underline_position,
        P::TextTransform => dst.text_transform = src.text_transform,
        P::TextIndent => dst.text_indent = src.text_indent,
        P::WhiteSpace => dst.white_space = src.white_space,
        P::WordBreak => dst.word_break = src.word_break,
        P::LineClamp => dst.line_clamp = src.line_clamp,
        P::OutlineWidth => dst.outline_width = src.outline_width,
        P::OutlineStyle => dst.outline_style = src.outline_style,
        P::OutlineColor => dst.outline_color = src.outline_color,
        P::OutlineOffset => dst.outline_offset = src.outline_offset,
        P::BoxOrient => dst.box_orient_vertical = src.box_orient_vertical,
        P::OverflowWrap => dst.overflow_wrap = src.overflow_wrap,
        P::WhiteSpaceCollapse => {
            dst.white_space = dst
                .white_space
                .with_collapse(src.white_space.with_wrap(true));
        }
        P::TextWrapMode => dst.white_space = dst.white_space.with_wrap(src.white_space.wraps()),
        P::VerticalAlign => dst.vertical_align = src.vertical_align,
        P::ListStyleType => dst.list_style_type = src.list_style_type,
        P::ListStylePosition => dst.list_style_position = src.list_style_position,
        P::ListStyleImage => dst.list_style_image.clone_from(&src.list_style_image),
        P::Cursor => dst.cursor = src.cursor,
        P::PointerEvents => dst.pointer_events = src.pointer_events,
        P::UserSelect => dst.user_select = src.user_select,
        P::FlexDirection => dst.flex_direction = src.flex_direction,
        P::FlexWrap => dst.flex_wrap = src.flex_wrap,
        P::FlexGrow => dst.flex_grow = src.flex_grow,
        P::FlexShrink => dst.flex_shrink = src.flex_shrink,
        P::FlexBasis => dst.flex_basis = src.flex_basis,
        P::Order => dst.order = src.order,
        P::JustifyContent => dst.justify_content = src.justify_content,
        P::AlignContent => dst.align_content = src.align_content,
        P::AlignItems => dst.align_items = src.align_items,
        P::AlignSelf => dst.align_self = src.align_self,
        P::JustifyItems => dst.justify_items = src.justify_items,
        P::JustifySelf => dst.justify_self = src.justify_self,
        P::RowGap => dst.row_gap = src.row_gap,
        P::ColumnGap => {
            dst.column_gap = src.column_gap;
            dst.column_gap_normal = src.column_gap_normal;
        }
        P::ColumnCount => dst.column_count = src.column_count,
        P::ColumnWidth => dst.column_width = src.column_width,
        P::ColumnFill => dst.column_fill_auto = src.column_fill_auto,
        P::ColumnSpan => dst.column_span_all = src.column_span_all,
        P::ColumnRuleWidth => dst.column_rule_width = src.column_rule_width,
        P::ColumnRuleStyle => dst.column_rule_style = src.column_rule_style,
        P::ColumnRuleColor => dst.column_rule_color = src.column_rule_color,
        P::BreakInside => dst.break_inside_avoid = src.break_inside_avoid,
        P::BreakBefore => dst.break_before = src.break_before,
        P::BreakAfter => dst.break_after = src.break_after,
        P::PrintColorAdjust => dst.print_color_adjust_exact = src.print_color_adjust_exact,
        P::GridTemplateColumns => {
            dst.grid_template_columns
                .clone_from(&src.grid_template_columns);
            let names = src
                .grid_template_line_names
                .as_ref()
                .map(|n| n.columns.clone());
            set_line_names(dst, names, None);
        }
        P::GridTemplateRows => {
            dst.grid_template_rows.clone_from(&src.grid_template_rows);
            let names = src
                .grid_template_line_names
                .as_ref()
                .map(|n| n.rows.clone());
            set_line_names(dst, None, names);
        }
        P::GridColumnStart => dst.grid_column_start = src.grid_column_start,
        P::GridColumnEnd => dst.grid_column_end = src.grid_column_end,
        P::GridRowStart => dst.grid_row_start = src.grid_row_start,
        P::GridRowEnd => dst.grid_row_end = src.grid_row_end,
        // Areas also produce line names (kept by the builder).
        P::GridTemplateAreas => {
            dst.grid_template_areas.clone_from(&src.grid_template_areas);
        }
        P::GridAutoFlow => dst.grid_auto_flow = src.grid_auto_flow,
        P::GridAutoColumns => dst.grid_auto_columns.clone_from(&src.grid_auto_columns),
        P::GridAutoRows => dst.grid_auto_rows.clone_from(&src.grid_auto_rows),
        P::BorderCollapse => dst.border_collapse = src.border_collapse,
        P::BorderSpacing => dst.border_spacing = src.border_spacing,
        P::CaptionSide => dst.caption_side = src.caption_side,
        P::TableLayout => dst.table_layout = src.table_layout,
        P::Direction => dst.direction = src.direction,
        P::WritingMode => dst.writing_mode = src.writing_mode,
        P::UnicodeBidi => dst.unicode_bidi = src.unicode_bidi,
        P::Content => dst.content.clone_from(&src.content),
        P::CounterReset => dst.counter_reset.clone_from(&src.counter_reset),
        P::CounterIncrement => dst.counter_increment.clone_from(&src.counter_increment),
        P::CounterSet => dst.counter_set.clone_from(&src.counter_set),
        P::ColorScheme => {
            dst.color_scheme = src.color_scheme;
            dst.color_scheme_spec = src.color_scheme_spec;
        }
        P::Appearance => dst.appearance = src.appearance,
        P::AccentColor => dst.accent_color = src.accent_color,
        P::CaretColor => dst.caret_color = src.caret_color,
        P::TextFillColor => dst.text_fill_color = src.text_fill_color,
        P::ObjectFit => dst.object_fit = src.object_fit,
        P::ObjectPosition => dst.object_position = src.object_position,
        P::TextOverflow => dst.text_overflow = src.text_overflow,
        P::Fill => dst.fill = src.fill,
        P::Stroke => dst.stroke = src.stroke,
        P::StrokeWidth => dst.stroke_width = src.stroke_width,
        // Consumed by the animation layer, not computed.
        P::AnimationName
        | P::AnimationDuration
        | P::AnimationDelay
        | P::AnimationIterationCount
        | P::AnimationDirection
        | P::AnimationFillMode
        | P::AnimationTimingFunction
        | P::TransitionProperty
        | P::TransitionDuration
        | P::TransitionDelay
        | P::TransitionTimingFunction => {}
    }
    // Non-legacy color spaces (`color(…)`, `oklch(…)`) and named grid
    // lines follow the computed color/line they belong to.
    if let Some(slot) = color_slot(prop) {
        dst.set_color_origin(slot, src.color_origin(slot));
    }
    if let Some(i) = grid_name_slot(prop) {
        dst.set_grid_line_name(i, src.grid_line_name(i).cloned());
    }
}

/// The color property a longhand sets, for its [`ColorSlot`].
fn color_slot(prop: Prop) -> Option<ColorSlot> {
    use Prop as P;
    Some(match prop {
        P::Color => ColorSlot::Color,
        P::BackgroundColor => ColorSlot::BackgroundColor,
        P::BorderTopColor => ColorSlot::BorderTop,
        P::BorderRightColor => ColorSlot::BorderRight,
        P::BorderBottomColor => ColorSlot::BorderBottom,
        P::BorderLeftColor => ColorSlot::BorderLeft,
        P::OutlineColor => ColorSlot::OutlineColor,
        P::TextDecorationColor => ColorSlot::TextDecorationColor,
        P::ColumnRuleColor => ColorSlot::ColumnRuleColor,
        P::AccentColor => ColorSlot::AccentColor,
        P::CaretColor => ColorSlot::CaretColor,
        P::TextFillColor => ColorSlot::TextFillColor,
        _ => return None,
    })
}

/// Index (row-start, row-end, column-start, column-end) of a grid line
/// longhand, for [`GridLineName`](lumen_common::style::GridLineName).
fn grid_name_slot(prop: Prop) -> Option<usize> {
    use Prop as P;
    Some(match prop {
        P::GridRowStart => 0,
        P::GridRowEnd => 1,
        P::GridColumnStart => 2,
        P::GridColumnEnd => 3,
        _ => return None,
    })
}

/// An element's running animations and transition items.
type MotionLists = (Option<Arc<[AnimationRun]>>, Option<Arc<[TransitionItem]>>);

/// Winning declaration per longhand.
type Winners<'m> = [Option<Winner<'m>>; PROP_COUNT];

/// Animation and transition longhands whose winner has `var()`: its value, or
/// `None` when invalid.
struct MotionValues(Vec<(Prop, Option<Value>)>);

impl MotionValues {
    fn set<'w>(&'w self, winners: &mut Winners<'w>) {
        for (prop, value) in &self.0 {
            let slot = &mut winners[*prop as usize];
            *slot = slot
                .zip(value.as_ref())
                .map(|((_, origin, decl), value)| (value, origin, decl));
        }
    }
}

/// An animation of the element being styled.
struct Playing {
    frames: Arc<[Keyframe]>,
    /// Its place in the keyframes; `None`: no effect now.
    at: Option<f32>,
    /// Between keyframes that say nothing else.
    easing: TimingFunction,
    /// Of a CSS animation.
    name: Option<Arc<str>>,
    /// What it reaches is known ([`Effect`]).
    known: bool,
}

/// Properties without computed interpolation that layout does not depend
/// on.
const PAINTED: [Prop; 18] = [
    Prop::BackgroundPositionX,
    Prop::BackgroundPositionY,
    Prop::BackgroundSize,
    Prop::BackgroundImage,
    Prop::BorderTopLeftRadius,
    Prop::BorderTopRightRadius,
    Prop::BorderBottomRightRadius,
    Prop::BorderBottomLeftRadius,
    Prop::BoxShadow,
    Prop::ClipPath,
    Prop::Filter,
    Prop::BackdropFilter,
    Prop::Fill,
    Prop::Stroke,
    Prop::OutlineColor,
    Prop::OutlineWidth,
    Prop::MaskPositionX,
    Prop::MaskPositionY,
];

/// A winning declaration: its value, origin and itself.
type Winner<'m> = (&'m Value, u8, &'m Decl);

/// Cascade `matched` (already in ascending origin/specificity/order) for
/// origins `< origin_limit`.
/// `flow`: the element's, where it is not horizontal left-to-right text.
fn cascade<'m>(matched: &[Matched<'m>], origin_limit: u8, flow: Option<Flow>) -> Winners<'m> {
    let mut w: Winners<'m> = [None; PROP_COUNT];
    let slot = |d: &Decl| match flow {
        Some(flow) if d.flow => d.prop.in_flow(flow) as usize,
        _ => d.prop as usize,
    };
    let goes_back = |v: &Value| matches!(v, Value::Wide(Wide::RevertLayer));
    let mut any_back = false;
    for m in matched.iter().filter(|m| m.origin < origin_limit) {
        for d in m.block.decls.iter().filter(|d| !d.important) {
            any_back |= goes_back(&d.value);
            w[slot(d)] = Some((&d.value, m.origin, d));
        }
    }
    // Important declarations: reverse origin order (UA important wins), and
    // within one origin unlayered declarations first (they lose), then the
    // layers latest-declared first, so the earliest-declared layer ends
    // last and wins.
    if matched
        .iter()
        .any(|m| m.origin < origin_limit && m.block.decls.iter().any(|d| d.important))
    {
        for origin in (0..origin_limit).rev() {
            for m in important_order(matched, origin) {
                for d in m.block.decls.iter().filter(|d| d.important) {
                    any_back |= goes_back(&d.value);
                    w[slot(d)] = Some((&d.value, m.origin, d));
                }
            }
        }
    }
    if !any_back {
        return w;
    }
    // `revert-layer`: what wins without the layer that says so (each is
    // looked at once).
    let mut without: Vec<((u8, u32), Winners<'m>)> = Vec::new();
    for (at, winner) in w.iter_mut().enumerate() {
        let Some((value, _, decl)) = *winner else {
            continue;
        };
        if !goes_back(value) {
            continue;
        }
        let holds = |m: &&Matched<'m>| {
            m.block
                .decls
                .as_ptr_range()
                .contains(&std::ptr::from_ref(decl))
        };
        *winner = matched.iter().find(holds).and_then(|m| {
            let layer = (m.origin, m.rank);
            if let Some((_, below)) = without.iter().find(|(l, _)| *l == layer) {
                return below[at];
            }
            let others = matched.iter().filter(|m| (m.origin, m.rank) != layer);
            let others: Vec<Matched<'m>> = others.copied().collect();
            let below = cascade(&others, origin_limit, flow);
            without.push((layer, below));
            below[at]
        });
    }
    w
}

/// `matched` entries of `origin` in `!important` order: unlayered ones
/// first (they lose), then the layers from the latest-declared to the
/// earliest (which wins); rules keep their cascade order within a layer.
/// The inline `style` block (rank 1, last in `matched`) ends up last.
fn important_order<'x, 'm>(matched: &'x [Matched<'m>], origin: u8) -> Vec<&'x Matched<'m>> {
    let mut v: Vec<&Matched<'m>> = matched.iter().filter(|m| m.origin == origin).collect();
    v.sort_by_key(|m| (m.rank != 0, std::cmp::Reverse(m.rank)));
    v
}

/// Properties whose user or author value turns a control's native look off.
const NATIVE_LOOK_PROPS: [Prop; 18] = [
    Prop::BorderTopWidth,
    Prop::BorderRightWidth,
    Prop::BorderBottomWidth,
    Prop::BorderLeftWidth,
    Prop::BorderTopStyle,
    Prop::BorderRightStyle,
    Prop::BorderBottomStyle,
    Prop::BorderLeftStyle,
    Prop::BorderTopColor,
    Prop::BorderRightColor,
    Prop::BorderBottomColor,
    Prop::BorderLeftColor,
    Prop::BorderTopLeftRadius,
    Prop::BorderTopRightRadius,
    Prop::BorderBottomRightRadius,
    Prop::BorderBottomLeftRadius,
    Prop::BackgroundColor,
    Prop::BackgroundImage,
];

/// Properties others depend on, applied first in this order.
const FIRST: [Prop; 7] = [
    Prop::ColorScheme,
    Prop::FontFamily,
    Prop::FontStyle,
    Prop::FontWeight,
    Prop::FontSize,
    // `lh` uses the element's line height.
    Prop::LineHeight,
    Prop::Color,
];

/// Replace the column and/or row line names of `s` (`None` keeps an axis).
fn set_line_names(
    s: &mut ComputedStyle,
    columns: Option<Vec<(Arc<str>, i16)>>,
    rows: Option<Vec<(Arc<str>, i16)>>,
) {
    let old = s.grid_template_line_names.take();
    let (old_c, old_r) = old.map_or_else(Default::default, |n| {
        let n = Arc::unwrap_or_clone(n);
        (n.columns, n.rows)
    });
    let names = lumen_common::style::TemplateLineNames {
        columns: columns.unwrap_or(old_c),
        rows: rows.unwrap_or(old_r),
    };
    s.grid_template_line_names =
        (!names.columns.is_empty() || !names.rows.is_empty()).then(|| Arc::new(names));
}

/// Used color scheme for a `color-scheme` value and the user preference.
fn used_scheme(spec: SchemeSpec, preferred: ColorScheme) -> ColorScheme {
    match (spec.light, spec.dark) {
        (_, true) if preferred == ColorScheme::Dark => ColorScheme::Dark,
        (false, true) => ColorScheme::Dark,
        _ => ColorScheme::Light,
    }
}

/// The plain value of an anchor-dependent length where anchor functions
/// do not apply: a lone reference's fallback, else `auto`.
fn plain_fallback(a: &AnchorLength) -> LengthPercentageAuto {
    a.plain_fallback()
        .map_or(LengthPercentageAuto::Auto, |c| lin_to_lpa(c.into()))
}

/// [`lin_to_lpa`] without `auto` (translations).
fn lin_to_lp(l: Lin) -> LengthPercentage {
    match lin_to_lpa(l) {
        LengthPercentageAuto::Px(v) => LengthPercentage::Px(v),
        LengthPercentageAuto::Percent(p) => LengthPercentage::Percent(p),
        LengthPercentageAuto::Calc(c) => LengthPercentage::Calc(c),
        _ => LengthPercentage::ZERO,
    }
}

/// `Lin` → computed `<length-percentage> | auto` (clamps that can never bind
/// for a non-negative basis are dropped).
fn lin_to_lpa(mut l: Lin) -> LengthPercentageAuto {
    if l.min.is_nan() {
        return LengthPercentageAuto::Calc(l.calc());
    }
    if l.pct >= 0.0 && l.min <= l.px {
        l.min = f32::NEG_INFINITY;
    }
    if l.pct <= 0.0 && l.max >= l.px {
        l.max = f32::INFINITY;
    }
    if l.pct == 0.0 {
        return LengthPercentageAuto::Px(l.resolve(0.0));
    }
    if !l.is_clamped() && l.px == 0.0 {
        return LengthPercentageAuto::Percent(l.pct);
    }
    LengthPercentageAuto::Calc(l.calc())
}

impl<'b, 'a> Builder<'b, 'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        parent: &'b ComputedStyle,
        is_root: bool,
        ctx: &'b Ctx<'a>,
        customs: &'b CustomMap,
        id: NodeId,
        el: &'b ElementData,
        pseudo: Option<PseudoElement>,
        parent_grid: Option<&'b GridNames>,
        cq: Option<(f32, f32)>,
    ) -> Self {
        let zoom_above = parent.zoom();
        let parent = parent.plain();
        let mut s = ComputedStyle::inherit_from(parent);
        s.border_width = Edges::all(3.0);
        s.inert |= el.has_attr("inert");
        if let Some(lang) = el.attr("lang") {
            s.font_script = lumen_common::text::FontScript::of_lang(lang);
        }
        if is_root {
            // Inherited from here by every element (web fonts).
            s.font_scope = ctx.doc.font_scope;
        }
        Builder {
            parent,
            zoom_above,
            is_root,
            ctx,
            customs,
            id,
            el,
            pseudo,
            parent_grid,
            s,
            f: Flags {
                border_color_current: [true; 4],
                outline_color_current: true,
                deco_color_current: true,
                rows: None,
                cols: None,
                areas: None,
                gradient: None,
                image_extras: None,
                image_density: 1.0,
                bg_lists: [None, None, None, None],
                transform_parts: [None, None, None, None],
                motion_parts: [None, None, None, None],
                motion_transform: None,
                isolate_parts: [false; 3],
                stretch: [false; 6],
            },
            used_attr: Cell::new(false),
            cq,
            only_colors: false,
            keep: false,
            before: None,
            values: None,
        }
    }

    /// Length context for the element's own properties ([`Ctx::len_ctx`]
    /// with the style computed so far).
    fn lctx_for(&self, spec: &LenSpec) -> LenCtx {
        self.ctx.len_ctx(&self.s, self.is_root, self.cq, spec)
    }

    /// Reference px sizes for `cq` length units in `spec`. Marks the
    /// document as using container queries so layout feeds the measured
    /// container sizes back and re-styles once.
    fn cq_units(&self, spec: &LenSpec) -> (f32, f32) {
        let (vw, vh) = (
            self.ctx.media.viewport.width,
            self.ctx.media.viewport.height,
        );
        if !spec.uses_cq_units() {
            return (vw, vh);
        }
        self.ctx.asks_size();
        self.cq.unwrap_or((vw, vh))
    }

    /// The final keyframe blocks of the element's finished animations.
    fn settled_animations(&self, w: &Winners<'_>) -> Vec<&'a DeclBlock> {
        let list = |p: Prop| match w[p as usize] {
            Some((Value::Anim(l), ..)) => Some(&**l),
            _ => None,
        };
        let lists = crate::keyframes::AnimLists {
            names: list(Prop::AnimationName),
            counts: list(Prop::AnimationIterationCount),
            directions: list(Prop::AnimationDirection),
            fills: list(Prop::AnimationFillMode),
        };
        if lists.names.is_none() || self.ctx.keyframes.is_empty() {
            return Vec::new();
        }
        let motion = self.ctx.motion.borrow();
        crate::keyframes::settled_blocks(
            &lists,
            |name| self.ctx.keyframes.get(name).copied(),
            |name| motion.running(self.subject(), name),
        )
    }
    fn build(mut self, matched: &[Matched<'_>]) -> (ComputedStyle, Option<GridNames>, f32) {
        self.build_only(matched);
        self.finish()
    }

    /// The element's `zoom` times those of its ancestors.
    fn zoom(&self) -> f32 {
        let own = self.s.property_text("zoom").and_then(|t| t.parse().ok());
        self.zoom_above * own.filter(|z: &f32| *z > 0.0).unwrap_or(1.0)
    }

    /// The element's running animations and transition items (for the
    /// page's `animation*`/`transition*` events).
    fn motion_lists(&self, w: &Winners<'_>) -> MotionLists {
        let list = |p: Prop| match w[p as usize] {
            Some((Value::Anim(l), ..)) => Some(&**l),
            _ => None,
        };
        let at = |l: Option<&[Box<str>]>, i: usize, default: f32| -> f32 {
            match l {
                Some(l) if !l.is_empty() => match &*l[i % l.len()] {
                    "infinite" => f32::INFINITY,
                    v => v.parse().unwrap_or(default),
                },
                _ => default,
            }
        };
        let animations = list(Prop::AnimationName).and_then(|names| {
            let (durs, delays, counts) = (
                list(Prop::AnimationDuration),
                list(Prop::AnimationDelay),
                list(Prop::AnimationIterationCount),
            );
            let (dirs, fills, timings) = (
                list(Prop::AnimationDirection),
                list(Prop::AnimationFillMode),
                list(Prop::AnimationTimingFunction),
            );
            let runs: Vec<AnimationRun> = names
                .iter()
                .enumerate()
                .filter(|(_, n)| &***n != "none" && self.ctx.keyframes.contains_key(&***n))
                .map(|(i, n)| AnimationRun {
                    name: Arc::from(&**n),
                    duration: at(durs, i, 0.0).max(0.0),
                    delay: at(delays, i, 0.0),
                    iterations: at(counts, i, 1.0).max(0.0),
                    direction: AnimationDirection::from_css(nth(dirs, i, "normal"))
                        .unwrap_or_default(),
                    fill: AnimationFillMode::from_css(nth(fills, i, "none")).unwrap_or_default(),
                    timing: TimingFunction::from_css(nth(timings, i, "ease")).unwrap_or_default(),
                    paused: false,
                    drive: None,
                })
                .collect();
            (!runs.is_empty()).then(|| runs.into())
        });
        // Without `transition-property` every property transitions.
        let every = [Box::from("all")];
        let props = list(Prop::TransitionProperty)
            .or_else(|| list(Prop::TransitionDuration).map(|_| &every[..]));
        let transitions = props.and_then(|props| {
            let (durs, delays, timings) = (
                list(Prop::TransitionDuration),
                list(Prop::TransitionDelay),
                list(Prop::TransitionTimingFunction),
            );
            // Items without a duration start nothing (`0s` with a delay
            // holds the change back), but let what runs go on.
            let runs = self.ctx.motion.borrow().trans.contains_key(&self.subject());
            let items: Vec<TransitionItem> = props
                .iter()
                .enumerate()
                .map(|(i, p)| TransitionItem {
                    property: Arc::from(&**p),
                    duration: at(durs, i, 0.0),
                    delay: at(delays, i, 0.0),
                    timing: TimingFunction::from_css(nth(timings, i, "ease")).unwrap_or_default(),
                    discrete: false,
                })
                .filter(|t| runs || t.duration.max(0.0) + t.delay > 0.0)
                .filter(|t| &*t.property != "none")
                .collect();
            (!items.is_empty()).then(|| items.into())
        });
        (animations, transitions)
    }

    /// The element's flow, if `matched` has flow-relative declarations and
    /// it is not horizontal left-to-right text.
    fn flow_of(&mut self, matched: &[Matched<'_>]) -> Option<Flow> {
        if !matched.iter().any(|m| m.block.flow) {
            return None;
        }
        if !matched.iter().any(|m| m.block.sets_flow) && self.parent.flow() == Flow::default() {
            return None;
        }
        // What the two properties come to, applied ahead of their turn.
        let w = cascade(matched, 3, None);
        for prop in [Prop::Direction, Prop::WritingMode] {
            let Some((value, ..)) = w[prop as usize] else {
                continue;
            };
            let resolved = match value {
                Value::Unparsed(u) => self.resolve_unparsed(prop, u, &mut Vec::new()),
                _ => None,
            };
            match resolved.as_ref().unwrap_or(value) {
                Value::Wide(w) => self.apply_wide(prop, *w),
                Value::Unparsed(_) => {}
                v => self.apply(prop, v),
            }
        }
        Some(self.s.flow()).filter(|f| *f != Flow::default())
    }

    /// The animation layer reads its lists off the winners: what those with
    /// `var()` come to.
    fn motion_values(&self, w: &Winners<'_>) -> MotionValues {
        let mut cache = Vec::new();
        let longhands = ANIMATION_LONGHANDS.iter().chain(&TRANSITION_LONGHANDS);
        MotionValues(
            longhands
                .filter_map(|&prop| match w[prop as usize] {
                    Some((Value::Unparsed(u), _, decl)) => {
                        Some((prop, self.resolve_unparsed(decl.prop, u, &mut cache)))
                    }
                    _ => None,
                })
                .collect(),
        )
    }

    fn build_only(&mut self, matched: &[Matched<'_>]) {
        #[cfg(test)]
        BUILT.with(|c| c.set(c.get() + 1));
        let flow = self.flow_of(matched);
        let mut first = cascade(matched, 3, flow);
        let motion = self.motion_values(&first);
        motion.set(&mut first);
        (self.s.animations, self.s.transitions) = self.motion_lists(&first);
        // Finished CSS animations that fill forwards: their final keyframes
        // form the animation origin (above normal declarations, below
        // `!important` ones; `keyframes.rs`).
        let settled = self.settled_animations(&first);
        // So do the running ones with what only mixes as specified.
        let playing = self.playing();
        let unknown = |name: &str| !self.ctx.keyframes.contains_key(name);
        if self.ctx.motion.borrow().has_empty(self.subject(), &unknown) {
            let mut motion = self.ctx.motion.borrow_mut();
            motion.set_empty(self.subject(), &unknown);
        }
        let mixed_blocks: Vec<DeclBlock> = playing
            .iter()
            .filter_map(|p| self.mixed_block(p, &first, matched))
            .collect();
        let extended: Vec<Matched<'_>>;
        let winners = if settled.is_empty() && mixed_blocks.is_empty() {
            first
        } else {
            extended = matched
                .iter()
                .copied()
                .chain(
                    settled
                        .iter()
                        .copied()
                        .chain(&mixed_blocks)
                        .map(|block| Matched {
                            block,
                            origin: AUTHOR,
                            rank: 0,
                        }),
                )
                .collect();
            let mut winners = cascade(&extended, 3, flow);
            motion.set(&mut winners);
            winners
        };
        let own_blocks = settled
            .iter()
            .copied()
            .chain(&mixed_blocks)
            .map(|block| Matched {
                block,
                origin: AUTHOR,
                rank: 0,
            });
        let mut shorthand_cache: Vec<(*const Unparsed, Option<Expanded>)> = Vec::new();
        let order = FIRST
            .into_iter()
            .chain(ALL_PROPS.iter().copied().filter(|p| !FIRST.contains(p)));
        for prop in order {
            if prop == Prop::LineHeight {
                self.generic_font_size(matches!(
                    winners[Prop::FontSize as usize],
                    Some((Value::Number(_), ..))
                ));
            }
            let Some((value, origin, decl)) = winners[prop as usize] else {
                continue;
            };
            let mut owned: Option<Value> = None;
            let mut value = value;
            if let Value::Wide(Wide::Revert) = value {
                // Roll back to the cascade of the lower origins.
                match (origin > 0)
                    .then(|| cascade(matched, origin, flow)[prop as usize])
                    .flatten()
                {
                    Some((v, ..)) if !matches!(v, Value::Wide(Wide::Revert)) => value = v,
                    _ => {
                        self.apply_wide(prop, Wide::Unset);
                        continue;
                    }
                }
            }
            if let Value::Unparsed(u) = value {
                owned = Some(
                    self.resolve_unparsed(decl.prop, u, &mut shorthand_cache)
                        .unwrap_or(Value::Wide(Wide::Unset)),
                );
            }
            let v = owned.as_ref().unwrap_or(value);
            match v {
                Value::Wide(w) => {
                    let w = match *w {
                        Wide::Revert | Wide::RevertLayer => Wide::Unset,
                        w => w,
                    };
                    self.apply_wide(prop, w);
                }
                v => self.apply(prop, v),
            }
            // `inline-start` is parsed as `left`.
            if decl.flow && self.s.direction == Direction::Rtl {
                match prop {
                    Prop::Float => {
                        self.s.float = match self.s.float {
                            Float::Left => Float::Right,
                            Float::Right => Float::Left,
                            Float::None => Float::None,
                        }
                    }
                    Prop::Clear => {
                        self.s.clear = match self.s.clear {
                            Clear::Left => Clear::Right,
                            Clear::Right => Clear::Left,
                            c => c,
                        }
                    }
                    _ => {}
                }
            }
        }
        self.motion_texts(&winners);
        // (Animations and what they leave of the cascade.)
        let mixed: Vec<Matched<'_>>;
        let others = if playing.is_empty() && settled.is_empty() {
            matched
        } else {
            mixed = matched.iter().copied().chain(own_blocks).collect();
            &mixed
        };
        self.apply_others(others);
        self.row_rule();
        self.s.inert |= self
            .s
            .property_text("interactivity")
            .is_some_and(|t| &**t == "inert");
        self.font_settings();
        self.drive_animations(&winners);
        self.pause_animations(&winners);
        self.transition_behaviors(&winners);
        self.mask_layers();
        // Chrome's `LayoutTheme::IsControlStyled`: an author border,
        // border radius or background turns the native look off.
        self.s.native_frame = self.s.appearance == Appearance::Auto
            && !NATIVE_LOOK_PROPS
                .iter()
                .any(|&p| matches!(winners[p as usize], Some((_, origin, _)) if origin > 0));
        if self.keep {
            self.before = Some(Box::new((self.s.clone(), self.f.clone())));
        }
        self.apply_motion(&playing);
    }

    /// `animation-play-state`.
    fn pause_animations(&mut self, w: &Winners<'_>) {
        let states = self.s.property_text("animation-play-state");
        let (Some(runs), Some(states)) = (&self.s.animations, states) else {
            return;
        };
        let Some((Value::Anim(names), ..)) = w[Prop::AnimationName as usize] else {
            return;
        };
        let states: Vec<&str> = states.split(',').map(str::trim).collect();
        if !states.contains(&"paused") {
            return;
        }
        let mut runs: Vec<AnimationRun> = runs.to_vec();
        for run in &mut runs {
            let k = names.iter().position(|n| **n == *run.name).unwrap_or(0);
            run.paused = states[k % states.len()] == "paused";
        }
        self.s.animations = Some(runs.into());
    }

    /// `transition-behavior`.
    fn transition_behaviors(&mut self, w: &Winners<'_>) {
        let behaviors = self.s.property_text("transition-behavior");
        let (Some(items), Some(behaviors)) = (&self.s.transitions, behaviors) else {
            return;
        };
        let behaviors: Vec<&str> = behaviors.split(',').map(str::trim).collect();
        if !behaviors.contains(&"allow-discrete") {
            return;
        }
        let names: &[Box<str>] = match w[Prop::TransitionProperty as usize] {
            Some((Value::Anim(l), ..)) => l,
            _ => &[],
        };
        let mut items: Vec<TransitionItem> = items.to_vec();
        for item in &mut items {
            let k = names
                .iter()
                .position(|n| **n == *item.property)
                .unwrap_or(0);
            item.discrete = behaviors[k % behaviors.len()] == "allow-discrete";
        }
        self.s.transitions = Some(items.into());
    }

    fn subject(&self) -> Subject {
        Subject {
            node: self.id,
            pseudo: self.pseudo,
        }
    }

    /// The running animations that have an effect now, from the lowest.
    fn playing(&self) -> Vec<Playing> {
        let motion = self.ctx.motion.borrow();
        if motion.is_empty() {
            return Vec::new();
        }
        let named = self.s.animations.as_deref().unwrap_or(&[]);
        let anims = motion.anims.get(&self.subject()).into_iter().flatten();
        let css = anims.filter_map(|a| {
            named.iter().find(|r| r.name == a.name)?;
            Some(Playing {
                frames: self.ctx.keyframes.get(&*a.name)?.frames.clone(),
                at: a.progress(motion.now),
                easing: a.timing,
                name: Some(a.name.clone()),
                known: a.effect.is_some(),
            })
        });
        let scripted = motion.scripted.get(&self.subject()).into_iter().flatten();
        let scripted = scripted.map(|s| Playing {
            frames: s.frames.clone(),
            at: s.progress(motion.now),
            easing: TimingFunction::Linear,
            name: None,
            known: s.run.effect.is_some(),
        });
        css.chain(scripted).collect()
    }

    /// What `playing` sets of the properties without computed
    /// interpolation, by the cascade `w` without it.
    fn mixed_block(
        &self,
        playing: &Playing,
        w: &Winners<'_>,
        matched: &[Matched<'_>],
    ) -> Option<DeclBlock> {
        let p = playing.at?;
        let mut block = DeclBlock::default();
        for prop in crate::mix::declared(&playing.frames) {
            if motion_prop_for(prop).is_some() {
                continue;
            }
            let css = playing.name.is_some();
            let Some(step) = crate::mix::step(&playing.frames, prop, p, playing.easing, css) else {
                continue;
            };
            let own = || match w[prop as usize] {
                Some((value, ..)) => self.specified(prop, value),
                None => self.specified(prop, &Value::Wide(Wide::Unset)),
            };
            let (current, scheme) = (self.parent.color, self.parent.color_scheme);
            let at = |v: Option<(&Value, bool)>| match v {
                Some((v, add)) => {
                    let v = self.specified(prop, v)?;
                    if !add {
                        return Some(v);
                    }
                    let under = own();
                    under
                        .and_then(|u| crate::mix::mix(&u, &v, Share::SUM, current, scheme))
                        .or(Some(v))
                }
                None => own(),
            };
            let (from, to) = (at(step.from), at(step.to));
            let mixed = match (&from, &to) {
                (Some(a), Some(b)) => crate::mix::mix(a, b, step.t.into(), current, scheme),
                _ => None,
            };
            let hidden = |v: &Option<Value>| matches!(v, Some(Value::Display(Display::None, _)));
            let value = mixed.or(match step.t {
                // (Shown all along when either end is.)
                t if t > 0.0 && t < 1.0 && hidden(&from) => to,
                t if t > 0.0 && t < 1.0 && hidden(&to) => from,
                t if t < 0.5 => from,
                _ => to,
            });
            if let Some(value) = value {
                block.push(prop, value);
            }
        }
        for i in crate::mix::declared_others(&playing.frames) {
            let name = crate::other::OTHERS[usize::from(i)].name;
            let of = |b| other_value(b, i);
            let css = playing.name.is_some();
            let step = crate::mix::step_of(&playing.frames, of, p, playing.easing, css);
            let Some(step) = step else {
                continue;
            };
            let own = || other_winner(matched, i).map(|d| &d.value);
            let inherited = crate::other::OTHERS[usize::from(i)].inherited;
            let text = |v: Option<&OtherValue>| match v {
                Some(OtherValue::Text(t, _)) => Ok(Some(t.clone())),
                Some(OtherValue::Wide(w)) => {
                    let inherit = *w == Wide::Inherit || *w != Wide::Initial && inherited;
                    let parent = inherit.then(|| self.parent.property_text(name).cloned());
                    Ok(parent.flatten())
                }
                None => Ok(None),
                _ => Err(()),
            };
            // A keyframe's value as declared, and as text if it is known.
            let end = |v: Option<(&OtherValue, bool)>| match v {
                None => (own().cloned(), text(own())),
                Some((v, false)) => (Some(v.clone()), text(Some(v))),
                Some((v, true)) => {
                    let sum = text(own()).and_then(|a| {
                        let b = text(Some(v))?;
                        crate::mix::mix_texts(name, a.as_deref(), b.as_deref(), Share::SUM)
                            .ok_or(())
                    });
                    match sum {
                        Ok(sum) => {
                            let sum: Arc<str> = sum.into();
                            (Some(OtherValue::Text(sum.clone(), None)), Ok(Some(sum)))
                        }
                        Err(()) => (Some(v.clone()), text(Some(v))),
                    }
                }
            };
            let ((from, a), (to, b)) = (end(step.from), end(step.to));
            let mixed = match (a, b) {
                (Ok(a), Ok(b)) => {
                    crate::mix::mix_texts(name, a.as_deref(), b.as_deref(), step.t.into())
                }
                _ => None,
            };
            let value = match mixed {
                Some(t) => Some(OtherValue::Text(t.into(), None)),
                None => {
                    if step.t < 0.5 {
                        from
                    } else {
                        to
                    }
                }
            };
            block.others.push(OtherDecl {
                target: OtherTarget::One(i),
                important: false,
                value: value.unwrap_or(OtherValue::Wide(Wide::Unset)),
            });
        }
        (!block.is_empty()).then_some(block)
    }

    /// `value` with its `var()`s and CSS-wide keywords replaced (as far as
    /// something mixes with them); `None`: invalid.
    fn specified(&self, prop: Prop, value: &Value) -> Option<Value> {
        let value = match value {
            Value::Unparsed(u) => self.resolve_unparsed(prop, u, &mut Vec::new())?,
            value => value.clone(),
        };
        let Value::Wide(w) = value else {
            return Some(value);
        };
        let inherit = w == Wide::Inherit || w != Wide::Initial && prop.inherited();
        let known = if inherit {
            match prop {
                Prop::FontWeight => Some(Value::FontWeight(WeightSpec::Abs(
                    self.parent.font_weight.0,
                ))),
                _ => None,
            }
        } else {
            crate::mix::initial(prop)
        };
        Some(known.unwrap_or(Value::Wide(w)))
    }

    /// What drives the animations with an `animation-timeline`.
    fn drive_animations(&mut self, w: &Winners<'_>) {
        use lumen_common::timeline::{Drive, Edge, Timeline};
        let (Some(runs), Some(timelines)) = (
            &self.s.animations,
            self.s.property_text("animation-timeline"),
        ) else {
            return;
        };
        let list = |text: Option<&Arc<str>>| -> Vec<String> {
            let text = text.map_or("", |t| &**t);
            let parts = crate::cssom_value::split_top(text, ',').into_iter();
            parts.map(|p| p.trim().to_owned()).collect()
        };
        let timelines = list(Some(timelines));
        let starts = list(self.s.property_text("animation-range-start"));
        let ends = list(self.s.property_text("animation-range-end"));
        let Some((Value::Anim(names), ..)) = w[Prop::AnimationName as usize] else {
            return;
        };
        let mut runs: Vec<AnimationRun> = runs.to_vec();
        for run in &mut runs {
            let k = names.iter().position(|n| **n == *run.name).unwrap_or(0);
            let nth = |l: &[String]| l.get(k % l.len().max(1)).cloned().unwrap_or_default();
            run.drive = Timeline::parse(&nth(&timelines)).map(|timeline| {
                Arc::new(Drive {
                    timeline,
                    start: Edge::parse(&nth(&starts), false),
                    end: Edge::parse(&nth(&ends), true),
                })
            });
        }
        self.s.animations = Some(runs.into());
    }

    /// Every layer of a `mask` that one image does not describe.
    fn mask_layers(&mut self) {
        use lumen_common::style::{LayerBox, MaskComposite, MaskLayer};
        self.s.mask_layers = None;
        if self.s.mask_image.is_none() || self.s.texts.is_none() {
            return;
        }
        let list = |s: &ComputedStyle, name: &str| -> Vec<String> {
            let text = s.property_text(name).map_or("", |t| &**t);
            let parts = crate::cssom_value::split_top(text, ',').into_iter();
            parts.filter(|p| !p.is_empty()).map(str::to_owned).collect()
        };
        let lists = [
            (Prop::MaskImage, "mask-image"),
            (Prop::MaskPositionX, "mask-position-x"),
            (Prop::MaskPositionY, "mask-position-y"),
            (Prop::MaskSize, "mask-size"),
            (Prop::MaskRepeat, "mask-repeat"),
        ]
        .map(|(p, name)| (p, list(&self.s, name)));
        let boxes = |name| {
            let of = |t: String| match &*t {
                "padding-box" => LayerBox::Padding,
                "content-box" => LayerBox::Content,
                _ => LayerBox::Border,
            };
            list(&self.s, name).into_iter().map(of).collect::<Vec<_>>()
        };
        let (origins, clips) = (boxes("mask-origin"), boxes("mask-clip"));
        let mut composites = list(&self.s, "mask-composite");
        if composites.is_empty() {
            composites = list(&self.s, "-webkit-mask-composite");
        }
        let count = lists[0].1.len().max(1);
        if count == 1 && origins.iter().chain(&clips).all(|b| *b == LayerBox::Border) {
            return;
        }
        // Each layer's part of the lists, computed like a value of its own.
        let kept = (
            self.s.mask_image.clone(),
            self.s.mask_geometry.clone(),
            self.s.texts.clone(),
        );
        let mut layers = Vec::with_capacity(count.min(16));
        for k in 0..count.min(16) {
            for (prop, items) in &lists {
                if items.is_empty() {
                    continue;
                }
                let name = PropName::Long(*prop);
                let ctx = ValueCtx {
                    base: Some(self.ctx.base),
                };
                for (p, v) in parse_value_text(name, &items[k % items.len()], &ctx)
                    .into_iter()
                    .flatten()
                {
                    self.apply(p, &v);
                }
            }
            let nth = |l: &[LayerBox]| l.get(k % l.len().max(1)).copied().unwrap_or_default();
            layers.push(MaskLayer {
                image: self.s.mask_image.clone(),
                geometry: *self.s.mask_geometry(),
                origin: nth(&origins),
                clip: nth(&clips),
                composite: match composites.get(k % composites.len().max(1)).map(|c| &**c) {
                    Some("subtract" | "source-out") => MaskComposite::Subtract,
                    Some("intersect" | "source-in") => MaskComposite::Intersect,
                    Some("exclude" | "xor") => MaskComposite::Exclude,
                    _ => MaskComposite::Add,
                },
            });
        }
        (self.s.mask_image, self.s.mask_geometry, self.s.texts) = kept;
        self.s.mask_layers = Some(Arc::new(layers));
    }

    /// The generic `monospace` alone has a default size of 13 px, other
    /// families 16 px: a size that goes back to the default follows the
    /// family (Chrome's `CheckForGenericFamilyChange`). `keyword`: the
    /// element's own size is a keyword.
    fn generic_font_size(&mut self, keyword: bool) {
        let mono = |s: &ComputedStyle| matches!(&*s.font_family, [FontFamily::Monospace]);
        let (own, inherited) = (mono(&self.s), !keyword && mono(self.parent));
        if own != inherited && !self.s.font_size_fixed {
            self.s.font_size *= if own { 13.0 / 16.0 } else { 16.0 / 13.0 };
        }
    }

    /// The specified `transition-*`/`animation-*` lists, where the computed
    /// items leave something out (items without a duration, animations
    /// without `@keyframes`).
    fn motion_texts(&mut self, w: &Winners<'_>) {
        let list = |p: Prop| match w[p as usize] {
            Some((Value::Anim(l), ..)) => Some(&**l),
            _ => None,
        };
        let len = |p: Prop| list(p).map_or(0, <[_]>::len);
        let items = self.s.transitions.as_ref().map_or(0, |t| t.len());
        let runs = self.s.animations.as_ref().map_or(0, |a| a.len());
        let groups: [(&[Prop], usize, usize); 2] = [
            (
                &crate::keyframes::TRANSITION_LONGHANDS,
                items,
                len(Prop::TransitionProperty).max(1),
            ),
            (
                &crate::keyframes::ANIMATION_LONGHANDS,
                runs,
                len(Prop::AnimationName).max(1),
            ),
        ];
        for (props, modelled, specified) in groups {
            for &p in props {
                let Some(l) = list(p).filter(|l| modelled != specified || l.len() != modelled)
                else {
                    continue;
                };
                let text = l
                    .iter()
                    .map(|v| crate::keyframes::item_text(p, v))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.s.set_property_text(p.name(), false, Some(text.into()));
            }
        }
    }

    /// The computed texts of the unmodelled properties.
    fn apply_others(&mut self, matched: &[Matched<'_>]) {
        if matched.iter().all(|m| m.block.others.is_empty()) {
            return;
        }
        // Shorthand resets matter only to properties something else set.
        let mut mentioned: Vec<u8> = matched
            .iter()
            .flat_map(|m| &m.block.others)
            .filter_map(|d| match d.target {
                OtherTarget::One(i) => Some(i),
                OtherTarget::ResetBy(_) => None,
            })
            .collect();
        if let Some(texts) = self.s.texts.as_deref() {
            mentioned.extend(texts.iter().filter_map(|t| crate::other::find(t.name)));
        }
        mentioned.sort_unstable();
        mentioned.dedup();
        for i in mentioned {
            if let Some(d) = other_winner(matched, i) {
                self.apply_other(i, &d.value);
            }
        }
    }

    /// `row-rule` as layout uses it.
    fn row_rule(&mut self) {
        let Some(style) = self.s.property_text("row-rule-style") else {
            return;
        };
        let style = match &**style {
            "dotted" => BorderStyle::Dotted,
            "dashed" => BorderStyle::Dashed,
            "solid" => BorderStyle::Solid,
            "double" => BorderStyle::Double,
            "groove" => BorderStyle::Groove,
            "ridge" => BorderStyle::Ridge,
            "inset" => BorderStyle::Inset,
            "outset" => BorderStyle::Outset,
            _ => return,
        };
        let width = self.s.property_text("row-rule-width");
        let width = width.and_then(|w| w.strip_suffix("px")?.parse().ok());
        let color = self.s.property_text("row-rule-color").and_then(|c| {
            let mut i = cssparser::Parser::new(c);
            crate::values::parse_color(&mut i).ok()
        });
        let color = color.map_or(self.s.color, |c| {
            c.resolve(self.s.color, self.s.color_scheme)
        });
        self.s.row_rule = Some(Arc::new(GapRule {
            width: width.unwrap_or(3.0),
            style,
            color,
        }));
    }

    /// The font properties kept as text, for the text system: the parent's
    /// unless something may differ.
    fn font_settings(&mut self) {
        let texts = |s: &ComputedStyle| s.texts.as_ref().map(|t| t.as_ptr());
        let lang = self.el.attr("lang").filter(|_| self.pseudo.is_none());
        let rules = self.ctx.feature_values;
        // (`font-variant-alternates` depends on the family.)
        let alternates =
            !rules.is_empty() && self.s.property_text("font-variant-alternates").is_some();
        if lang.is_some() || alternates || texts(&self.s) != texts(self.parent) {
            self.s.font_settings = crate::font_settings::resolve(&self.s, self.parent, lang, rules);
        }
    }

    fn apply_other(&mut self, i: u8, value: &OtherValue) {
        let def = &crate::other::OTHERS[usize::from(i)];
        let text = match value {
            OtherValue::Wide(w) => {
                let inherit = *w == Wide::Inherit || (*w != Wide::Initial && def.inherited);
                inherit
                    .then(|| self.parent.property_text(def.name).cloned())
                    .flatten()
            }
            OtherValue::Text(text, base) => Some(self.other_text(def.name, text, base.as_deref())),
            OtherValue::Unparsed(u, name) => {
                let customs = self.customs;
                let host = self.ctx.host(self.id);
                subst::substitute_for(&u.text, &mut |n| customs.get(n).cloned(), &host, def.name)
                    .and_then(|t| crate::sheet::other_values(name, t.trim()))
                    .and_then(|l| l.into_iter().find(|(n, _)| *n == def.name))
                    .map(|(_, t)| self.other_text(def.name, &t, u.base.as_ref()))
                    .or_else(|| {
                        def.inherited
                            .then(|| self.parent.property_text(def.name).cloned())
                            .flatten()
                    })
            }
        };
        self.s.set_property_text(def.name, def.inherited, text);
    }

    /// The computed form of the canonical specified `text` of `name`.
    fn other_text(&self, name: &str, text: &str, base: Option<&Url>) -> Arc<str> {
        use crate::cssom_value::num;
        match name {
            "font-stretch" => {
                let pct = match text {
                    "ultra-condensed" => "50%",
                    "extra-condensed" => "62.5%",
                    "condensed" => "75%",
                    "semi-condensed" => "87.5%",
                    "normal" => "100%",
                    "semi-expanded" => "112.5%",
                    "expanded" => "125%",
                    "extra-expanded" => "150%",
                    "ultra-expanded" => "200%",
                    t => t,
                };
                return pct.into();
            }
            // Only the user agent puts elements into the top layer.
            "overlay" if !self.ctx.doc.in_top_layer(self.id) => return "none".into(),
            n if n.starts_with("corner-") => {
                let k = crate::other::corner_curvature(text).unwrap_or(1.0);
                let k = match k {
                    f64::INFINITY => "infinity".to_owned(),
                    f64::NEG_INFINITY => "-infinity".to_owned(),
                    k => num(k),
                };
                return format!("superellipse({k})").into();
            }
            "scroll-marker-group" if text != "none" => {
                let place = if text.contains("before") {
                    "before"
                } else {
                    "after"
                };
                let role = if text.contains("tabs") {
                    "tabs"
                } else {
                    "links"
                };
                return format!("{place} {role}").into();
            }
            "row-rule-width" => {
                let px = match text {
                    "thin" => "1px",
                    "medium" => "3px",
                    "thick" => "5px",
                    _ => "",
                };
                if !px.is_empty() {
                    return px.into();
                }
            }
            "text-emphasis-style" => {
                let open = text.split(' ').any(|w| w == "open");
                let shape = text.split(' ').find(|w| !matches!(*w, "open" | "filled"));
                return match (shape, open) {
                    _ if text == "none" || text.starts_with('"') => text.into(),
                    (shape, true) => format!("open {}", shape.unwrap_or("dot")).into(),
                    (shape, false) => shape.unwrap_or("dot").into(),
                };
            }
            "text-emphasis-position" => return text.trim_end_matches(" right").into(),
            "text-size-adjust" if text == "none" => return "100%".into(),
            "baseline-shift" if text == "baseline" => return "0px".into(),
            "offset-rotate" => {
                let words: Vec<&str> = text.split(' ').collect();
                let angle = words
                    .iter()
                    .filter_map(|w| crate::values::parse_angle(&mut cssparser::Parser::new(w)).ok())
                    .sum::<f32>();
                let turned = if words.contains(&"reverse") {
                    180.0
                } else {
                    0.0
                };
                let auto = if turned > 0.0 || words.contains(&"auto") {
                    "auto "
                } else {
                    ""
                };
                return format!("{auto}{}deg", num(f64::from(angle + turned))).into();
            }
            "offset-anchor" | "offset-position" | "perspective-origin"
                if !matches!(text, "auto" | "normal") =>
            {
                return self.position_text(text).into();
            }
            "math-depth" => {
                if let Some(n) = text.strip_prefix("add(").and_then(|t| t.strip_suffix(')')) {
                    let own = |t: &str| t.trim().parse::<i32>().unwrap_or(0);
                    let parent = self.parent.property_text(name).map_or(0, |t| own(t));
                    return (parent + own(n)).to_string().into();
                }
            }
            "font-size-adjust" if text.ends_with("from-font") => {
                let metric = text.trim_end_matches("from-font").trim();
                let (ex, ch, _, cap) = self.ctx.font_metrics(&self.s);
                let size = self.s.font_size.max(1e-3);
                let value = match metric {
                    "cap-height" => cap,
                    "ch-width" => ch,
                    "ic-width" | "ic-height" => size,
                    _ => ex,
                } / size;
                let value = num(f64::from(value));
                return if metric.is_empty() {
                    value.into()
                } else {
                    format!("{metric} {value}").into()
                };
            }
            // Tags in alphabetic order, the last setting of each.
            "font-feature-settings" | "font-variation-settings" if text != "normal" => {
                let mut list = crate::cssom_value::split_top(text, ',');
                list.reverse();
                list.sort_by_key(|f| f.split(' ').next().unwrap_or_default());
                list.dedup_by_key(|f| f.split(' ').next().unwrap_or_default());
                return list.join(", ").into();
            }
            "zoom" => {
                let parsed = |percent: bool| {
                    let mut i = cssparser::Parser::new(text);
                    match percent {
                        true => crate::values::parse_percentage(&mut i).ok(),
                        false => crate::values::parse_number(&mut i).ok(),
                    }
                };
                let v = parsed(false).or_else(|| parsed(true));
                return num(f64::from(v.filter(|v| *v > 0.0).unwrap_or(1.0))).into();
            }
            // Keywords scale with the font (Blink's `StyleBuilderConverter`).
            "-webkit-text-stroke-width" => {
                let widths = match text {
                    "thin" => 1.0,
                    "medium" => 3.0,
                    "thick" => 5.0,
                    _ => 0.0,
                };
                if widths > 0.0 {
                    let px = widths * f64::from(self.s.font_size) / 48.0;
                    return format!("{}px", num(px)).into();
                }
            }
            _ => {}
        }
        let px = |part: &str| {
            if part.parse::<f64>().is_ok() || part.ends_with('%') {
                return None;
            }
            let l = self.lin(&crate::other::length_of(part)?)?;
            Some(if l.pct == 0.0 {
                format!("{}px", num(f64::from(l.resolve(0.0))))
            } else {
                let (sign, px) = if l.px < 0.0 {
                    ('-', -l.px)
                } else {
                    ('+', l.px)
                };
                format!(
                    "calc({}% {sign} {}px)",
                    num(f64::from(l.pct * 100.0)),
                    num(f64::from(px))
                )
            })
        };
        let colored = name.ends_with("color") || text.contains("-gradient(");
        let color = |part: &str| {
            if !colored {
                return None;
            }
            let mut i = cssparser::Parser::new(part);
            let c = crate::values::parse_color(&mut i).ok()?;
            let c = c.resolve(self.s.color, self.s.color_scheme);
            Some(crate::cssom_value::rgb_text(
                f64::from(c.r),
                f64::from(c.g),
                f64::from(c.b),
                f64::from(c.a) / 255.0,
            ))
        };
        crate::other::computed(text, &px, &color, &ValueCtx { base }).into()
    }

    /// A `<position>` with its keywords as percentages (`left 10px` stays
    /// a sum of both).
    fn position_text(&self, text: &str) -> String {
        let Some((x, y)) = crate::cssom_value::position(text) else {
            return text.to_owned();
        };
        let axis = |part: &str| {
            let (side, offset) = part.split_once(' ').unwrap_or((part, ""));
            let far = matches!(side, "right" | "bottom");
            let length = |t: &str| crate::other::length_of(t).and_then(|l| self.lin(&l));
            let lin = match side {
                "left" | "top" => Lin::linear(0.0, 0.0),
                "right" | "bottom" => Lin::linear(0.0, 1.0),
                "center" => Lin::linear(0.0, 0.5),
                t => return length(t).map_or_else(|| t.to_owned(), lin_text),
            };
            match length(offset) {
                Some(o) => lin_text(lin.add(if far { o.scale(-1.0) } else { o })),
                None => lin_text(lin),
            }
        };
        format!("{} {}", axis(&x), axis(&y))
    }

    /// Apply running animations and transitions (the interpolation origin
    /// above the cascade).
    fn apply_motion(&mut self, playing: &[Playing]) {
        let cell = self.ctx.motion;
        if cell.borrow().is_empty() {
            return;
        }
        let motion = cell.borrow();
        let now = motion.now;
        // (property, current value, new target) of transitions whose
        // underlying value changed mid-flight.
        let mut retargets: Vec<(MotionProp, TransitionItem, MotionValue, MotionValue)> = Vec::new();
        let mut over: Vec<(MotionProp, End)> = Vec::new();
        if let Some(list) = motion.trans.get(&self.subject()) {
            let items = self.s.transitions.clone();
            for t in list {
                if matches!(t.prop, MotionProp::Custom(_)) {
                    continue;
                }
                let to = self.own_motion_value(t.prop, true);
                let Some(p) = t.progress(now) else {
                    // Its time is up, though no tick has said so yet. A
                    // change to anything but its target is a new one.
                    let there = to.as_ref().is_some_and(|to| same_end(to, &t.to));
                    over.push((t.prop, if there { End::Arrived } else { End::Overtaken }));
                    continue;
                };
                let item = transition_item(items.as_deref().unwrap_or(&[]), t.name);
                let Some(item) = item else {
                    over.push((t.prop, End::Canceled));
                    continue;
                };
                let Some(to) = to else {
                    continue;
                };
                let end = |v: &MotionValue| sized(&self.s, t.prop, v.clone());
                let current = end(&t.from).between(&end(&t.to), p);
                if same_end(&to, &t.to) {
                    self.set_motion_value(t.prop, current);
                    continue;
                }
                // (`:visited` has another color: it is there at once.)
                if self.only_colors {
                    continue;
                }
                if (item.discrete || current.interpolates_to(&end(&to)))
                    && item.duration.max(0.0) + item.delay > 0.0
                {
                    self.set_motion_value(t.prop, current.clone());
                }
                retargets.push((t.prop, item.clone(), current, to));
            }
        }
        drop(motion);
        let mut names: Vec<&'static str> = Vec::new();
        let mut scripted: Vec<Effect> = Vec::new();
        for p in playing {
            match &p.name {
                Some(name) if !p.known && !self.only_colors => {
                    let effect = self.animation_effect(&p.frames, p.easing);
                    cell.borrow_mut().set_effect(self.subject(), name, effect);
                }
                Some(_) => {}
                None if self.only_colors => {}
                None => scripted.push(self.animation_effect(&p.frames, p.easing)),
            }
            let Some(at) = p.at else {
                continue;
            };
            names.extend(crate::mix::declared(&p.frames).into_iter().map(|p| {
                match motion_prop_for(p).and_then(MotionProp::transform_part) {
                    Some(_) => "transform",
                    None => p.name(),
                }
            }));
            self.apply_animation(p, at);
        }
        if self.only_colors {
            return;
        }
        let mut motion = cell.borrow_mut();
        if !scripted.is_empty() {
            motion.set_scripted_effects(self.subject(), scripted);
        }
        motion.set_animated(self.subject(), names);
        for (prop, item, from, to) in retargets {
            motion.retarget_trans(self.subject(), prop, &item, from, to);
        }
        for (prop, end) in over {
            motion.end_trans(self.subject(), prop, end);
        }
    }

    /// What `frames` can do to the element.
    fn animation_effect(&self, frames: &[Keyframe], easing: TimingFunction) -> Effect {
        let mut effect = Effect::default();
        // Offsets without a `transform` use the underlying one.
        let mut lists = vec![self.composed_transform()];
        let mut transforms = false;
        for d in frames.iter().flat_map(|f| &f.block.decls) {
            let Some(prop) = motion_prop_for(d.prop) else {
                effect.layout |= !PAINTED.contains(&d.prop);
                continue;
            };
            effect.layout |= prop.affects_layout();
            if prop.transform_part().is_some() {
                transforms = true;
                if let Some(MotionValue::Transform(ops)) =
                    self.motion_keyframe_value(d.prop, prop, &d.value)
                {
                    lists.push(ops);
                }
            }
        }
        effect.transform = transforms.then(|| {
            // (Values added to the element's own come on top of each other.)
            let sum: Vec<MOp> = if frames.iter().any(|f| f.add) {
                lists.concat()
            } else {
                Vec::new()
            };
            let excess = frames
                .iter()
                .map(|f| crate::motion::overshoot(f.easing.unwrap_or(easing)))
                .fold(0.0, f32::max);
            let lists = lists.iter().map(Vec::as_slice).chain([&sum[..]]);
            let reach = transform_reach(lists, excess);
            lumen_common::style::TransformReach {
                px: reach.px * self.zoom(),
                ..reach
            }
        });
        effect
    }

    /// Set the properties that interpolate as computed values.
    fn apply_animation(&mut self, playing: &Playing, at: f32) {
        let updates = self.keyframe_values(playing, at);
        for (prop, value) in updates {
            match (prop.transform_part(), value) {
                (Some(part), MotionValue::Transform(ops)) => {
                    self.f.motion_transform = None;
                    self.part_text(part, &ops);
                    self.f.motion_parts[part] = Some(ops);
                }
                (_, value) => self.set_motion_value(prop, value),
            }
        }
    }

    /// One animated value per property that interpolates as a computed
    /// value.
    fn keyframe_values(&self, playing: &Playing, at: f32) -> Vec<(MotionProp, MotionValue)> {
        let mut out = Vec::new();
        for prop in crate::mix::declared(&playing.frames) {
            let Some(mprop) = motion_prop_for(prop) else {
                continue;
            };
            let css = playing.name.is_some();
            let Some(step) = crate::mix::step(&playing.frames, prop, at, playing.easing, css)
            else {
                continue;
            };
            let own = || self.own_motion_value(mprop, false);
            let value = |v: Option<(&Value, bool)>| match v {
                Some((v, add)) => {
                    let v = self.known_keyframe_value(prop, mprop, v)?;
                    if add { own()?.plus(v) } else { Some(v) }
                }
                None => own(),
            };
            if let (Some(a), Some(b)) = (value(step.from), value(step.to))
                && let Some(v) =
                    sized(&self.s, mprop, a).interpolate(&sized(&self.s, mprop, b), step.t)
            {
                out.push((mprop, v));
            }
        }
        out
    }

    /// [`Self::motion_keyframe_value`], found out once.
    fn known_keyframe_value(
        &self,
        prop: Prop,
        mprop: MotionProp,
        v: &Value,
    ) -> Option<MotionValue> {
        let Some(values) = self.values else {
            return self.motion_keyframe_value(prop, mprop, v);
        };
        let at = std::ptr::from_ref(v) as usize;
        let mut values = values.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, value)) = values.iter().find(|(a, _)| *a == at) {
            return value.clone();
        }
        let value = self.motion_keyframe_value(prop, mprop, v);
        values.push((at, value.clone()));
        value
    }

    /// A keyframe declaration's value as an interpolable value.
    fn motion_keyframe_value(
        &self,
        prop: Prop,
        mprop: MotionProp,
        v: &Value,
    ) -> Option<MotionValue> {
        Some(match v {
            Value::WithText(v, _) => return self.motion_keyframe_value(prop, mprop, v),
            Value::Unparsed(_) => {
                return self.motion_keyframe_value(prop, mprop, &self.specified(prop, v)?);
            }
            Value::Number(n) if prop == Prop::Opacity => MotionValue::Opacity(n.clamp(0.0, 1.0)),
            Value::Color(c) => {
                let own = self.s.color_origin(ColorSlot::Color);
                let (c, origin) = c.resolve_full(self.s.color, own, self.s.color_scheme);
                MotionValue::Color(c, origin)
            }
            Value::Wide(w) => return self.wide_motion_value(prop, mprop, *w),
            Value::Transform(t) => {
                MotionValue::Transform(self.transform_fn_ops(t.as_deref().unwrap_or(&[])))
            }
            Value::Visibility(v) => MotionValue::Visibility(*v),
            Value::Length(l) => match mprop {
                MotionProp::PaddingTop
                | MotionProp::PaddingRight
                | MotionProp::PaddingBottom
                | MotionProp::PaddingLeft => MotionValue::Length(self.lp(l)),
                _ => MotionValue::LengthAuto(self.lpa(l)),
            },
            _ => return None,
        })
    }

    /// What a CSS-wide keyword in a keyframe stands for.
    fn wide_motion_value(&self, prop: Prop, mprop: MotionProp, w: Wide) -> Option<MotionValue> {
        let inherit = w == Wide::Inherit || w != Wide::Initial && prop.inherited();
        if mprop.transform_part().is_some_and(|_| !inherit) {
            return Some(MotionValue::Transform(Vec::new()));
        }
        // (Their initial value is `currentcolor`.)
        let current = matches!(
            mprop,
            MotionProp::BorderTopColor
                | MotionProp::BorderRightColor
                | MotionProp::BorderBottomColor
                | MotionProp::BorderLeftColor
                | MotionProp::OutlineColor
                | MotionProp::TextDecorationColor
        );
        match inherit {
            true => computed_motion_value(self.parent, mprop),
            false if current => computed_motion_value(&self.s, MotionProp::Color),
            false => computed_motion_value(initial_style(), mprop),
        }
    }

    /// A specified transform list as interpolable functions.
    fn transform_fn_ops(&self, fns: &[TransformFn]) -> Vec<MOp> {
        let zero = Lin::linear(0.0, 0.0);
        let px = |l: &LenSpec| self.lin(l).unwrap_or(zero).resolve(0.0);
        fns.iter()
            .map(|f| match f {
                TransformFn::Translate(x, y) => {
                    MOp::Translate(self.lin(x).unwrap_or(zero), self.lin(y).unwrap_or(zero))
                }
                TransformFn::Scale(a, b) => MOp::Scale(*a, *b),
                TransformFn::Rotate(deg) => MOp::Rotate(*deg),
                TransformFn::Linear(m) => MOp::Linear(*m),
                TransformFn::TranslateZ(z) => MOp::TranslateZ(px(z)),
                TransformFn::ScaleZ(s) => MOp::ScaleZ(*s),
                TransformFn::RotateAxis(axis, deg) => MOp::RotateAxis(*axis, *deg),
                TransformFn::Perspective(d) => {
                    MOp::Perspective(d.as_ref().map_or(0.0, |d| 1.0 / px(d).max(1.0)))
                }
                TransformFn::Matrix3d(m) => MOp::Matrix3d(**m),
            })
            .collect()
    }

    /// Set one property to an interpolated value (overwriting the cascade).
    fn set_motion_value(&mut self, prop: MotionProp, value: MotionValue) {
        // (Easings overshoot into what no declaration could say.)
        let size = |v: LengthPercentageAuto| match v {
            LengthPercentageAuto::Px(v) => LengthPercentageAuto::Px(v.max(0.0)),
            LengthPercentageAuto::Percent(v) => LengthPercentageAuto::Percent(v.max(0.0)),
            v => v,
        };
        let length = |v: LengthPercentage| match v {
            LengthPercentage::Px(v) => LengthPercentage::Px(v.max(0.0)),
            LengthPercentage::Percent(v) => LengthPercentage::Percent(v.max(0.0)),
            v => v,
        };
        match (prop, value) {
            (MotionProp::Opacity, MotionValue::Opacity(v)) => self.s.opacity = v.clamp(0.0, 1.0),
            (MotionProp::Visibility, MotionValue::Visibility(v)) => self.s.visibility = v,
            (MotionProp::Color, MotionValue::Color(c, origin)) => {
                self.s.color = c;
                self.s.set_color_origin(ColorSlot::Color, origin);
            }
            (MotionProp::BackgroundColor, MotionValue::Color(c, origin)) => {
                self.s.background_color = c;
                self.s.set_color_origin(ColorSlot::BackgroundColor, origin);
            }
            (prop, MotionValue::Color(c, origin))
                if matches!(
                    prop,
                    MotionProp::BorderTopColor
                        | MotionProp::BorderRightColor
                        | MotionProp::BorderBottomColor
                        | MotionProp::BorderLeftColor
                ) =>
            {
                let i = match prop {
                    MotionProp::BorderTopColor => 0,
                    MotionProp::BorderRightColor => 1,
                    MotionProp::BorderBottomColor => 2,
                    _ => 3,
                };
                *edge(&mut self.s.border_color, i) = c;
                self.s.set_color_origin(ColorSlot::border(i), origin);
                self.f.border_color_current[i] = false;
            }
            (MotionProp::Transform, MotionValue::Transform(ops)) => {
                self.f.motion_transform = Some(ops);
            }
            (MotionProp::Width, MotionValue::LengthAuto(v)) => self.s.width = size(v),
            (MotionProp::Height, MotionValue::LengthAuto(v)) => self.s.height = size(v),
            (MotionProp::MaxWidth, MotionValue::LengthAuto(v)) => self.s.max_width = size(v),
            (MotionProp::MaxHeight, MotionValue::LengthAuto(v)) => self.s.max_height = size(v),
            (MotionProp::MinWidth, MotionValue::LengthAuto(v)) => self.s.min_width = size(v),
            (MotionProp::MinHeight, MotionValue::LengthAuto(v)) => self.s.min_height = size(v),
            (MotionProp::BorderWidth(i), MotionValue::Number(v)) => {
                let w = &mut self.s.border_width;
                *[&mut w.top, &mut w.right, &mut w.bottom, &mut w.left][usize::from(i)] =
                    v.max(0.0);
            }
            (MotionProp::Radius(i), MotionValue::Pair(x, y)) => {
                let corner = &mut self.s.border_radius[usize::from(i)];
                (corner.x, corner.y) = (length(x), length(y));
            }
            (MotionProp::BoxShadow, MotionValue::Shadows(v)) => self.s.box_shadow = v,
            (MotionProp::Filter, MotionValue::Filters(v)) => self.s.filter = v,
            (MotionProp::BackdropFilter, MotionValue::Filters(v)) => self.s.backdrop_filter = v,
            (MotionProp::FontSize, MotionValue::Number(v)) => self.s.font_size = v.max(0.0),
            (MotionProp::LetterSpacing, MotionValue::Number(v)) => self.s.letter_spacing = v,
            (MotionProp::FlexGrow, MotionValue::Number(v)) => self.s.flex_grow = v.max(0.0),
            (MotionProp::RowGap, MotionValue::Length(v)) => self.s.row_gap = length(v),
            (MotionProp::ColumnGap, MotionValue::Length(v)) => self.s.column_gap = length(v),
            (MotionProp::Fill, MotionValue::Color(c, _)) => self.s.fill = SvgPaint::Color(c),
            (MotionProp::Stroke, MotionValue::Color(c, _)) => self.s.stroke = SvgPaint::Color(c),
            (MotionProp::StrokeWidth, MotionValue::Number(v)) => {
                self.s.stroke_width = Some(v.max(0.0));
            }
            (MotionProp::Display, MotionValue::Display(v)) => self.s.display = v,
            (MotionProp::LineHeight, MotionValue::LineHeight(v)) => self.s.line_height = v,
            (MotionProp::WordSpacing, MotionValue::Number(v)) => self.s.word_spacing = v,
            (MotionProp::TextIndent, MotionValue::Length(v)) => self.s.text_indent = v,
            (MotionProp::TextShadow, MotionValue::Shadows(v)) => self.s.text_shadow = v,
            (MotionProp::TextDecorationColor, MotionValue::Color(c, origin)) => {
                self.s.text_decoration_color = c;
                self.s
                    .set_color_origin(ColorSlot::TextDecorationColor, origin);
            }
            (MotionProp::OutlineColor, MotionValue::Color(c, origin)) => {
                self.s.outline_color = c;
                self.s.set_color_origin(ColorSlot::OutlineColor, origin);
            }
            (MotionProp::OutlineWidth, MotionValue::Number(v)) => {
                self.s.outline_width = v.max(0.0);
            }
            (MotionProp::OutlineOffset, MotionValue::Number(v)) => self.s.outline_offset = v,
            (MotionProp::ObjectPosition, MotionValue::Pair(x, y)) => {
                self.s.object_position = (x, y);
            }
            (MotionProp::FlexShrink, MotionValue::Number(v)) => self.s.flex_shrink = v.max(0.0),
            (MotionProp::FlexBasis, MotionValue::LengthAuto(v)) => self.s.flex_basis = size(v),
            (MotionProp::ZIndex, MotionValue::Number(v)) => {
                self.s.z_index = Some(v.round() as i32);
            }
            (MotionProp::Order, MotionValue::Number(v)) => self.s.order = v.round() as i32,
            (MotionProp::Text(name), MotionValue::Text(_, text)) => {
                let def = crate::other::find(name).map(|i| &crate::other::OTHERS[usize::from(i)]);
                let inherited = def.is_some_and(|d| d.inherited);
                self.s.set_property_text(name, inherited, text);
            }
            (MotionProp::Top, MotionValue::LengthAuto(v)) => self.s.inset.top = v,
            (MotionProp::Right, MotionValue::LengthAuto(v)) => self.s.inset.right = v,
            (MotionProp::Bottom, MotionValue::LengthAuto(v)) => self.s.inset.bottom = v,
            (MotionProp::Left, MotionValue::LengthAuto(v)) => self.s.inset.left = v,
            (MotionProp::MarginTop, MotionValue::LengthAuto(v)) => self.s.margin.top = v,
            (MotionProp::MarginRight, MotionValue::LengthAuto(v)) => self.s.margin.right = v,
            (MotionProp::MarginBottom, MotionValue::LengthAuto(v)) => self.s.margin.bottom = v,
            (MotionProp::MarginLeft, MotionValue::LengthAuto(v)) => self.s.margin.left = v,
            (MotionProp::PaddingTop, MotionValue::Length(v)) => self.s.padding.top = length(v),
            (MotionProp::PaddingRight, MotionValue::Length(v)) => self.s.padding.right = length(v),
            (MotionProp::PaddingBottom, MotionValue::Length(v)) => {
                self.s.padding.bottom = length(v);
            }
            (MotionProp::PaddingLeft, MotionValue::Length(v)) => self.s.padding.left = length(v),
            _ => {}
        }
    }

    /// The computed text of an animated `translate`, `rotate` or `scale`.
    fn part_text(&mut self, part: usize, ops: &[MOp]) {
        use crate::cssom_value::num;
        let (name, text) = match (part, ops) {
            (0, [MOp::Translate(x, y)]) => {
                let y = Some(lin_text(*y)).filter(|y| y != "0px");
                let y = y.map_or_else(String::new, |y| format!(" {y}"));
                ("translate", format!("{}{y}", lin_text(*x)))
            }
            (1, [MOp::Rotate(deg)]) => ("rotate", format!("{}deg", num(f64::from(*deg)))),
            (2, [MOp::Scale(x, y)]) if x == y => ("scale", num(f64::from(*x))),
            (2, [MOp::Scale(x, y)]) => (
                "scale",
                format!("{} {}", num(f64::from(*x)), num(f64::from(*y))),
            ),
            _ => return,
        };
        self.s.set_property_text(name, false, Some(text.into()));
    }

    /// `translate`, `rotate`, `scale`, the offset path and `transform`, as
    /// animated.
    fn composed_transform(&self) -> Vec<MOp> {
        let mut all: Vec<MOp> = Vec::new();
        for k in 0..4 {
            if k == 3 {
                all.extend(self.offset_ops());
            }
            all.extend(self.transform_part(k));
        }
        all
    }

    fn transform_part(&self, k: usize) -> Vec<MOp> {
        match (&self.f.motion_parts[k], &self.f.transform_parts[k]) {
            (Some(ops), _) => ops.clone(),
            (None, Some(fns)) => self.transform_fn_ops(fns),
            (None, None) => Vec::new(),
        }
    }

    /// The element's own value of `prop` before it is animated further;
    /// `composed`: a transition's, which knows only whole transforms.
    fn own_motion_value(&self, prop: MotionProp, composed: bool) -> Option<MotionValue> {
        match prop.transform_part() {
            Some(_) if composed => Some(MotionValue::Transform(self.composed_transform())),
            Some(k) => Some(MotionValue::Transform(self.transform_part(k))),
            None => computed_motion_value(&self.s, prop),
        }
    }

    /// The computed transform fields of a list: the translations and scales
    /// composed left to right (`p ↦ S·p + T`, each translation scaled by
    /// the scales before it), and the whole list when it does more.
    fn ops_to_transform(&self, ops: &[MOp]) -> (Option<Transform>, Option<Arc<[TransformOp]>>) {
        let (mut sx, mut sy) = (1.0f32, 1.0f32);
        let (mut tx, mut ty) = (Lin::linear(0.0, 0.0), Lin::linear(0.0, 0.0));
        let mut general = false;
        for op in ops {
            match op {
                MOp::Translate(x, y) => {
                    tx = tx.add(x.scale(sx));
                    ty = ty.add(y.scale(sy));
                }
                MOp::Scale(a, b) => {
                    general |= *a < 0.0 || *b < 0.0;
                    sx *= a;
                    sy *= b;
                }
                MOp::Rotate(deg) => general |= deg.rem_euclid(360.0) != 0.0,
                MOp::Linear(_) => general = true,
                MOp::Matrix3d(m) => {
                    general = true;
                    tx = tx.add(Lin::linear(m[12] * sx, 0.0));
                    ty = ty.add(Lin::linear(m[13] * sy, 0.0));
                }
                MOp::RotateAxis(_, deg) => general |= *deg != 0.0,
                MOp::TranslateZ(z) => general |= *z != 0.0,
                MOp::ScaleZ(s) => general |= *s != 1.0,
                MOp::Perspective(k) => general |= *k != 0.0,
            }
        }
        let transform = Transform {
            scale_x: sx.abs(),
            scale_y: sy.abs(),
            translate_x: lin_to_lp(tx),
            translate_y: lin_to_lp(ty),
        };
        let matrix = general.then(|| crate::motion::computed_ops(ops).into());
        (Some(transform), matrix)
    }

    fn resolve_unparsed(
        &self,
        prop: Prop,
        u: &Arc<Unparsed>,
        cache: &mut Vec<(*const Unparsed, Option<Expanded>)>,
    ) -> Option<Value> {
        let ptr = Arc::as_ptr(u);
        let pos = match cache.iter().position(|(p, _)| *p == ptr) {
            Some(pos) => pos,
            None => {
                let customs = self.customs;
                let parsed = subst::substitute_for(
                    &u.text,
                    &mut |n| customs.get(n).cloned(),
                    &self.ctx.host(self.id),
                    prop.name(),
                )
                .and_then(|text| {
                    let name = match u.shorthand {
                        Some(s) => PropName::Short(s),
                        None => PropName::Long(prop),
                    };
                    let base = u.base.as_ref();
                    let parse = || parse_value_text(name, &text, &ValueCtx { base }).ok();
                    match crate::values::relative_numbers(parse) {
                        (Some(_), Some(spec)) => {
                            crate::values::for_element(self.lctx_for(&spec), parse)
                        }
                        (parsed, _) => parsed,
                    }
                });
                cache.push((ptr, parsed));
                cache.len() - 1
            }
        };
        cache[pos]
            .1
            .as_ref()?
            .iter()
            .find(|(p, _)| *p == prop)
            .map(|(_, v)| v.clone())
    }

    fn apply_wide(&mut self, prop: Prop, w: Wide) {
        let inherit = match w {
            Wide::Inherit => true,
            Wide::Initial => false,
            Wide::Unset | Wide::Revert | Wide::RevertLayer => prop.inherited(),
        };
        let src = if inherit {
            self.parent
        } else {
            initial_style()
        };
        copy_prop(prop, &mut self.s, src);
        if self.s.texts.is_some() || src.texts.is_some() {
            let text = src.property_text(prop.name()).cloned();
            self.s
                .set_property_text(prop.name(), prop.inherited(), text);
        }
        if matches!(
            prop,
            Prop::BackgroundPositionX
                | Prop::BackgroundPositionY
                | Prop::BackgroundSize
                | Prop::BackgroundRepeat
        ) {
            self.f.bg_lists[bg_list_slot(prop)] = None;
        }
        if prop == Prop::BackgroundImage {
            self.f.image_extras = None;
            self.f.image_density = 1.0;
            self.f.gradient = None;
        }
        match prop {
            Prop::BorderTopColor
            | Prop::BorderRightColor
            | Prop::BorderBottomColor
            | Prop::BorderLeftColor => {
                self.f.border_color_current[side(prop)] = !inherit;
            }
            Prop::OutlineColor => self.f.outline_color_current = !inherit,
            Prop::TextDecorationColor => self.f.deco_color_current = !inherit,
            Prop::GridTemplateRows => self.f.rows = None,
            Prop::GridTemplateColumns => self.f.cols = None,
            Prop::GridTemplateAreas => self.f.areas = None,
            _ => {}
        }
    }

    fn lin(&self, spec: &LenSpec) -> Option<Lin> {
        spec.eval(&self.lctx_for(spec))
    }

    /// `<length-percentage> | auto` → computed.
    fn lpa(&self, spec: &LenSpec) -> LengthPercentageAuto {
        match spec {
            LenSpec::MinContent => return LengthPercentageAuto::MinContent,
            LenSpec::MaxContent => return LengthPercentageAuto::MaxContent,
            LenSpec::FitContent => return LengthPercentageAuto::FitContent,
            LenSpec::OfSize(size) => {
                let c = self.lin(&LenSpec::Calc(size.1.clone()));
                return match (size.0, c) {
                    (basis, Some(c)) => LengthPercentageAuto::Size(basis, c.calc()),
                    (basis, None) => basis.size(),
                };
            }
            // `finish` takes the margins off.
            LenSpec::Stretch => return LengthPercentageAuto::Percent(1.0),
            _ => {}
        }
        if let LenSpec::Len(l) = spec
            && l.unit == crate::values::Unit::Percent
        {
            return LengthPercentageAuto::Percent(l.v);
        }
        self.lin(spec)
            .map_or(LengthPercentageAuto::Auto, lin_to_lpa)
    }

    /// Resolves an `auto | <color>` value (`accent-color`, `caret-color`,
    /// `-webkit-text-fill-color`) and records its color space.
    fn auto_color(
        &mut self,
        spec: Option<&ColorSpec>,
        slot: ColorSlot,
        scheme: ColorScheme,
    ) -> Option<Color> {
        let c = spec?;
        let (color, origin) =
            c.resolve_full(self.s.color, self.s.color_origin(ColorSlot::Color), scheme);
        self.s.set_color_origin(slot, origin);
        Some(color)
    }

    /// Records the named line of a grid longhand for CSSOM (`2 foo`,
    /// `span 2 foo`); numbers/`auto` are serialized from the resolved value.
    fn grid_line_name(&mut self, i: usize, spec: &crate::grid::GridLineSpec) {
        use crate::grid::GridLineSpec as G;
        let name = match spec {
            G::Named { name, nth } => Some(GridLineName {
                text: match nth {
                    Some(n) => format!("{n} {name}"),
                    None => name.to_string(),
                }
                .into(),
                lone: nth.is_none(),
            }),
            G::Span {
                n,
                name: Some(name),
            } => Some(GridLineName {
                text: if *n == 1 {
                    format!("span {name}")
                } else {
                    format!("span {n} {name}")
                }
                .into(),
                lone: false,
            }),
            _ => None,
        };
        self.s.set_grid_line_name(i, name);
    }

    /// Computed layer geometry holding the component `v` specifies (a
    /// position fills both axes; the caller copies the one it needs).
    fn layer_value(&self, v: &Value) -> LayerGeometry {
        let mut g = LayerGeometry::INITIAL;
        match v {
            Value::Pos(p) => {
                let c = layers::computed_position(p.from_end, self.lp(&p.len));
                (g.position_x, g.position_y) = (c, c);
            }
            Value::LayerSize(s) => {
                g.size = match s {
                    SizeSpec::Cover => LayerSize::Cover,
                    SizeSpec::Contain => LayerSize::Contain,
                    SizeSpec::Explicit(w, h) => LayerSize::Explicit(self.lpa(w), self.lpa(h)),
                }
            }
            Value::Repeat(x, y) => (g.repeat_x, g.repeat_y) = (*x, *y),
            _ => {}
        }
        g
    }

    fn lp(&self, spec: &LenSpec) -> LengthPercentage {
        match self.lpa(spec) {
            LengthPercentageAuto::Auto => LengthPercentage::ZERO,
            LengthPercentageAuto::Px(v) => LengthPercentage::Px(v),
            LengthPercentageAuto::Percent(p) => LengthPercentage::Percent(p),
            LengthPercentageAuto::Calc(c) => LengthPercentage::Calc(c),
            _ => LengthPercentage::ZERO,
        }
    }

    fn px(&self, spec: &LenSpec, basis: f32) -> f32 {
        spec.px(&self.lctx_for(spec), basis)
    }

    fn track(&self, t: &TrackSpec) -> TrackSize {
        match t {
            TrackSpec::Auto => TrackSize::Auto,
            TrackSpec::Fr(f) => TrackSize::Fr(*f),
            TrackSpec::MinContent => TrackSize::MinContent,
            TrackSpec::MaxContent => TrackSize::MaxContent,
            TrackSpec::MinMax(a, b) => {
                TrackSize::MinMax(Box::new(self.track(a)), Box::new(self.track(b)))
            }
            TrackSpec::FitContent(l) => TrackSize::FitContent(self.lp(l)),
            TrackSpec::Len(l) => match self.lpa(l) {
                LengthPercentageAuto::Auto => TrackSize::Auto,
                LengthPercentageAuto::Px(v) => TrackSize::Px(v),
                LengthPercentageAuto::Percent(p) => TrackSize::Percent(p),
                LengthPercentageAuto::Calc(c) if c.percent != 0.0 => TrackSize::Calc(c),
                LengthPercentageAuto::Calc(c) => TrackSize::Px(c.resolve(0.0)),
                LengthPercentageAuto::MinContent => TrackSize::MinContent,
                LengthPercentageAuto::MaxContent => TrackSize::MaxContent,
                LengthPercentageAuto::FitContent => TrackSize::FitContent(LengthPercentage::ZERO),
                LengthPercentageAuto::Size(..) => TrackSize::Auto,
            },
        }
    }

    fn tracks(&self, list: &TrackList) -> Vec<TrackSize> {
        list.items
            .iter()
            .map(|item| match item {
                TrackItem::Track(t) => self.track(t),
                TrackItem::AutoRepeat { fit, tracks } => TrackSize::AutoRepeat {
                    fit: *fit,
                    tracks: tracks.iter().map(|t| self.track(t)).collect(),
                },
            })
            .collect()
    }

    fn content(&self, spec: &ContentSpec) -> Content {
        match spec {
            ContentSpec::Normal => Content::Normal,
            ContentSpec::None => Content::None,
            ContentSpec::Items(parts) => Content::Items(
                parts
                    .iter()
                    .map(|p| match p {
                        ContentPart::Text(t) => ContentItem::Text(t.clone()),
                        ContentPart::Attr(a, fallback) => {
                            self.used_attr.set(true);
                            ContentItem::Text(match self.el.attr(a) {
                                Some(v) => Arc::from(v),
                                None => fallback.clone(),
                            })
                        }
                        ContentPart::Counter { name, style } => ContentItem::Counter {
                            name: name.clone(),
                            style: *style,
                        },
                        ContentPart::Counters {
                            name,
                            separator,
                            style,
                        } => ContentItem::Counters {
                            name: name.clone(),
                            separator: separator.clone(),
                            style: *style,
                        },
                        ContentPart::Image(url) => ContentItem::Image(url.clone()),
                        ContentPart::OpenQuote => ContentItem::OpenQuote,
                        ContentPart::CloseQuote => ContentItem::CloseQuote,
                        ContentPart::NoOpenQuote => ContentItem::NoOpenQuote,
                        ContentPart::NoCloseQuote => ContentItem::NoCloseQuote,
                    })
                    .collect(),
            ),
        }
    }

    fn apply(&mut self, prop: Prop, v: &Value) {
        use Prop as P;
        use Value as V;
        if let V::WithText(value, text) = v {
            self.apply(prop, value);
            self.s
                .set_property_text(prop.name(), prop.inherited(), Some(text.clone()));
            return;
        }
        if self.s.texts.is_some() {
            self.s
                .set_property_text(prop.name(), prop.inherited(), None);
        }
        let i = side(prop);
        let scheme = self.s.color_scheme;
        if let (
            P::Width | P::Height | P::MinWidth | P::MinHeight | P::MaxWidth | P::MaxHeight,
            V::Length(l),
        ) = (prop, v)
        {
            self.f.stretch[stretch_slot(prop)] = *l == LenSpec::Stretch;
        }
        match (prop, v) {
            (P::Display, V::Display(d, flow_root)) => {
                self.s.display = *d;
                self.s.flow_root = *flow_root;
                self.s.inline_list_item = false;
            }
            (P::Display, V::InlineListItem(root)) => {
                self.s.display = if *root {
                    Display::InlineBlock
                } else {
                    Display::Inline
                };
                self.s.flow_root = false;
                self.s.inline_list_item = true;
            }
            (P::Position, V::Position(p)) => self.s.position = *p,
            (P::Float, V::Float(f)) => self.s.float = *f,
            (P::Clear, V::Clear(c)) => self.s.clear = *c,
            (P::BoxSizing, V::BoxSizing(b)) => self.s.box_sizing = *b,
            (P::OverflowX, V::Overflow(o)) => self.s.overflow_x = *o,
            (P::OverflowY, V::Overflow(o)) => self.s.overflow_y = *o,
            (P::OverscrollBehaviorX, V::OverscrollBehavior(o)) => self.s.overscroll_x = *o,
            (P::OverscrollBehaviorY, V::OverscrollBehavior(o)) => self.s.overscroll_y = *o,
            (P::Visibility, V::Visibility(x)) => self.s.visibility = *x,
            (P::ScrollbarWidth, V::ScrollbarWidth(x)) => self.s.scrollbar_width = *x,
            (P::BorderImageSource, V::BorderImageSource(spec)) => {
                let source = spec.as_ref().map(|s| match s {
                    layers::ImageSpec::Url(url) => self.image_source(url),
                    layers::ImageSpec::Gradient(g) => BorderImageSource::Gradient(self.gradient(g)),
                });
                self.border_image_mut().source = source;
                initial_border_image_is_none(&mut self.s.border_image);
            }
            (
                P::BorderImageSlice | P::BorderImageWidth | P::BorderImageOutset,
                V::BorderImageEdges(edges, fill),
            ) => {
                let edges = edges.each_ref().map(|e| match e {
                    EdgeSpec::Auto => BorderImageLength::Auto,
                    EdgeSpec::Number(n) => BorderImageLength::Number(*n),
                    EdgeSpec::Len(l) => BorderImageLength::Length(self.lp(l)),
                });
                let bi = self.border_image_mut();
                match prop {
                    P::BorderImageSlice => {
                        bi.slice = edges;
                        bi.fill = *fill;
                    }
                    P::BorderImageWidth => bi.width = edges,
                    _ => bi.outset = edges,
                }
                initial_border_image_is_none(&mut self.s.border_image);
            }
            (P::BorderImageRepeat, _) => {}
            (P::Opacity, V::Number(n)) => self.s.opacity = n.clamp(0.0, 1.0),
            (P::ZIndex, V::ZIndex(z)) => self.s.z_index = *z,
            (P::Clip, V::ClipRect(edges)) => {
                self.s.clip = edges
                    .as_ref()
                    .map(|e| e.each_ref().map(|l| l.as_ref().map(|l| self.px(l, 0.0))));
            }
            (P::BackfaceVisibility, V::Flag(hidden)) => self.s.backface_hidden = *hidden,
            (P::Isolation, V::Flag(f)) => self.f.isolate_parts[0] = *f,
            (P::WillChange, V::Integer(bits)) => {
                self.f.isolate_parts[1] = bits & 1 != 0;
            }
            (P::Contain, V::Integer(bits)) => {
                use lumen_common::style::Contain as C;
                let bits = *bits as u8;
                self.f.isolate_parts[2] =
                    bits & (C::PAINT | C::LAYOUT | C::STRICT | C::CONTENT) != 0;
                self.s.contain = C(bits);
            }
            (P::Transform, V::Transform(t)) => {
                self.f.transform_parts[3] = t.clone();
            }
            (P::Translate, V::Transform(t)) => {
                self.f.transform_parts[0] = t.clone();
                if let Some([TransformFn::Translate(x, y), z @ ..]) = t.as_deref() {
                    let z = match z {
                        [TransformFn::TranslateZ(z)] => self.lp(z),
                        _ => LengthPercentage::ZERO,
                    };
                    let text = match (self.lp(x), self.lp(y)) {
                        (x, y) if z != LengthPercentage::ZERO => {
                            format!("{} {} {}", lp_text(x), lp_text(y), lp_text(z))
                        }
                        (x, LengthPercentage::Px(0.0)) => lp_text(x),
                        (x, y) => format!("{} {}", lp_text(x), lp_text(y)),
                    };
                    self.s
                        .set_property_text("translate", false, Some(text.into()));
                }
            }
            (P::Rotate, V::Transform(t)) => self.f.transform_parts[1] = t.clone(),
            (P::Scale, V::Transform(t)) => self.f.transform_parts[2] = t.clone(),
            (P::TransformOrigin, V::Origin(x, y, z)) => {
                self.s.transform_origin = TransformOrigin {
                    x: self.lp(x),
                    y: self.lp(y),
                    z: self.lin(z).map_or(0.0, |l| l.resolve(0.0)),
                }
            }
            (P::Top | P::Right | P::Bottom | P::Left, V::Length(l)) => {
                let c = self.lpa(l);
                *edge(&mut self.s.inset, i) = c;
            }
            (P::Top | P::Right | P::Bottom | P::Left, V::Anchored(c)) => {
                let a = self.anchor_length(c);
                *edge(&mut self.s.inset, i) = plain_fallback(&a);
                self.anchor_mut().inset[i] = Some(a);
            }
            (
                P::Width | P::Height | P::MinWidth | P::MinHeight | P::MaxWidth | P::MaxHeight,
                V::Anchored(c),
            ) => {
                let a = self.anchor_length(c);
                let plain = plain_fallback(&a);
                match prop {
                    P::Width => self.s.width = plain,
                    P::Height => self.s.height = plain,
                    P::MinWidth => self.s.min_width = plain,
                    P::MinHeight => self.s.min_height = plain,
                    P::MaxWidth => self.s.max_width = plain,
                    _ => self.s.max_height = plain,
                }
                self.anchor_mut().size[size_slot(prop)] = Some(a);
            }
            (P::MarginTop | P::MarginRight | P::MarginBottom | P::MarginLeft, V::Anchored(c)) => {
                let a = self.anchor_length(c);
                *edge(&mut self.s.margin, i) = match plain_fallback(&a) {
                    LengthPercentageAuto::Auto => LengthPercentageAuto::ZERO,
                    l => l,
                };
                self.anchor_mut().margin[i] = Some(a);
            }
            (P::AnchorName, V::AnchorNames(n)) if !n.is_empty() => {
                self.anchor_mut().names = n.clone()
            }
            (P::PositionAnchor, V::PositionAnchor(p))
                if *p != lumen_common::style::PositionAnchor::Normal =>
            {
                self.anchor_mut().position_anchor = p.clone()
            }
            (P::PositionArea, V::PositionArea(Some(a))) => self.anchor_mut().area = Some(*a),
            (P::PositionTryFallbacks, V::TryFallbacks(l)) if !l.is_empty() => {
                self.anchor_mut().try_fallbacks = l.clone()
            }
            (P::PositionTryOrder, V::TryOrder(o))
                if *o != lumen_common::style::TryOrder::Normal =>
            {
                self.anchor_mut().try_order = *o
            }
            (P::Width, V::Length(l)) => self.s.width = self.lpa(l),
            (P::Height, V::Length(l)) => self.s.height = self.lpa(l),
            (P::MinWidth, V::Length(l)) => self.s.min_width = self.lpa(l),
            (P::MinHeight, V::Length(l)) => self.s.min_height = self.lpa(l),
            (P::MaxWidth, V::Length(l)) => self.s.max_width = self.lpa(l),
            (P::MaxHeight, V::Length(l)) => self.s.max_height = self.lpa(l),
            (P::AspectRatio, V::AspectRatio(a)) => self.s.aspect_ratio = *a,
            (P::MarginTop | P::MarginRight | P::MarginBottom | P::MarginLeft, V::Length(l)) => {
                let c = self.lpa(l);
                *edge(&mut self.s.margin, i) = c;
            }
            (P::PaddingTop | P::PaddingRight | P::PaddingBottom | P::PaddingLeft, V::Length(l)) => {
                let c = self.lp(l);
                *edge(&mut self.s.padding, i) = c;
            }
            (
                P::BorderTopWidth | P::BorderRightWidth | P::BorderBottomWidth | P::BorderLeftWidth,
                V::Length(l),
            ) => {
                let c = self.px(l, 0.0).max(0.0);
                *edge(&mut self.s.border_width, i) = c;
            }
            (
                P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle,
                V::BorderStyle(b),
            ) => *edge(&mut self.s.border_style, i) = *b,
            (
                P::BorderTopColor | P::BorderRightColor | P::BorderBottomColor | P::BorderLeftColor,
                V::Color(c),
            ) => {
                let (color, origin) =
                    c.resolve_full(self.s.color, self.s.color_origin(ColorSlot::Color), scheme);
                *edge(&mut self.s.border_color, i) = color;
                self.s.set_color_origin(ColorSlot::border(i), origin);
                self.f.border_color_current[i] = matches!(c, ColorSpec::CurrentColor);
            }
            (
                P::BorderTopLeftRadius
                | P::BorderTopRightRadius
                | P::BorderBottomRightRadius
                | P::BorderBottomLeftRadius,
                V::Radius(h, v),
            ) => {
                self.s.border_radius[i] = CornerRadius {
                    x: self.lp(h),
                    y: self.lp(v),
                };
            }
            (P::BackgroundColor, V::Color(c)) => {
                let (color, origin) =
                    c.resolve_full(self.s.color, self.s.color_origin(ColorSlot::Color), scheme);
                self.s.background_color = color;
                self.s.set_color_origin(ColorSlot::BackgroundColor, origin);
            }
            (P::BackgroundImage, V::Image(u, g, extras)) => {
                let ratio = self.ctx.media.device_pixel_ratio;
                let (url, density) = match u {
                    Some(u) => {
                        let (url, density) = u.pick(ratio);
                        (Some((**url).clone()), density)
                    }
                    None => (None, 1.0),
                };
                self.s.background_image = url;
                self.f.image_density = density;
                self.s.background_layers = Arc::from([]);
                self.s.background_gradients = Arc::from([]);
                self.f.gradient = g.clone();
                self.f.image_extras = extras.clone();
            }
            (
                P::BackgroundPositionX
                | P::BackgroundPositionY
                | P::BackgroundSize
                | P::BackgroundRepeat,
                V::Layers(list),
            ) => {
                // The first entry is the first layer's; the list is kept
                // for the further layers (`finish`).
                self.apply(prop, &list[0]);
                self.f.bg_lists[bg_list_slot(prop)] = Some(list.clone());
            }
            (P::BoxShadow, V::Shadows(list)) => {
                let current = self.s.color;
                let shadows: Arc<[BoxShadow]> = list
                    .iter()
                    .map(|s| s.compute(|l| self.px(l, 0.0), current, scheme))
                    .collect();
                self.s.box_shadow = shadows;
            }
            (P::ClipPath, V::ClipPath(spec)) => {
                self.s.clip_path = spec.as_deref().map(|c| Arc::new(self.clip_path(c)));
            }
            (P::MixBlendMode, V::Blend(b)) => self.s.mix_blend_mode = *b,
            (P::Filter | P::BackdropFilter, V::Filter(list)) => {
                let current = self.s.color;
                let ops: Arc<[FilterOp]> = list
                    .iter()
                    .map(|f| match f {
                        FilterSpec::Op(op) => op.clone(),
                        FilterSpec::Blur(l) => FilterOp::Blur(self.px(l, 0.0).max(0.0)),
                        FilterSpec::Url(url) => {
                            let url = match url.starts_with('#') {
                                true => url.clone(),
                                false => match self.ctx.base.join(url) {
                                    Ok(u) => Arc::from(u.as_str()),
                                    Err(_) => url.clone(),
                                },
                            };
                            FilterOp::Svg(Arc::new(SvgFilter::find(self.ctx.doc, &url)))
                        }
                        FilterSpec::DropShadow(s) => {
                            let b = s.compute(|l| self.px(l, 0.0), current, scheme);
                            FilterOp::DropShadow {
                                x: b.offset_x,
                                y: b.offset_y,
                                blur: b.blur,
                                color: b.color,
                            }
                        }
                    })
                    .collect();
                if prop == P::Filter {
                    self.s.filter = ops;
                } else {
                    self.s.backdrop_filter = ops;
                }
            }
            (P::TextShadow, V::Shadows(list)) => {
                let current = self.s.color;
                self.s.text_shadow = list
                    .iter()
                    .map(|s| s.compute(|l| self.px(l, 0.0), current, scheme))
                    .collect();
            }
            (P::ContainerType, V::ContainerType(t)) => self.s.container_type = *t,
            (P::BackgroundClip, V::BackgroundClip(c)) => self.s.background_clip = *c,
            (P::ContainerName, V::ContainerNames(n)) => self.s.container_name = n.clone(),
            (P::MaskImage, V::Mask(m)) => {
                self.s.mask_image = match m {
                    layers::MaskSpec::Image(m) => m.clone(),
                    layers::MaskSpec::Gradient(g) => {
                        lumen_common::style::MaskImage::Gradient(Arc::new(self.gradient(g)))
                    }
                }
            }
            (
                P::BackgroundPositionX
                | P::BackgroundPositionY
                | P::BackgroundSize
                | P::BackgroundRepeat
                | P::MaskPositionX
                | P::MaskPositionY
                | P::MaskSize
                | P::MaskRepeat,
                V::Pos(_) | V::LayerSize(_) | V::Repeat(..),
            ) => {
                let computed = self.layer_value(v);
                let slot = if matches!(
                    prop,
                    P::MaskPositionX | P::MaskPositionY | P::MaskSize | P::MaskRepeat
                ) {
                    &mut self.s.mask_geometry
                } else {
                    &mut self.s.background_geometry
                };
                copy_geometry(prop, slot, &computed);
            }
            (P::Color, V::Color(c)) => {
                let inherited_origin = self.s.color_origin(ColorSlot::Color);
                let (color, origin) = c.resolve_full(self.parent.color, inherited_origin, scheme);
                self.s.color = color;
                self.s.set_color_origin(ColorSlot::Color, origin);
            }
            (P::FontFamily, V::FontFamily(f)) => self.s.font_family = f.clone(),
            (P::FontSize, V::Length(l)) => {
                let pf = self.parent.font_size;
                let (ex, ch, _, cap) = if l.needs_metrics() {
                    self.ctx.font_metrics(self.parent)
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                };
                let (cqw, cqh) = self.cq_units(l);
                let lctx = LenCtx {
                    em: pf,
                    rem: if self.is_root {
                        16.0
                    } else {
                        self.ctx.root_font.get()
                    },
                    ex,
                    ch,
                    cap,
                    vw: self.ctx.media.viewport.width,
                    vh: self.ctx.media.viewport.height,
                    cqw,
                    cqh,
                    // `font-size` computes before `line-height`, so `lh`
                    // is the parent's used line height here.
                    lh: if l.uses_lh_units() {
                        self.ctx.used_line_height(self.parent)
                    } else {
                        0.0
                    },
                    rlh: if l.uses_lh_units() {
                        if self.is_root {
                            19.2
                        } else {
                            self.ctx.root_line_height.get()
                        }
                    } else {
                        0.0
                    },
                };
                self.s.font_size = l.px(&lctx, pf).max(0.0);
                self.s.font_size_fixed = self.parent.font_size_fixed || !l.is_font_relative();
            }
            (P::FontSize, V::Number(px)) => {
                self.s.font_size = *px;
                self.s.font_size_fixed = false;
            }
            (P::FontWeight, V::FontWeight(w)) => {
                let p = self.parent.font_weight.0;
                self.s.font_weight = FontWeight(match w {
                    WeightSpec::Abs(n) => *n,
                    WeightSpec::Bolder => match p {
                        0..350 => 400,
                        350..550 => 700,
                        _ => 900,
                    },
                    WeightSpec::Lighter => match p {
                        0..100 => p,
                        100..550 => 100,
                        550..750 => 400,
                        _ => 700,
                    },
                });
            }
            (P::FontStyle, V::FontStyle(f)) => self.s.font_style = *f,
            (P::LineHeight, V::LineHeight(l)) => {
                let fs = self.s.font_size;
                self.s.line_height = match l {
                    LineHeightSpec::Normal => LineHeight::Normal,
                    LineHeightSpec::Number(n) => LineHeight::Number(*n),
                    LineHeightSpec::Len(len) => LineHeight::Px(self.px(len, fs).max(0.0)),
                };
            }
            (P::LetterSpacing, V::Length(l)) => {
                self.s.letter_spacing = self.px(l, self.s.font_size);
            }
            (P::WordSpacing, V::Length(l)) => self.s.word_spacing = self.px(l, self.s.font_size),
            (P::TextAlign, V::TextAlign(t)) => self.s.text_align = *t,
            // Centered unless an ancestor says otherwise.
            (P::TextAlign, V::Flag(_)) => {
                self.s.text_align = match self.parent.text_align {
                    TextAlign::Start => TextAlign::Center,
                    inherited => inherited,
                };
            }
            (P::TextDecorationLine, V::TextDecoration(d)) => self.s.text_decoration_line = *d,
            (P::TextDecorationColor, V::Color(ColorSpec::CurrentColor)) => {
                self.f.deco_color_current = true;
            }
            (P::TextDecorationColor, V::Color(c)) => {
                let (color, origin) =
                    c.resolve_full(self.s.color, self.s.color_origin(ColorSlot::Color), scheme);
                self.s.text_decoration_color = color;
                self.s
                    .set_color_origin(ColorSlot::TextDecorationColor, origin);
                self.f.deco_color_current = false;
            }
            (P::TextDecorationStyle, V::DecorationStyle(x)) => self.s.text_decoration_style = *x,
            (P::TextDecorationThickness, V::Thickness(t)) => {
                self.s.text_decoration_thickness = match t {
                    None => DecorationThickness::FromFont,
                    Some(LenSpec::Auto) => DecorationThickness::Auto,
                    Some(l) => DecorationThickness::Length(self.lp(l)),
                };
            }
            (P::TextDecorationSkipInk, V::Flag(none)) => self.s.text_decoration_ink = *none,
            (P::TextUnderlineOffset, V::Length(l)) => {
                self.s.text_underline_offset = (*l != LenSpec::Auto).then(|| self.lp(l));
            }
            (P::TextUnderlinePosition, V::UnderlinePosition(p)) => {
                self.s.text_underline_position = *p;
            }
            (P::TextTransform, V::TextTransform(t)) => self.s.text_transform = *t,
            (P::TextIndent, V::Length(l)) => self.s.text_indent = self.lp(l),
            (P::WhiteSpace, V::WhiteSpace(w)) => self.s.white_space = *w,
            (P::WordBreak, V::WordBreak(w)) => self.s.word_break = *w,
            (P::OutlineWidth, V::Length(l)) => self.s.outline_width = self.px(l, 0.0).max(0.0),
            (P::OutlineStyle, V::BorderStyle(b)) => self.s.outline_style = *b,
            (P::OutlineOffset, V::Length(l)) => self.s.outline_offset = self.px(l, 0.0),
            (P::OutlineColor, V::Color(ColorSpec::CurrentColor)) => {
                self.f.outline_color_current = true;
            }
            (P::OutlineColor, V::Color(c)) => {
                let (color, origin) =
                    c.resolve_full(self.s.color, self.s.color_origin(ColorSlot::Color), scheme);
                self.s.outline_color = color;
                self.s.set_color_origin(ColorSlot::OutlineColor, origin);
                self.f.outline_color_current = false;
            }
            (P::LineClamp, V::Integer(n)) => {
                self.s.line_clamp = (*n).clamp(0, u16::MAX as i32) as u16
            }
            (P::BoxOrient, V::BoxOrient(v)) => self.s.box_orient_vertical = *v,
            (P::OverflowWrap, V::OverflowWrap(w)) => self.s.overflow_wrap = *w,
            (P::WhiteSpaceCollapse, V::Collapse(c)) => {
                self.s.white_space = self.s.white_space.with_collapse(*c);
            }
            (P::TextWrapMode, V::WrapMode(w)) => {
                self.s.white_space = self.s.white_space.with_wrap(*w)
            }
            (P::TextWrapStyle, V::WrapStyle(w)) => self.s.text_wrap_style = *w,
            (P::TextBoxTrim, V::TextBoxTrim(t)) => self.s.text_box_trim = *t,
            (P::TextBoxEdge, V::TextBoxEdge(e)) => self.s.text_box_edge = *e,
            (P::VerticalAlign, V::VerticalAlign(va)) => {
                self.s.vertical_align = match va {
                    VAlignSpec::Kw(k) => *k,
                    VAlignSpec::Len(l) => {
                        VerticalAlign::Px(self.px(l, self.ctx.used_line_height(&self.s)))
                    }
                };
            }
            (P::ListStyleType, V::ListStyleType(t)) => self.s.list_style_type = *t,
            (P::ListStylePosition, V::ListStylePosition(p)) => self.s.list_style_position = *p,
            (P::ListStyleImage, V::BorderImageSource(spec)) => {
                self.s.list_style_image = spec.as_ref().map(|s| {
                    Arc::new(match s {
                        layers::ImageSpec::Url(url) => self.image_source(url),
                        layers::ImageSpec::Gradient(g) => {
                            BorderImageSource::Gradient(self.gradient(g))
                        }
                    })
                });
            }
            (P::Cursor, V::Cursor(c)) => self.s.cursor = *c,
            (P::PointerEvents, V::PointerEvents(p)) => self.s.pointer_events = *p,
            (P::UserSelect, V::UserSelect(u)) => self.s.user_select = *u,
            (P::Appearance, V::Appearance(a)) => self.s.appearance = *a,
            (P::AccentColor, V::AutoColor(c)) => {
                let resolved = self.auto_color(c.as_ref(), ColorSlot::AccentColor, scheme);
                self.s.accent_color = resolved;
            }
            (P::CaretColor, V::AutoColor(c)) => {
                let resolved = self.auto_color(c.as_ref(), ColorSlot::CaretColor, scheme);
                self.s.caret_color = resolved;
            }
            (P::TextFillColor, V::AutoColor(c)) => {
                let resolved = self.auto_color(c.as_ref(), ColorSlot::TextFillColor, scheme);
                self.s.text_fill_color = resolved;
            }
            (P::ObjectFit, V::ObjectFit(f)) => self.s.object_fit = *f,
            (P::ObjectPosition, V::ObjectPos(x, y)) => {
                self.s.object_position = (
                    layers::computed_position(x.from_end, self.lp(&x.len)),
                    layers::computed_position(y.from_end, self.lp(&y.len)),
                )
            }
            (P::TextOverflow, V::TextOverflow(t)) => self.s.text_overflow = *t,
            (P::Fill | P::Stroke, V::Paint(p)) => {
                let paint = match p {
                    PaintSpec::None => SvgPaint::None,
                    PaintSpec::Url => SvgPaint::Url,
                    PaintSpec::Color(ColorSpec::CurrentColor) => SvgPaint::CurrentColor,
                    PaintSpec::Color(c) => SvgPaint::Color(c.resolve(self.s.color, scheme)),
                };
                if prop == P::Fill {
                    self.s.fill = paint;
                } else {
                    self.s.stroke = paint;
                }
            }
            (P::StrokeWidth, V::Number(n)) => self.s.stroke_width = Some(*n),
            (P::StrokeWidth, V::Length(l)) => {
                self.s.stroke_width = match self.lpa(l) {
                    LengthPercentageAuto::Px(v) => Some(v),
                    _ => None,
                }
            }
            (P::FlexDirection, V::FlexDirection(d)) => self.s.flex_direction = *d,
            (P::FlexWrap, V::FlexWrap(w)) => self.s.flex_wrap = *w,
            (P::FlexGrow, V::Number(n)) => self.s.flex_grow = *n,
            (P::FlexShrink, V::Number(n)) => self.s.flex_shrink = *n,
            (P::FlexBasis, V::Length(l)) => self.s.flex_basis = self.lpa(l),
            (P::Order, V::Integer(n)) => self.s.order = *n,
            (P::JustifyContent, V::Content(c)) => self.s.justify_content = *c,
            (P::AlignContent, V::Content(c)) => self.s.align_content = *c,
            (P::AlignItems, V::Items(a)) => self.s.align_items = *a,
            (P::AlignSelf, V::AlignSelf(a)) => self.s.align_self = *a,
            (P::JustifyItems, V::Items(a)) => self.s.justify_items = *a,
            (P::JustifySelf, V::AlignSelf(a)) => self.s.justify_self = *a,
            (P::RowGap, V::Length(l)) => self.s.row_gap = self.lp(l),
            (P::ColumnGap, V::Length(l)) => {
                self.s.column_gap_normal = matches!(l, LenSpec::Auto);
                self.s.column_gap = if self.s.column_gap_normal {
                    LengthPercentage::ZERO
                } else {
                    self.lp(l)
                };
            }
            (P::ColumnCount, V::ColumnCount(n)) => self.s.column_count = *n,
            (P::ColumnWidth, V::Length(l)) => self.s.column_width = self.lpa(l),
            (P::ColumnFill, V::Flag(b)) => self.s.column_fill_auto = *b,
            (P::ColumnSpan, V::Flag(b)) => self.s.column_span_all = *b,
            (P::ColumnRuleWidth, V::Length(l)) => {
                self.s.column_rule_width = self.px(l, 0.0).max(0.0)
            }
            (P::ColumnRuleStyle, V::BorderStyle(b)) => self.s.column_rule_style = *b,
            (P::ColumnRuleColor, V::Color(c)) => {
                let (color, origin) =
                    c.resolve_full(self.s.color, self.s.color_origin(ColorSlot::Color), scheme);
                self.s.column_rule_color = color;
                self.s.set_color_origin(ColorSlot::ColumnRuleColor, origin);
            }
            (P::BreakInside, V::Flag(b)) => self.s.break_inside_avoid = *b,
            (P::BreakBefore, V::Break(b)) => self.s.break_before = *b,
            (P::BreakAfter, V::Break(b)) => self.s.break_after = *b,
            (P::PrintColorAdjust, V::Flag(b)) => self.s.print_color_adjust_exact = *b,
            (P::GridTemplateColumns, V::Tracks(t)) => {
                self.s.grid_template_columns = self.tracks(t);
                set_line_names(&mut self.s, Some(t.names.clone()), None);
                self.f.cols = Some(t.clone());
            }
            (P::GridTemplateRows, V::Tracks(t)) => {
                self.s.grid_template_rows = self.tracks(t);
                set_line_names(&mut self.s, None, Some(t.names.clone()));
                self.f.rows = Some(t.clone());
            }
            (P::GridTemplateAreas, V::Areas(a)) => {
                self.f.areas = a.clone();
                self.s.grid_template_areas =
                    a.as_ref().map_or_else(Arc::default, |a| a.rows.clone());
            }
            (P::GridAutoFlow, V::AutoFlow(f)) => self.s.grid_auto_flow = *f,
            (P::GridAutoColumns, V::Tracks(t)) => self.s.grid_auto_columns = self.tracks(t),
            (P::GridAutoRows, V::Tracks(t)) => self.s.grid_auto_rows = self.tracks(t),
            (P::GridColumnStart, V::GridLine(g)) => {
                self.s.grid_column_start = GridNames::resolve(self.parent_grid, g, false, true);
                self.grid_line_name(2, g);
            }
            (P::GridColumnEnd, V::GridLine(g)) => {
                self.s.grid_column_end = GridNames::resolve(self.parent_grid, g, false, false);
                self.grid_line_name(3, g);
            }
            (P::GridRowStart, V::GridLine(g)) => {
                self.s.grid_row_start = GridNames::resolve(self.parent_grid, g, true, true);
                self.grid_line_name(0, g);
            }
            (P::GridRowEnd, V::GridLine(g)) => {
                self.s.grid_row_end = GridNames::resolve(self.parent_grid, g, true, false);
                self.grid_line_name(1, g);
            }
            (P::BorderCollapse, V::BorderCollapse(b)) => self.s.border_collapse = *b,
            (P::BorderSpacing, V::Spacing(h, v)) => {
                self.s.border_spacing =
                    Size::new(self.px(h, 0.0).max(0.0), self.px(v, 0.0).max(0.0));
            }
            (P::CaptionSide, V::CaptionSide(c)) => self.s.caption_side = *c,
            (P::TableLayout, V::TableLayout(t)) => self.s.table_layout = *t,
            (P::Direction, V::Direction(d)) => self.s.direction = *d,
            (P::WritingMode, V::WritingMode(m)) => self.s.writing_mode = *m,
            (P::UnicodeBidi, V::UnicodeBidi(u)) => self.s.unicode_bidi = *u,
            (P::Content, V::GenContent(c)) => self.s.content = self.content(c),
            (P::CounterReset, V::Counters(c)) => self.s.counter_reset.clone_from(c),
            (P::CounterIncrement, V::Counters(c)) => self.s.counter_increment.clone_from(c),
            (P::CounterSet, V::Counters(c)) => self.s.counter_set.clone_from(c),
            (P::ColorScheme, V::ColorScheme(c)) => {
                use lumen_common::style::ColorSchemeSpec as S;
                self.s.color_scheme = used_scheme(*c, self.ctx.media.color_scheme);
                let bit = |on: bool, b: u8| if on { b } else { 0 };
                self.s.color_scheme_spec = S(bit(c.light, S::LIGHT)
                    | bit(c.dark, S::DARK)
                    | bit(c.only, S::ONLY)
                    | bit(c.dark_first, S::DARK_FIRST));
            }
            // A value of the wrong type cannot come out of the parsers.
            _ => {}
        }
    }

    /// The style's anchor positioning values, made unique for writing.
    fn anchor_mut(&mut self) -> &mut AnchorStyle {
        Arc::make_mut(self.s.anchor.get_or_insert_with(Default::default))
    }

    /// Computed value of a length using anchor functions.
    fn anchor_length(&self, c: &Arc<crate::values::Calc>) -> AnchorLength {
        let spec = LenSpec::Calc(c.clone());
        c.anchor_length(&self.lctx_for(&spec))
    }

    /// The style's `border-image-*` values, made unique for writing.
    fn border_image_mut(&mut self) -> &mut BorderImage {
        Arc::make_mut(
            self.s
                .border_image
                .get_or_insert_with(|| Arc::new(BorderImage::INITIAL)),
        )
    }

    /// The computed gradient of `g` (`currentColor` stops use the final
    /// `color`).
    fn gradient(&self, g: &crate::gradient::GradientSpec) -> Gradient {
        let scheme = self.s.color_scheme;
        let pos = |p: &layers::PosSpec| layers::computed_position(p.from_end, self.lp(&p.len));
        let kind = match &g.kind {
            KindSpec::Linear(d) => GradientKind::Linear(*d),
            KindSpec::Conic { from, x, y } => GradientKind::Conic {
                from: *from,
                position_x: pos(x),
                position_y: pos(y),
            },
            KindSpec::Radial { shape, size, x, y } => GradientKind::Radial {
                shape: *shape,
                size: match size {
                    RadialSizeSpec::Keyword(k) => *k,
                    RadialSizeSpec::Explicit(a, b) => RadialSize::Explicit(self.lp(a), self.lp(b)),
                },
                position_x: pos(x),
                position_y: pos(y),
            },
        };
        let mut origins = Vec::new();
        let mut stops: Vec<ColorStop> = g
            .stops
            .iter()
            .map(|s| {
                let own = self.s.color_origin(ColorSlot::Color);
                let (color, origin) = s.color.resolve_full(self.s.color, own, scheme);
                origins.push(origin);
                ColorStop {
                    color,
                    position: s.position.as_ref().map(|p| self.lp(p)),
                }
            })
            .collect();
        let mut hints: Vec<(usize, LengthPercentage)> =
            g.hints.iter().map(|(i, p)| (*i, self.lp(p))).collect();
        // `rgb()` colors mix in sRGB, any others in oklab.
        let modern = origins.iter().any(Option::is_some);
        let space = match g.interpolation {
            Some(space) if space.is_srgb() && !modern => None,
            None if modern => Some(Interpolation::OKLAB),
            space => space,
        };
        let interpolation = space.map(|space| {
            // Mix in `space` at evenly spread automatic stops; the painter
            // interpolates between them in sRGB.
            const STEPS: usize = 16;
            let mut steps = 1;
            if !space.is_srgb() {
                steps = STEPS;
                let mut out = Vec::with_capacity((stops.len() - 1) * STEPS + 1);
                for (w, o) in stops.windows(2).zip(origins.windows(2)) {
                    let (a, b) = ((w[0].color, o[0]), (w[1].color, o[1]));
                    out.push(w[0]);
                    out.extend((1..STEPS).map(|k| ColorStop {
                        color: space.mix(a, b, k as f32 / STEPS as f32),
                        position: None,
                    }));
                }
                out.extend(stops.last().copied());
                // A hint pins the even mix of its pair.
                for (i, at) in hints.drain(..) {
                    out[i * STEPS + STEPS / 2].position = Some(at);
                }
                stops = out;
            }
            GradientInterpolation {
                text: if modern && space == Interpolation::OKLAB {
                    "".into()
                } else {
                    space.text().into()
                },
                steps: steps as u8,
                origins: origins.into(),
            }
        });
        Gradient {
            kind,
            stops,
            repeating: g.repeating,
            hints,
            interpolation,
        }
    }

    /// The computed gradient layer of `spec` (`currentColor` stops use the
    /// final `color`; without its own geometry it takes its entry of the
    /// longhands).
    fn gradient_layer(&self, spec: &layers::GradientLayerSpec) -> GradientLayer {
        let pos = |p: &layers::PosSpec| layers::computed_position(p.from_end, self.lp(&p.len));
        let geometry = match &spec.geometry {
            Some(gs) => {
                let size = self.layer_value(&Value::LayerSize(gs.size.clone())).size;
                LayerGeometry {
                    size,
                    position_x: pos(&gs.x),
                    position_y: pos(&gs.y),
                    repeat_x: gs.repeat.0,
                    repeat_y: gs.repeat.1,
                    density: 1.0,
                }
            }
            None => self.layer_geometry_at(spec.index),
        };
        GradientLayer {
            gradient: self.gradient(&spec.gradient),
            geometry,
            urls_above: spec.urls_above.min(usize::from(u16::MAX)) as u16,
        }
    }

    /// The geometry of background layer `index`: each longhand's entry for
    /// it (lists repeat), else the longhand's single value.
    fn layer_geometry_at(&self, index: usize) -> LayerGeometry {
        let mut g = *self.s.background_geometry();
        for (slot, prop) in [
            Prop::BackgroundPositionX,
            Prop::BackgroundPositionY,
            Prop::BackgroundSize,
            Prop::BackgroundRepeat,
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(list) = &self.f.bg_lists[slot] {
                let v = self.layer_value(&list[index % list.len()]);
                match prop {
                    Prop::BackgroundPositionX => g.position_x = v.position_x,
                    Prop::BackgroundPositionY => g.position_y = v.position_y,
                    Prop::BackgroundSize => g.size = v.size,
                    _ => (g.repeat_x, g.repeat_y) = (v.repeat_x, v.repeat_y),
                }
            }
        }
        g
    }

    /// The computed `clip-path` shape of `spec`.
    fn clip_path(&self, spec: &ClipPathSpec) -> ClipPath {
        let radius = |r: &RadiusSpec| match r {
            RadiusSpec::Length(l) => ShapeRadius::Length(self.lp(l)),
            RadiusSpec::ClosestSide => ShapeRadius::ClosestSide,
            RadiusSpec::FarthestSide => ShapeRadius::FarthestSide,
        };
        let pos = |p: &layers::PosSpec| layers::computed_position(p.from_end, self.lp(&p.len));
        match spec {
            ClipPathSpec::Inset { insets, radii } => ClipPath::Inset {
                insets: insets.each_ref().map(|l| self.lp(l)),
                radii: radii.each_ref().map(|l| self.lp(l)),
            },
            ClipPathSpec::Circle(r, x, y) => ClipPath::Circle {
                r: radius(r),
                x: pos(x),
                y: pos(y),
            },
            ClipPathSpec::Ellipse(rx, ry, x, y) => ClipPath::Ellipse {
                rx: radius(rx),
                ry: radius(ry),
                x: pos(x),
                y: pos(y),
            },
            ClipPathSpec::Polygon(points) => ClipPath::Polygon(
                points
                    .iter()
                    .map(|(x, y)| (self.lp(x), self.lp(y)))
                    .collect(),
            ),
            ClipPathSpec::Shape {
                even,
                from,
                commands,
            } => ClipPath::Shape {
                even: *even,
                from: (self.lp(&from.0), self.lp(&from.1)),
                commands: commands.iter().map(|c| c.map(&|l| self.lp(l))).collect(),
            },
            ClipPathSpec::Path(d, points) => ClipPath::Path {
                d: d.clone(),
                points: points.clone(),
            },
        }
    }

    /// The image `url` names on this screen.
    fn image_source(&self, url: &layers::ImageUrl) -> BorderImageSource {
        let (url, density) = url.pick(self.ctx.media.device_pixel_ratio);
        BorderImageSource::Url((**url).clone(), density)
    }

    /// Geometry given with a `background` shorthand layer.
    fn own_layer_geometry(&self, gs: &layers::LayerGeomSpec) -> LayerGeometry {
        let pos = |p: &layers::PosSpec| layers::computed_position(p.from_end, self.lp(&p.len));
        LayerGeometry {
            size: self.layer_value(&Value::LayerSize(gs.size.clone())).size,
            position_x: pos(&gs.x),
            position_y: pos(&gs.y),
            repeat_x: gs.repeat.0,
            repeat_y: gs.repeat.1,
            density: 1.0,
        }
    }

    /// `offset-path: path()` as transform functions about the
    /// `transform-origin`: the box's anchor point moves to the point at
    /// `offset-distance` (the path starts at the box's top-left corner) and
    /// turns with the path (`offset-rotate`). Paths laid out in the
    /// containing block (`ray()`, shapes, boxes) are not followed.
    fn offset_ops(&self) -> Vec<MOp> {
        let text = |name: &str| self.s.property_text(name).map(|t| &**t);
        let path = text("offset-path")
            .and_then(|t| t.strip_prefix("path(")?.split_once(')'))
            .and_then(|(d, _)| crate::cssom_value::unquote(&d[d.find('"')?..]))
            .and_then(|d| crate::properties::path_lines(&d));
        let Some(lines) = path else { return Vec::new() };
        let distance = text("offset-distance")
            .and_then(crate::other::length_of)
            .and_then(|l| self.lin(&l))
            .unwrap_or(Lin::linear(0.0, 0.0));
        let Some((x, y, angle)) = crate::motion::along(&lines, distance) else {
            return Vec::new();
        };
        let turn = text("offset-rotate").map_or(angle, |t| {
            let fixed = t
                .trim_start_matches("auto ")
                .trim_end_matches("deg")
                .parse()
                .unwrap_or(0.0);
            fixed + if t.starts_with("auto") { angle } else { 0.0 }
        });
        let origin = self.s.transform_origin;
        let (ox, oy) = (
            crate::motion::lp_to_lin(origin.x),
            crate::motion::lp_to_lin(origin.y),
        );
        let less = |a: Lin, b: Lin| a.add(b.scale(-1.0));
        let to = MOp::Translate(less(Lin::linear(x, 0.0), ox), less(Lin::linear(y, 0.0), oy));
        let mut ops = vec![to, MOp::Rotate(turn)];
        let anchor = text("offset-anchor").and_then(|t| {
            let (x, y) = t.split_once(' ')?;
            let at = |t: &str| self.lin(&crate::other::length_of(t)?);
            Some((at(x)?, at(y)?))
        });
        if let Some((ax, ay)) = anchor {
            ops.push(MOp::Translate(less(ox, ax), less(oy, ay)));
        }
        ops
    }

    /// `perspective` and `transform-style`.
    fn finish_space(&mut self) {
        use lumen_common::style::{Contain as C, Space};
        if self.s.texts.is_none() {
            return;
        }
        let s = &self.s;
        let length = |t: &str| Some(lin_to_lp(self.lin(&crate::other::length_of(t)?)?));
        let perspective = s
            .property_text("perspective")
            .and_then(|t| length(t))
            .map(|l| l.resolve(0.0));
        // Whatever groups its contents flattens them.
        let shown = |o: Overflow| matches!(o, Overflow::Visible | Overflow::Clip);
        let preserve = s
            .property_text("transform-style")
            .is_some_and(|t| &**t == "preserve-3d")
            && shown(s.overflow_x)
            && shown(s.overflow_y)
            && s.opacity >= 1.0
            && s.filter.is_empty()
            && s.clip_path.is_none()
            && s.clip.is_none()
            && s.mask_image.is_none()
            && s.mix_blend_mode == lumen_common::style::BlendMode::Normal
            && !self.f.isolate_parts[0]
            && s.contain.0 & (C::PAINT | C::STRICT | C::CONTENT) == 0;
        let space = (perspective.is_some() || preserve).then(|| {
            let center = LengthPercentage::Percent(0.5);
            let origin = s.property_text("perspective-origin").and_then(|t| {
                let (x, y) = crate::cssom_value::position(t)?;
                Some((length(&x)?, length(&y)?))
            });
            let (origin_x, origin_y) = origin.unwrap_or((center, center));
            Arc::new(Space {
                perspective,
                origin_x,
                origin_y,
                preserve,
            })
        });
        self.s.space = space;
    }

    /// The style before zooming, except that its borders and outline are as
    /// wide as after it, and how much to zoom it
    /// ([`ComputedStyle::zoomed_by`]).
    fn finish(mut self) -> (ComputedStyle, Option<GridNames>, f32) {
        let parent = self.parent;
        let zoom = self.zoom();
        let isolated = self.f.isolate_parts.iter().any(|&f| f);
        let captured = self.s.texts.is_some()
            && self
                .s
                .property_text("view-transition-name")
                .is_some_and(|t| &**t != "none");
        self.s.isolate = isolated || captured;
        if captured && !isolated {
            self.s
                .set_property_text("isolation", false, Some("auto".into()));
        }
        if self.f.transform_parts.iter().any(Option::is_some)
            || self.f.motion_parts.iter().any(Option::is_some)
            || self.f.motion_transform.is_some()
            || self.s.property_text("offset-path").is_some()
        {
            let all = match self.f.motion_transform.take() {
                Some(ops) => ops,
                None => self.composed_transform(),
            };
            (self.s.transform, self.s.transform_matrix) = self.ops_to_transform(&all);
        }
        self.finish_space();
        if let Some(extras) = self.f.image_extras.take() {
            let layers: Vec<ImageLayer> = extras
                .layers
                .iter()
                .map(|l| {
                    let (url, density) = l.url.pick(self.ctx.media.device_pixel_ratio);
                    let mut geometry = match &l.geometry {
                        Some(gs) => self.own_layer_geometry(gs),
                        None => self.layer_geometry_at(l.index),
                    };
                    geometry.density = density;
                    ImageLayer {
                        url: (**url).clone(),
                        geometry,
                    }
                })
                .collect();
            // The first URL layer takes its own entry of the lists.
            if extras.url_index != 0 && self.f.bg_lists.iter().any(Option::is_some) {
                let g = self.layer_geometry_at(extras.url_index);
                self.s.background_geometry = (g != LayerGeometry::INITIAL).then(|| Arc::new(g));
            }
            self.s.background_layers = layers.into();
        }
        // (After the longhands, which know nothing of it.)
        let density = self.f.image_density;
        if self.s.background_geometry().density != density {
            set_geometry(&mut self.s.background_geometry, |g| g.density = density);
        }
        if let Some(specs) = self.f.gradient.take() {
            self.s.background_gradients = specs
                .iter()
                .map(|s| Arc::new(self.gradient_layer(s)))
                .collect();
        }
        let s = &mut self.s;

        // Text in another writing mode is a box in its line (CSS Writing
        // Modes 4 §3.1).
        if s.display == Display::Inline
            && s.writing_mode != self.parent.writing_mode
            && !self.is_root
        {
            s.display = Display::InlineBlock;
        }

        // A vertical `-webkit-box` with a clamp is a block container, whose
        // children stay inline (as Chrome computes it).
        if s.line_clamp > 0 && s.box_orient_vertical {
            let display = match s.property_text("display").map(|t| &**t) {
                Some("-webkit-box") => Some(Display::Block),
                Some("-webkit-inline-box") => Some(Display::InlineBlock),
                _ => None,
            };
            if let Some(display) = display {
                s.display = display;
                s.flow_root = true;
                s.set_property_text("display", false, None);
            }
        }

        // CSS Overflow 3 §3 (as Chrome computes it): `visible` beside an
        // axis that is neither `visible` nor `clip` computes to `auto`.
        let scrolls = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
        if s.overflow_y == Overflow::Visible && scrolls(s.overflow_x) {
            s.overflow_y = Overflow::Auto;
        } else if s.overflow_x == Overflow::Visible && scrolls(s.overflow_y) {
            s.overflow_x = Overflow::Auto;
        }

        // CSS 2 §9.7: position vs. float vs. display.
        if matches!(s.position, Position::Absolute | Position::Fixed) {
            s.float = Float::None;
        }
        // (Scroll buttons and markers are not laid out in their element.)
        let parent_is_container = !self.is_root
            && !self.el.name.starts_with("::scroll-")
            && parent.holds_items
            && !matches!(
                self.pseudo,
                Some(PseudoElement::Marker | PseudoElement::FirstLine | PseudoElement::FirstLetter)
            );
        s.block_origin = s.is_out_of_flow() && !s.display.is_inline_level();
        if self.is_root || s.is_out_of_flow() || parent_is_container {
            let display = blockify(s.display);
            if s.inline_list_item {
                s.flow_root = s.display == Display::InlineBlock;
                s.display = Display::ListItem;
                s.inline_list_item = false;
            } else if display != s.display {
                if s.texts.is_some() {
                    let legacy_box =
                        s.property_text("display").map(|t| &**t) == Some("-webkit-inline-box");
                    let text = legacy_box.then(|| Arc::from("-webkit-box"));
                    s.set_property_text("display", false, text);
                }
                s.display = display;
            }
        }
        s.holds_items = match s.display {
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => true,
            Display::Contents => !self.is_root && parent.holds_items,
            _ => false,
        };
        // Chrome: a form control with an appearance (`<button>`, `<input>`,
        // `<select>`, `<textarea>`, …) is atomic: `inline` computes to
        // `inline-block`.
        let control = self.pseudo.is_none() && is_appearance_control(self.el);
        if control {
            // (Nor is any the box of a table: GOV.UK's search field is a
            // `table-cell`.)
            s.display = match s.display {
                Display::Inline if s.appearance == Appearance::Auto => Display::InlineBlock,
                Display::Table => Display::Block,
                Display::InlineTable
                | Display::TableRowGroup
                | Display::TableRow
                | Display::TableCell
                | Display::TableCaption
                | Display::TableColumn => Display::InlineBlock,
                other => other,
            };
        }
        s.native_frame &= control;
        // The native check box and radio button have no frame of their own:
        // padding and border do not apply (`LayoutTheme::AdjustStyle`).
        if control
            && s.appearance == Appearance::Auto
            && matches!(
                InputType::of(self.el),
                Some(InputType::Checkbox | InputType::Radio)
            )
        {
            s.padding = Edges::all(LengthPercentage::ZERO);
            s.border_width = Edges::all(0.0);
        }

        // Text decorations propagate to in-flow, non-atomic descendants.
        let atomic = matches!(
            s.display,
            Display::InlineBlock | Display::InlineTable | Display::InlineFlex | Display::InlineGrid
        );
        let propagate = !self.is_root && !atomic && !s.is_out_of_flow();
        let color_origin = s.color_origin(ColorSlot::Color);
        if self.f.deco_color_current {
            s.text_decoration_color = s.color;
            s.set_color_origin(ColorSlot::TextDecorationColor, color_origin);
        }
        if !propagate {
            s.decorations = None;
        }
        // A `display: contents` element has no box to decorate: its own
        // lines reach neither its text nor its children (Chrome).
        if !s.text_decoration_line.is_none() && s.display != Display::Contents {
            let own = AppliedDecoration {
                line: s.text_decoration_line,
                style: s.text_decoration_style,
                // The lines of `currentcolor` match the glyphs' fill.
                color: match s.text_fill_color {
                    Some(fill) if self.f.deco_color_current => fill,
                    _ => s.text_decoration_color,
                },
                thickness: s.text_decoration_thickness,
                underline_offset: s.text_underline_offset,
                underline_position: s.text_underline_position,
                skip_ink: !s.text_decoration_ink,
                font_size: s.font_size,
            };
            let outer = s.decorations.as_deref().unwrap_or_default();
            s.decorations = Some(outer.iter().copied().chain([own]).collect());
        }

        // Borders: `currentColor` initial, widths zeroed without a style,
        // snapped to device pixels like browsers do.
        let dpr = self.ctx.media.device_pixel_ratio.max(0.01);
        let color_origin = s.color_origin(ColorSlot::Color);
        s.border_unset = self.f.border_color_current.contains(&true)
            && !matches!(
                self.el.name.as_str(),
                "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "colgroup" | "col"
            );
        for i in 0..4 {
            if self.f.border_color_current[i] {
                *edge(&mut s.border_color, i) = s.color;
                s.set_color_origin(ColorSlot::border(i), color_origin);
            }
            let style = edge_get(&s.border_style, i);
            let w = edge(&mut s.border_width, i);
            if matches!(style, BorderStyle::None | BorderStyle::Hidden) {
                *w = 0.0;
            } else if *w > 0.0 {
                *w = ((*w * zoom * dpr).floor() / dpr).max(1.0 / dpr);
            }
        }
        for (k, _) in self.f.stretch.iter().enumerate().filter(|(_, on)| **on) {
            stretch_size(s, k, zoom);
        }

        if self.f.outline_color_current {
            s.outline_color = s.color;
            s.set_color_origin(ColorSlot::OutlineColor, color_origin);
        }
        let whole = |v: f32| ((v.abs() * zoom * dpr).floor() / dpr).max(1.0 / dpr);
        if s.outline_width > 0.0 {
            s.outline_width = whole(s.outline_width);
        }
        if s.outline_offset != 0.0 {
            s.outline_offset = whole(s.outline_offset).copysign(s.outline_offset) / zoom;
        }

        self.s.containment = containment(&self.s);
        self.s.contains_fixed = !self.is_root && contains_fixed(&self.s);
        let mut grid = GridNames::build(
            self.f.rows.as_deref(),
            self.f.cols.as_deref(),
            self.f.areas.as_deref(),
        );
        for row in [true, false] {
            let (s, p) = (&self.s, self.parent);
            let (name, place, tracks) = if row {
                let place = (s.grid_row_start, s.grid_row_end);
                ("grid-template-rows", place, &p.grid_template_rows)
            } else {
                let place = (s.grid_column_start, s.grid_column_end);
                ("grid-template-columns", place, &p.grid_template_columns)
            };
            if s.property_text(name)
                .is_some_and(|t| t.starts_with("subgrid"))
            {
                grid = GridNames::inherit(grid, self.parent_grid, place, tracks.len(), row);
            }
        }
        (self.s, grid, zoom)
    }
}

/// `<length-percentage>` as computed text.
fn lp_text(v: LengthPercentage) -> String {
    use crate::cssom_value::num;
    match v {
        LengthPercentage::Px(v) => format!("{}px", num(f64::from(v))),
        LengthPercentage::Percent(p) => format!("{}%", num(f64::from(p * 100.0))),
        LengthPercentage::Calc(c) => {
            let (sign, px) = if c.px < 0.0 {
                ('-', -c.px)
            } else {
                ('+', c.px)
            };
            format!(
                "calc({}% {sign} {}px)",
                num(f64::from(c.percent * 100.0)),
                num(f64::from(px))
            )
        }
    }
}

/// CSS Display §2.7 blockification.
fn blockify(d: Display) -> Display {
    match d {
        Display::Inline | Display::InlineBlock => Display::Block,
        Display::InlineFlex => Display::Flex,
        Display::InlineGrid => Display::Grid,
        Display::InlineTable => Display::Table,
        Display::TableRowGroup
        | Display::TableRow
        | Display::TableCell
        | Display::TableCaption
        | Display::TableColumn => Display::Block,
        other => other,
    }
}

/// The clock of CSS animations and transitions.
#[cfg(not(test))]
fn motion_now() -> std::time::Instant {
    std::time::Instant::now()
}

/// The test clock: real until a test sets it, then only [`tests::advance`]
/// moves it.
#[cfg(test)]
fn motion_now() -> std::time::Instant {
    MOTION_NOW.get().unwrap_or_else(std::time::Instant::now)
}

#[cfg(test)]
thread_local! {
    /// Elements styled (including aux recomputations) on this thread.
    static STYLED: Cell<usize> = const { Cell::new(0) };
    /// Those of them that rules were matched for.
    static MATCHED: Cell<usize> = const { Cell::new(0) };
    /// Styles made from all their declarations.
    static BUILT: Cell<usize> = const { Cell::new(0) };
    static MOTION_NOW: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
}

#[cfg(test)]
mod tests {
    static NO_SIZES: std::sync::LazyLock<
        std::collections::HashMap<lumen_common::dom::NodeId, lumen_common::style::ContainerSize>,
    > = std::sync::LazyLock::new(std::collections::HashMap::new);
    use lumen_common::fakes::{DocBuilder, FixedWidthText};
    use lumen_common::style::{ColorScheme, LengthPercentage, LengthPercentageAuto, StyleEngine};

    use super::*;
    use crate::CssEngine;
    use lumen_common::dom::Attribute;
    use lumen_common::style::{MotionChange, MotionEvent};

    const CSS: &str = "
        :root { --gap: 3px }
        .wide { --gap: 9px }
        .same { --gap: 3px }
        .thick { padding-top: 2px }
        span { margin-left: var(--gap) }
        div:has(> .mark) { z-index: 1 }
        div:has(> .deep) span { padding-left: 4px }
        .js .tgt { padding-top: 5px }
        .js + .tgt { padding-bottom: 6px }
    ";

    fn styled() -> usize {
        STYLED.with(|c| c.replace(0))
    }

    struct Fixture {
        engine: CssEngine,
        sheets: Vec<Arc<dyn Stylesheet>>,
        media: MediaContext,
        doc: Document,
    }

    impl Fixture {
        /// `<html><head><body>` with 200 `<div><span>`.
        fn new() -> Fixture {
            let engine = CssEngine::new();
            let base = Url::parse("https://example.com/").unwrap();
            let sheets = vec![engine.parse_stylesheet(CSS, &base, &[])];
            let mut b = DocBuilder::new("https://example.com/")
                .open("html", &[])
                .open("head", &[])
                .close()
                .open("body", &[]);
            for _ in 0..200 {
                b = b.open("div", &[]).open("span", &[]).close().close();
            }
            let mut doc = b.close().close().finish();
            doc.set_change_tracking(true);
            Fixture {
                engine,
                sheets,
                media: MediaContext {
                    viewport: Size::new(800.0, 600.0),
                    device_pixel_ratio: 1.0,
                    color_scheme: ColorScheme::Light,
                    scripting: false,
                    print: false,
                },
                doc,
            }
        }

        fn input(&self) -> StyleInput<'_> {
            StyleInput {
                document: &self.doc,
                author_sheets: &self.sheets,
                scoped_sheets: &[],
                container_sizes: &NO_SIZES,
                media: &self.media,
                text: &FixedWidthText,
            }
        }

        fn compute(&self) -> StyleMap {
            self.engine.compute_styles(&self.input())
        }

        fn restyle(&mut self, map: &mut StyleMap) -> StyleDamage {
            let changes = self.doc.take_changes();
            self.engine.restyle(&self.input(), map, &changes)
        }

        fn root(&self) -> NodeId {
            self.doc.document_element().unwrap()
        }

        fn spans(&self) -> Vec<NodeId> {
            self.doc
                .descendants(self.doc.root())
                .filter(|&n| self.doc.element(n).is_some_and(|e| e.is("span")))
                .collect()
        }

        /// `map` equals a full recompute (which resets the counter).
        fn assert_fresh(&self, map: &StyleMap) {
            let fresh = self.compute();
            for id in self.doc.ids() {
                assert_eq!(map.get(id), fresh.get(id), "{id:?}");
            }
            styled();
        }
    }

    fn margin(map: &StyleMap, id: NodeId) -> LengthPercentageAuto {
        map.get(id).unwrap().margin.left
    }

    #[test]
    fn root_change_without_custom_property_change_stays_local() {
        let mut f = Fixture::new();
        let mut map = f.compute();
        assert_eq!(styled(), 403);
        // A non-inherited change on the root recomputes only the root: the
        // children inherit nothing new, and the custom properties every
        // span uses are unchanged.
        let root = f.root();
        f.doc.set_attribute(root, "class", "thick");
        assert_eq!(f.restyle(&mut map), StyleDamage::Relayout);
        assert_eq!(styled(), 1);
        // Equal custom properties from another rule: only the root again.
        f.doc.set_attribute(root, "class", "same");
        f.restyle(&mut map);
        assert_eq!(styled(), 1);
        f.assert_fresh(&map);
    }

    #[test]
    fn inherited_properties_reach_children_non_inherited_ones_do_not() {
        let mut f = Fixture::new();
        let mut map = f.compute();
        let spans = f.spans();
        let div = f.doc.node(spans[3]).parent().unwrap();
        styled();
        // `opacity` is not inherited: the child's style cannot change.
        f.doc.set_attribute(div, "style", "opacity:0.4");
        f.restyle(&mut map);
        assert_eq!(styled(), 1, "only the div");
        // `color` is: the child is recomputed (and its color changes).
        f.doc.set_attribute(div, "style", "color:#123456");
        f.restyle(&mut map);
        assert_eq!(styled(), 2, "the div and its span");
        f.assert_fresh(&map);
    }

    /// A state restyles what a rule can style because of it, not everything
    /// its last selector part names: here there is no toolbar.
    #[test]
    fn a_state_restyles_only_where_the_whole_selector_can_match() {
        let mut f = Fixture::new();
        let base = Url::parse("https://example.com/").unwrap();
        let css = ".toolbar .panel:active span { color: red } span { color: blue }";
        f.sheets = vec![f.engine.parse_stylesheet(css, &base, &[])];
        let div = f.doc.node(f.spans()[3]).parent().unwrap();
        let body = f.doc.node(div).parent().unwrap();
        f.doc.set_attribute(body, "class", "panel");
        f.doc.take_changes();
        let mut map = f.compute();
        styled();
        for el in [f.root(), body, div] {
            f.doc.set_element_state(el, ElementState::ACTIVE, true);
        }
        f.restyle(&mut map);
        let n = styled();
        assert!(n <= 4, "{n} elements restyled");
        f.assert_fresh(&map);
    }

    /// Many rules with `:has()` in front of their subject look through the
    /// document together, not each on its own (CNN has hundreds).
    #[test]
    fn has_rules_search_their_subjects_together() {
        let mut f = Fixture::new();
        let base = Url::parse("https://example.com/").unwrap();
        let css: String = (0..100)
            .map(|i| format!("body:has(.a{i}) .b{i} {{ color: red }} "))
            .collect();
        f.sheets = vec![f.engine.parse_stylesheet(&css, &base, &[])];
        let spans = f.spans();
        f.doc.set_attribute(spans[7], "class", "b7");
        f.doc.take_changes();
        let mut map = f.compute();
        let new = f
            .doc
            .create_element("i", vec![lumen_common::dom::Attribute::new("class", "a7")]);
        f.doc.append_child(spans[3], new);
        crate::deps::WALKED.take();
        f.restyle(&mut map);
        let walked = crate::deps::WALKED.take();
        assert!(walked <= 2 * f.doc.len(), "{walked} of {}", f.doc.len());
        f.assert_fresh(&map);
    }

    /// A page may have hundreds of shadow roots with sheets of their own and
    /// ask for a style after every change: the roots are grouped again only
    /// when they or their sheets change, and no list is indexed twice.
    #[test]
    fn shadow_roots_are_grouped_when_they_change() {
        use lumen_common::dom::ShadowRootData;
        use lumen_common::style::ScopedSheets;
        let engine = CssEngine::new();
        let base = Url::parse("https://example.com/").unwrap();
        let mut doc = DocBuilder::new("https://example.com/")
            .open("html", &[])
            .open("body", &[])
            .close()
            .close()
            .finish();
        let body = doc.elements_by_tag("body").next().unwrap();
        let shared = engine.parse_stylesheet("p{z-index:1}", &base, &[]);
        let mut scoped = Vec::new();
        for i in 0..20 {
            let host = doc.create_element("div", Vec::new());
            doc.append_child(body, host);
            let scope = doc.attach_shadow(host, ShadowRootData::default()).unwrap();
            let own = engine.parse_stylesheet(&format!("p{{z-index:{i}}}"), &base, &[]);
            let sheets = match i % 2 {
                0 => vec![shared.clone()],
                _ => vec![shared.clone(), own],
            };
            scoped.push(ScopedSheets { scope, sheets });
        }
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let scopes = |scoped: &[ScopedSheets], old: Option<&Arc<Scopes>>| {
            let input = StyleInput {
                document: &doc,
                author_sheets: &[],
                scoped_sheets: scoped,
                container_sizes: &NO_SIZES,
                media: &media,
                text: &FixedWidthText,
            };
            Scopes::new(&input, false, old)
        };
        let first = scopes(&scoped, None);
        assert_eq!((first.groups.len(), first.of.len()), (11, 20));
        assert!(Arc::ptr_eq(&first, &scopes(&scoped, Some(&first))));

        // One more, one less, other sheets: the rest keeps its index.
        for change in 0..3 {
            let mut scoped = scoped.clone();
            let (from, to) = match change {
                0 => (scoped.remove(3).scope, None),
                1 => {
                    let s = scoped.pop().unwrap();
                    let short = scopes(&scoped, Some(&first));
                    scoped.push(s);
                    let long = scopes(&scoped, Some(&short));
                    assert!(!Arc::ptr_eq(&short, &long));
                    (scoped[19].scope, Some(2))
                }
                _ => {
                    scoped[3].sheets.pop();
                    (scoped[3].scope, Some(1))
                }
            };
            let now = scopes(&scoped, Some(&first));
            assert_eq!(now.key_of(&from).map(<[usize]>::len), to, "{change}");
            for s in scoped.iter().filter(|s| s.scope != from) {
                assert_eq!(now.key_of(&s.scope), first.key_of(&s.scope));
                let index = |of: &Scopes| of.groups[of.of[&s.scope]].index.clone();
                assert!(Arc::ptr_eq(&index(&now), &index(&first)));
            }
        }
    }

    #[test]
    fn cascade_layers_lose_to_unlayered_and_reverse_for_important() {
        let engine = CssEngine::new();
        let base = Url::parse("https://example.com/").unwrap();
        // Later sheet, but inside a layer: unlayered rules still win normal
        // declarations; `!important` reverses layer order.
        let sheets = vec![
            engine.parse_stylesheet(
                ".x{z-index:1} .y{z-index:1!important} .z{z-index:1!important}",
                &base,
                &[],
            ),
            engine.parse_stylesheet(
                "@layer brand{.x{z-index:2} .y{z-index:2!important} .z{z-index:2}}",
                &base,
                &[],
            ),
        ];
        let mut doc = DocBuilder::new("https://example.com/")
            .open("html", &[])
            .open("head", &[])
            .close()
            .open("body", &[])
            .open("div", &[("id", "x"), ("class", "x")])
            .close()
            .open("div", &[("id", "y"), ("class", "y")])
            .close()
            .open("div", &[("id", "z"), ("class", "z")])
            .close()
            .close()
            .close()
            .finish();
        doc.set_change_tracking(true);
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let text = FixedWidthText;
        let input = StyleInput {
            document: &doc,
            author_sheets: &sheets,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media: &media,
            text: &text,
        };
        let map = engine.compute_styles(&input);
        let find = |id: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
                .unwrap()
        };
        assert_eq!(
            map.get(find("x")).unwrap().z_index,
            Some(1),
            "unlayered normal wins"
        );
        assert_eq!(
            map.get(find("y")).unwrap().z_index,
            Some(2),
            "layered important beats unlayered important"
        );
        assert_eq!(
            map.get(find("z")).unwrap().z_index,
            Some(1),
            "unlayered important beats layered normal"
        );
    }

    #[test]
    fn custom_property_change_reaches_every_user() {
        let mut f = Fixture::new();
        let mut map = f.compute();
        let root = f.root();
        let spans = f.spans();
        assert_eq!(margin(&map, spans[150]), LengthPercentageAuto::Px(3.0));
        f.doc.set_attribute(root, "class", "wide");
        f.restyle(&mut map);
        assert!(
            spans
                .iter()
                .all(|&s| margin(&map, s) == LengthPercentageAuto::Px(9.0))
        );
        // Overridden lower down: only that subtree sees the old value.
        let div = f.doc.node(spans[7]).parent().unwrap();
        f.doc.set_attribute(div, "style", "--gap: 3px");
        styled();
        f.restyle(&mut map);
        assert_eq!(
            styled(),
            2,
            "the div, its span (the root's custom properties are kept)"
        );
        assert_eq!(margin(&map, spans[7]), LengthPercentageAuto::Px(3.0));
        assert_eq!(margin(&map, spans[8]), LengthPercentageAuto::Px(9.0));
        f.doc.set_attribute(root, "class", "");
        f.restyle(&mut map);
        f.assert_fresh(&map);
    }

    /// `body:has(.x) *` styles everything another way only when its answer
    /// changes, not whenever a node comes or goes (GitHub, CKEditor).
    #[test]
    fn has_answers_are_remembered() {
        let mut f = Fixture::new();
        let base = Url::parse("https://example.com/").unwrap();
        let css = "body:has(.modal) * { color: red }";
        f.sheets = vec![f.engine.parse_stylesheet(css, &base, &[])];
        let mut map = f.compute();
        let (spans, body) = (f.spans(), f.doc.children(f.root()).nth(1).unwrap());
        let grow = |f: &mut Fixture, class: &str| {
            let el = f
                .doc
                .create_element("p", vec![Attribute::new("class", class)]);
            f.doc.append_child(body, el);
            el
        };
        grow(&mut f, "x");
        f.restyle(&mut map);
        styled();
        grow(&mut f, "x");
        f.restyle(&mut map);
        let n = styled();
        assert!(n <= 3, "{n} elements restyled");
        let modal = grow(&mut f, "modal");
        f.restyle(&mut map);
        assert!(styled() > 400);
        f.assert_fresh(&map);
        f.doc.detach(modal);
        f.restyle(&mut map);
        f.assert_fresh(&map);
        // Whatever happens in whatever order, together or not.
        let css = "body:has(.modal) * { color: red } div:has(+ .b) span { top: 1px }
            div.a:has(.b) span { left: 2px } div:not(:has(.a)) > span { right: 3px }
            html:has(span:nth-child(2)) .c { width: 4px }
            .a + div span { height: 5px } .b ~ * > .c { top: 6px } div:last-child .c { left: 7px }
            body > .a:first-child > :nth-child(2) { right: 8px } .a + .b + div * { order: 3 }
            .a { --x: 1px } .b { --y: 2px; --z: var(--x) } .modal { --x: 3px } .a.b { display: contents }
            span { margin-left: var(--x, 0) } .c { margin-top: var(--y, 1px) }
            .c::before { content: 'x'; width: var(--z, 4px) }
            :is(html, body, div):has(> div > span.a) { order: 6 } div:has(.b ~ .c, [class=a]) { order: 7 }
            div:has(span:first-child) + div { bottom: 1px } :has(> :hover) { bottom: 2px }
            body:has(div:not(:has(span))) { outline-offset: 3px }
            div:not(.a + div) > .c { z-index: 4 } :is(.b ~ div, .a) > span:only-child { flex-grow: 5 }";
        f.sheets = vec![f.engine.parse_stylesheet(css, &base, &[])];
        let mut map = f.compute();
        let mut seed = 7u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % n
        };
        let mut away: Vec<NodeId> = Vec::new();
        for step in 0..400 {
            let span = spans[next(6)];
            let el = match (next(2), f.doc.node(span).parent()) {
                (1, Some(div)) if div != body => div,
                _ => span,
            };
            match next(5) {
                0 if f.doc.node(el).parent().is_some() => {
                    f.doc.detach(el);
                    away.push(el);
                }
                1 if !away.is_empty() => {
                    let back = away.swap_remove(next(away.len()));
                    let to = f.doc.node(spans[next(6)]).parent().filter(|&d| d != back);
                    let inside = to.filter(|&d| !f.doc.ancestors(d).any(|a| a == back));
                    f.doc.append_child(inside.unwrap_or(body), back);
                }
                _ => {
                    let class = ["", "a", "b", "a b", "c", "modal"][next(6)];
                    f.doc.set_attribute(el, "class", class);
                }
            }
            if next(3) > 0 {
                f.restyle(&mut map);
                let fresh = f.compute();
                for id in f.doc.ids().filter(|&id| f.doc.is_connected(id)) {
                    assert_eq!(map.get(id), fresh.get(id), "{id:?} at step {step}");
                }
            }
        }
    }

    /// A changed custom property restyles what reads it, not all that read
    /// some (a page that sets a width or a pointer place on its root).
    #[test]
    fn custom_property_change_restyles_only_its_readers() {
        let mut f = Fixture::new();
        let mut map = f.compute();
        let (root, spans) = (f.root(), f.spans());
        f.doc.set_attribute(spans[4], "style", "top: var(--at)");
        f.restyle(&mut map);
        styled();
        for at in ["1px", "2px"] {
            f.doc.set_attribute(root, "style", format!("--at: {at}"));
            f.restyle(&mut map);
            assert_eq!(styled(), 2, "the root and the span that reads it");
            f.assert_fresh(&map);
        }
    }

    #[test]
    fn has_anchor_marks_do_not_restyle_the_document() {
        let mut f = Fixture::new();
        let mut map = f.compute();
        styled();
        // `:has()` marks the ancestors of the change (and their preceding
        // siblings) that can be anchors (`div`s here); the root among them
        // must not drag in all elements.
        let span = f.spans()[199];
        f.doc.set_attribute(span, "class", "mark");
        f.restyle(&mut map);
        assert_eq!(styled(), 200, "the divs whose z-index changed");
        let div = f.doc.node(span).parent().unwrap();
        assert_eq!(map.get(div).unwrap().z_index, Some(1));
        f.assert_fresh(&map);
    }

    #[test]
    fn class_change_restyles_by_the_names_that_changed() {
        let mut f = Fixture::new();
        let mut map = f.compute();
        styled();
        let span = f.spans()[3];
        // `.thick` is only ever a subject: just the span (the custom
        // properties it inherits from the root are kept between restyles).
        f.doc.set_attribute(span, "class", "thick");
        f.restyle(&mut map);
        assert_eq!(styled(), 1);
        // Re-setting the same names changes nothing.
        f.doc.set_attribute(span, "class", " thick ");
        assert_eq!(f.restyle(&mut map), StyleDamage::None);
        assert_eq!(styled(), 0);
        // `.deep` sits in a `:has()` left of a descendant combinator: the
        // anchor (the span's `div`) now matches `div:has(> .deep)`, so its
        // subjects (the span) are recomputed — not the whole document.
        f.doc.set_attribute(span, "class", "thick deep");
        f.restyle(&mut map);
        assert_eq!(styled(), 1, "the span under the new `:has()` anchor");
        let padding = |map: &StyleMap| map.get(span).unwrap().padding.left;
        assert_eq!(padding(&map), LengthPercentage::Px(4.0));
        // Removing it is a change of `deep` too.
        f.doc.set_attribute(span, "class", "thick");
        f.restyle(&mut map);
        assert_eq!(padding(&map), LengthPercentage::ZERO);
        f.assert_fresh(&map);
    }

    #[test]
    fn has_inside_is_keeps_the_subject() {
        // A child list change is about the `.c`s, not about every element.
        let engine = CssEngine::new();
        let base = Url::parse("https://example.com/").unwrap();
        let sheets = vec![engine.parse_stylesheet(
            ":is(.a .b > .c:has(.d)) { padding-left: 5px } \
             :is(.a .b > .c:has(.d))::after { content: 'x' } \
             :is(.p:not(:has(.x > .e)) > .c) { margin-left: 7px } \
             .g:not(:has(.d)) > :not(.f) { margin-right: 9px }",
            &base,
            &[],
        )];
        let mut doc = Document::new(base);
        let mut add = |parent: NodeId, class: &str| {
            let element = doc.create_element("div", vec![]);
            doc.set_attribute(element, "class", class);
            doc.append_child(parent, element);
            element
        };
        let html = add(NodeId::ROOT, "a");
        let b = add(html, "b");
        let c = add(b, "c");
        let others: Vec<NodeId> = (0..100).map(|_| add(b, "other")).collect();
        let g = add(b, "g");
        let deep = add(g, "h");
        doc.set_change_tracking(true);
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        fn input<'a>(
            document: &'a Document,
            author_sheets: &'a [Arc<dyn Stylesheet>],
            media: &'a MediaContext,
        ) -> StyleInput<'a> {
            StyleInput {
                document,
                author_sheets,
                scoped_sheets: &[],
                container_sizes: &NO_SIZES,
                media,
                text: &FixedWidthText,
            }
        }
        let mut map = engine.compute_styles(&input(&doc, &sheets, &media));
        let put = |doc: &mut Document, map: &mut StyleMap, parent: NodeId, class: &str| {
            let element = doc.create_element("div", vec![]);
            doc.set_attribute(element, "class", class);
            doc.append_child(parent, element);
            styled();
            let changes = doc.take_changes();
            engine.restyle(&input(doc, &sheets, &media), map, &changes);
            assert!(styled() < 10, "no whole-document restyle");
        };
        put(&mut doc, &mut map, others[50], "x");
        assert_eq!(map.get(c).unwrap().padding.left, LengthPercentage::ZERO);
        put(&mut doc, &mut map, c, "d");
        assert_eq!(map.get(c).unwrap().padding.left, LengthPercentage::Px(5.0));
        assert!(map.pseudo(c, PseudoElement::After).is_some());
        // So is a class of what the `:has()` looks for.
        let mut class = |element: NodeId, class: &str| {
            doc.set_attribute(element, "class", class);
            styled();
            let changes = doc.take_changes();
            engine.restyle(&input(&doc, &sheets, &media), &mut map, &changes);
            assert!(styled() < 10, "no whole-document restyle");
            map.get(c).unwrap().margin.left
        };
        let none = class(others[50], "x");
        let set = class(b, "b p");
        assert_ne!(none, set);
        assert_eq!(class(others[50], "x other"), set);
        let inside = others[51];
        assert_eq!(class(inside, "e"), set);
        // The one the `:has()` is about is named outside of the `:not()`.
        let right = |map: &StyleMap| map.get(deep).unwrap().margin.right;
        let set = right(&map);
        put(&mut doc, &mut map, deep, "d");
        assert_ne!(right(&map), set);
    }

    #[test]
    fn structural_invalidation_with_a_featureless_subject_stays_bounded() {
        // `.g > :first-child > *`: the subject (`*`) has no feature, so the
        // candidate check uses the selector with its `:nth-*` dropped. A
        // child list change of `.g` must mark the elements that gained or
        // lost `:first-child` (here the old first child's span), without
        // switching to a whole-document D_SUBTREE invalidation.
        let engine = CssEngine::new();
        let base = Url::parse("https://example.com/").unwrap();
        let sheets = vec![engine.parse_stylesheet(
            ".g > :first-child > * { padding-left: 5px }",
            &base,
            &[],
        )];
        let mut doc = DocBuilder::new("https://example.com/")
            .open("html", &[])
            .open("head", &[])
            .close()
            .open("body", &[])
            .open("div", &[("id", "g"), ("class", "g")])
            .open("div", &[("id", "a")])
            .open("span", &[("id", "s1")])
            .close()
            .close()
            .open("div", &[("id", "b")])
            .open("span", &[("id", "s2")])
            .close()
            .close()
            .close()
            .close()
            .close()
            .finish();
        doc.set_change_tracking(true);
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let text = FixedWidthText;
        fn input<'a>(
            d: &'a Document,
            sheets: &'a [Arc<dyn Stylesheet>],
            media: &'a MediaContext,
            text: &'a FixedWidthText,
        ) -> StyleInput<'a> {
            StyleInput {
                document: d,
                author_sheets: sheets,
                scoped_sheets: &[],
                container_sizes: &NO_SIZES,
                media,
                text,
            }
        }
        let find = |d: &Document, id: &str| {
            d.descendants(d.root())
                .find(|&n| d.element(n).and_then(|e| e.id()) == Some(id))
                .unwrap()
        };
        let pad =
            |map: &StyleMap, d: &Document, id: &str| map.get(find(d, id)).unwrap().padding.left;
        let mut map = engine.compute_styles(&input(&doc, &sheets, &media, &text));
        assert_eq!(pad(&map, &doc, "s1"), LengthPercentage::Px(5.0));
        assert_eq!(pad(&map, &doc, "s2"), LengthPercentage::ZERO);
        doc.take_changes();
        styled();
        let g = find(&doc, "g");
        let a = find(&doc, "a");
        let z = doc.create_element("div", vec![]);
        let z_span = doc.create_element("span", vec![]);
        doc.append_child(z, z_span);
        doc.insert_before(g, z, a);
        let ch = doc.take_changes();
        engine.restyle(&input(&doc, &sheets, &media, &text), &mut map, &ch);
        // `#a` is no longer `:first-child`: its span lost the padding.
        assert_eq!(pad(&map, &doc, "s1"), LengthPercentage::ZERO);
        // The new first child's span gained it; `#s2` still has no padding.
        assert_eq!(
            map.get(z_span).unwrap().padding.left,
            LengthPercentage::Px(5.0)
        );
        assert_eq!(pad(&map, &doc, "s2"), LengthPercentage::ZERO);
        assert!(styled() < 20, "no whole-document restyle");
        let fresh = engine.compute_styles(&input(&doc, &sheets, &media, &text));
        for id in doc.ids() {
            assert_eq!(map.get(id), fresh.get(id), "{id:?}");
        }
    }

    /// Restyle harness for one sheet over `<body>` holding `rows`
    /// `<div class=row><span></span></div>` (ids `r0`…, `s0`…).
    struct Small {
        engine: CssEngine,
        sheets: Vec<Arc<dyn Stylesheet>>,
        media: MediaContext,
        doc: Document,
        sizes: ContainerSizes,
    }

    impl Small {
        fn new(css: &str, rows: usize) -> Small {
            let engine = CssEngine::new();
            let base = Url::parse("https://example.com/").unwrap();
            let sheets = vec![engine.parse_stylesheet(css, &base, &[])];
            let mut b = DocBuilder::new("https://example.com/")
                .open("html", &[])
                .open("head", &[])
                .close()
                .open("body", &[]);
            for i in 0..rows {
                let (r, s) = (format!("r{i}"), format!("s{i}"));
                b = b
                    .open("div", &[("id", r.as_str()), ("class", "row")])
                    .open("span", &[("id", s.as_str())])
                    .close()
                    .close();
            }
            let mut doc = b.close().close().finish();
            doc.set_change_tracking(true);
            Small {
                engine,
                sheets,
                media: MediaContext {
                    viewport: Size::new(800.0, 600.0),
                    device_pixel_ratio: 1.0,
                    color_scheme: ColorScheme::Light,
                    scripting: false,
                    print: false,
                },
                doc,
                sizes: ContainerSizes::new(),
            }
        }

        fn input(&self) -> StyleInput<'_> {
            StyleInput {
                document: &self.doc,
                author_sheets: &self.sheets,
                scoped_sheets: &[],
                container_sizes: &self.sizes,
                media: &self.media,
                text: &FixedWidthText,
            }
        }

        fn id(&self, id: &str) -> NodeId {
            self.doc.element_by_id(id).unwrap()
        }

        fn compute(&mut self) -> StyleMap {
            let map = self.engine.compute_styles(&self.input());
            self.doc.take_changes();
            styled();
            map
        }

        /// Restyle; returns how many elements were recomputed.
        fn restyle(&mut self, map: &mut StyleMap) -> usize {
            let changes = self.doc.take_changes();
            self.engine.restyle(&self.input(), map, &changes);
            styled()
        }

        fn assert_fresh(&self, map: &StyleMap) {
            let fresh = self.engine.compute_styles(&self.input());
            for id in self.doc.ids() {
                assert_eq!(map.get(id), fresh.get(id), "{id:?}");
            }
            styled();
        }
    }

    #[test]
    fn attribute_selector_tests_bound_class_change_invalidation() {
        // CNN's `:nth-child(1 of [class^=container]) …` rules: a class
        // change that leaves every `[class…]` test as it was restyles only
        // what the changed names affect, not every sibling subtree.
        let mut f = Small::new(
            ".row:nth-child(1 of [class^=box]) span { padding-left: 5px }",
            50,
        );
        let mut map = f.compute();
        let r3 = f.id("r3");
        f.doc.set_attribute(r3, "class", "row seen");
        assert!(f.restyle(&mut map) <= 1, "no sibling subtree restyle");
        // A change that flips the test still restyles what depends on it.
        f.doc.set_attribute(r3, "class", "box row");
        f.restyle(&mut map);
        let s3 = f.id("s3");
        assert_eq!(map.get(s3).unwrap().padding.left, LengthPercentage::Px(5.0));
        f.assert_fresh(&map);
    }

    /// Widgets of web components change below their shadow root all the time:
    /// the rest of the document has nothing to do with it.
    #[test]
    fn a_shadow_roots_children_restyle_alone() {
        let mut f = Small::new(".row:last-child span { padding-left: 5px }", 50);
        let host = f.id("r3");
        let root = f.doc.attach_shadow(host, Default::default()).unwrap();
        let mut map = f.compute();
        let new = f.doc.create_element("p", vec![]);
        f.doc.append_child(root, new);
        assert!(f.restyle(&mut map) <= 3, "the host's own at most");
        assert!(map.get(new).is_some());
        f.assert_fresh(&map);
    }

    #[test]
    fn nth_of_in_a_subject_restyles_siblings_not_their_subtrees() {
        let mut f = Small::new(".row:nth-child(1 of .on) { padding-left: 5px }", 50);
        let mut map = f.compute();
        let r7 = f.id("r7");
        f.doc.set_attribute(r7, "class", "row on");
        let n = f.restyle(&mut map);
        assert!(n <= 50, "the 50 rows at most, not their spans ({n})");
        assert_eq!(map.get(r7).unwrap().padding.left, LengthPercentage::Px(5.0));
        f.assert_fresh(&map);
    }

    #[test]
    fn child_list_change_searches_only_matching_structural_subtrees() {
        // `.lead:first-child .x`: only below a `.lead` child can a subject
        // change, so appending to `<body>` checks no row's subtree.
        let mut f = Small::new(
            ".lead:first-child span { padding-left: 5px } .row:not(:last-child) span { padding-top: 1px }",
            50,
        );
        let mut map = f.compute();
        let body = f.doc.body().unwrap();
        let extra = f.doc.create_element("p", vec![]);
        f.doc.append_child(body, extra);
        f.restyle(&mut map);
        // `.row:not(:last-child)` has no class filter: the last row's span
        // gains padding-top; the result stays exact.
        f.assert_fresh(&map);
        let lead = f.id("r0");
        f.doc.set_attribute(lead, "class", "row lead");
        f.restyle(&mut map);
        let s0 = f.id("s0");
        assert_eq!(map.get(s0).unwrap().padding.left, LengthPercentage::Px(5.0));
        f.assert_fresh(&map);
    }

    #[test]
    fn container_size_change_restyles_only_what_asks_for_it() {
        let mut f = Small::new(
            ".row { container-type: inline-size } @container (min-width: 300px) { span { padding-left: 5px } }",
            50,
        );
        let mut map = f.compute();
        let r1 = f.id("r1");
        for i in 0..50 {
            let r = f.id(&format!("r{i}"));
            f.sizes.insert(
                r,
                ContainerSize {
                    width: 100.0,
                    height: 10.0,
                    ..Default::default()
                },
            );
        }
        f.restyle(&mut map);
        f.sizes.insert(
            r1,
            ContainerSize {
                width: 400.0,
                height: 10.0,
                ..Default::default()
            },
        );
        let n = f.restyle(&mut map);
        assert_eq!(n, 1, "the span in the resized container, which asks for it");
        let s1 = f.id("s1");
        assert_eq!(map.get(s1).unwrap().padding.left, LengthPercentage::Px(5.0));
        f.assert_fresh(&map);
    }

    #[test]
    fn child_list_change_restyles_only_structural_candidates() {
        // `.b:first-child`: appending to a parent with many `.a` children
        // restyles the candidates with class `b` (and the new child), not
        // every child (Airbnb's atomic structural rules under `<body>`).
        let engine = CssEngine::new();
        let base = Url::parse("https://example.com/").unwrap();
        let sheets = vec![engine.parse_stylesheet(
            ".b:first-child { padding-left: 5px } .a { padding-top: 1px }",
            &base,
            &[],
        )];
        let mut b = DocBuilder::new("https://example.com/")
            .open("html", &[])
            .open("head", &[])
            .close()
            .open("body", &[])
            .open("div", &[("id", "p")])
            .open("div", &[("id", "first"), ("class", "b")])
            .close();
        for _ in 0..40 {
            b = b.open("div", &[("class", "a")]).close();
        }
        let mut doc = b.close().close().close().finish();
        doc.set_change_tracking(true);
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let text = FixedWidthText;
        fn input<'a>(
            d: &'a Document,
            sheets: &'a [Arc<dyn Stylesheet>],
            media: &'a MediaContext,
            text: &'a FixedWidthText,
        ) -> StyleInput<'a> {
            StyleInput {
                document: d,
                author_sheets: sheets,
                scoped_sheets: &[],
                container_sizes: &NO_SIZES,
                media,
                text,
            }
        }
        let find = |d: &Document, id: &str| {
            d.descendants(d.root())
                .find(|&n| d.element(n).and_then(|e| e.id()) == Some(id))
                .unwrap()
        };
        let mut map = engine.compute_styles(&input(&doc, &sheets, &media, &text));
        doc.take_changes();
        styled();
        let p = find(&doc, "p");
        let first = find(&doc, "first");
        // A new first child: `#first` loses `:first-child`.
        let z = doc.create_element("div", vec![lumen_common::dom::Attribute::new("class", "b")]);
        doc.insert_before(p, z, first);
        let ch = doc.take_changes();
        engine.restyle(&input(&doc, &sheets, &media, &text), &mut map, &ch);
        assert_eq!(map.get(first).unwrap().padding.left, LengthPercentage::ZERO);
        assert_eq!(map.get(z).unwrap().padding.left, LengthPercentage::Px(5.0));
        assert!(styled() < 10, "only `.b` children and the new one");
        let fresh = engine.compute_styles(&input(&doc, &sheets, &media, &text));
        for id in doc.ids() {
            assert_eq!(map.get(id), fresh.get(id), "{id:?}");
        }
    }

    #[test]
    fn cloned_map_restyles_from_scratch() {
        let mut f = Fixture::new();
        let map = f.compute();
        let mut copy = map.clone();
        let root = f.root();
        f.doc.set_attribute(root, "class", "wide");
        styled();
        f.restyle(&mut copy);
        assert_eq!(styled(), 403, "no rule index / fingerprints in a clone");
        f.assert_fresh(&copy);
        // The restyled copy carries them again.
        f.doc.set_attribute(root, "class", "wide thick");
        f.restyle(&mut copy);
        assert_eq!(styled(), 1, "the root; its custom properties are unchanged");
        f.assert_fresh(&copy);
    }

    /// Give spans 10 and 20 class `tgt` (before the first compute).
    fn with_targets(f: &mut Fixture) -> [NodeId; 2] {
        let spans = f.spans();
        for i in [10, 20] {
            f.doc.set_attribute(spans[i], "class", "tgt");
        }
        f.doc.take_changes();
        [spans[10], spans[20]]
    }

    #[test]
    fn descendant_class_change_restyles_only_possible_subjects() {
        let mut f = Fixture::new();
        let targets = with_targets(&mut f);
        let mut map = f.compute();
        styled();
        // `.js` left of a descendant combinator with subject `.tgt`: just
        // the two `.tgt` spans, not all 403.
        let root = f.root();
        f.doc.set_attribute(root, "class", "js");
        assert_eq!(f.restyle(&mut map), StyleDamage::Relayout);
        assert_eq!(styled(), 2);
        assert!(
            targets
                .iter()
                .all(|&t| map.get(t).unwrap().padding.top == LengthPercentage::Px(5.0))
        );
        f.assert_fresh(&map);
        // Sibling position: `.js + .tgt` only checks `.tgt` siblings.
        let div = f.doc.node(targets[0]).parent().unwrap();
        let next = f.doc.node(div).next_sibling().unwrap();
        f.doc.set_attribute(next, "class", "tgt");
        f.restyle(&mut map);
        styled();
        f.doc.set_attribute(div, "class", "js");
        f.restyle(&mut map);
        let n = styled();
        assert!(n <= 5, "the `.tgt` elements below and after the div, {n}");
        assert_eq!(
            map.get(next).unwrap().padding.bottom,
            LengthPercentage::Px(6.0)
        );
        f.assert_fresh(&map);
    }

    #[test]
    fn head_children_and_color_scheme_meta() {
        let mut f = Fixture::new();
        let mut map = f.compute();
        styled();
        // A script or style element inserted into the head restyles the
        // head's children, not the document.
        let head = f.doc.head().unwrap();
        let script = f.doc.create_element("script", Vec::new());
        f.doc.append_child(head, script);
        f.restyle(&mut map);
        assert!(styled() <= 2);
        f.assert_fresh(&map);
        // `<meta name=color-scheme>` changes the root's used scheme.
        let meta = f.doc.create_element("meta", Vec::new());
        f.doc.set_attribute(meta, "name", "color-scheme");
        f.doc.set_attribute(meta, "content", "dark");
        f.doc.append_child(head, meta);
        f.restyle(&mut map);
        assert_eq!(map.get(f.root()).unwrap().color_scheme, ColorScheme::Dark);
        f.assert_fresh(&map);
        f.doc.set_attribute(meta, "content", "light");
        f.restyle(&mut map);
        assert_eq!(map.get(f.root()).unwrap().color_scheme, ColorScheme::Light);
        f.assert_fresh(&map);
    }

    #[test]
    fn restyle_sheets_restyles_what_the_diff_matches() {
        let mut f = Fixture::new();
        let targets = with_targets(&mut f);
        let mut map = f.compute();
        styled();
        let base = Url::parse("https://example.com/").unwrap();
        let extra = f.engine.parse_stylesheet(".tgt { z-index: 2 }", &base, &[]);
        f.sheets.push(extra);
        let changes = f.doc.take_changes();
        let d = f.engine.restyle_sheets(&f.input(), &mut map, &changes);
        assert_eq!(d, StyleDamage::Relayout);
        assert_eq!(styled(), 2, "the two `.tgt` spans");
        assert_eq!(map.get(targets[1]).unwrap().z_index, Some(2));
        f.assert_fresh(&map);
        // An unmatched sheet changes nothing; removal restores.
        f.sheets.push(
            f.engine
                .parse_stylesheet(".nothing { color: red }", &base, &[]),
        );
        let d = f.engine.restyle_sheets(&f.input(), &mut map, &changes);
        assert_eq!((d, styled()), (StyleDamage::None, 0));
        f.sheets.remove(1);
        let d = f.engine.restyle_sheets(&f.input(), &mut map, &changes);
        assert_eq!(d, StyleDamage::Relayout);
        assert_eq!(styled(), 2);
        assert_eq!(map.get(targets[1]).unwrap().z_index, None);
        f.assert_fresh(&map);
        // Reordered sheets recompute everything.
        f.sheets.insert(
            0,
            f.engine.parse_stylesheet("span { z-index: 1 }", &base, &[]),
        );
        f.engine.restyle_sheets(&f.input(), &mut map, &changes);
        f.assert_fresh(&map);
        f.sheets.swap(0, 2);
        f.engine.restyle_sheets(&f.input(), &mut map, &changes);
        assert_eq!(styled(), 403);
        f.assert_fresh(&map);
    }

    /// A one-element document with `css`, its element `#x` styled.
    fn motion_fixture(css: &str) -> (CssEngine, Document, Vec<Arc<dyn Stylesheet>>, NodeId) {
        let engine = CssEngine::new();
        let base = Url::parse("https://example.com/").unwrap();
        let sheets = vec![engine.parse_stylesheet(css, &base, &[])];
        let mut doc = DocBuilder::new("https://example.com/")
            .open("html", &[])
            .close()
            .open("body", &[])
            .open("div", &[("id", "x")])
            .close()
            .close()
            .finish();
        doc.set_change_tracking(true);
        let x = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.is("div")))
            .unwrap();
        (engine, doc, sheets, x)
    }

    fn motion_input<'a>(
        doc: &'a Document,
        sheets: &'a [Arc<dyn Stylesheet>],
        media: &'a MediaContext,
    ) -> StyleInput<'a> {
        StyleInput {
            document: doc,
            author_sheets: sheets,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media,
            text: &FixedWidthText,
        }
    }

    /// Freezes this thread's motion clock on first use and moves it `ms`
    /// milliseconds on.
    fn advance(ms: u64) {
        let now = MOTION_NOW.get().unwrap_or_else(std::time::Instant::now);
        MOTION_NOW.set(Some(now + std::time::Duration::from_millis(ms)));
    }

    #[test]
    fn finite_animation_interpolates_then_settles() {
        advance(0);
        let (engine, doc, sheets, x) = motion_fixture(
            "@keyframes fade { from { opacity: 0 } to { opacity: 1 } } \
             #x { animation: fade .4s linear both }",
        );
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let input = motion_input(&doc, &sheets, &media);
        let mut map = engine.compute_styles(&input);
        assert!(
            !engine.motion_targets(&map).is_empty(),
            "the animation just started"
        );
        // The first tick puts it at progress ~0 (fill `both` holds 0).
        engine.tick_motion(&input, &mut map, None);
        let start = map.get(x).unwrap().opacity;
        assert_eq!(start, 0.0, "starts transparent");
        advance(100);
        engine.tick_motion(&input, &mut map, None);
        let mid = map.get(x).unwrap().opacity;
        assert!((mid - 0.25).abs() < 1e-5, "interpolated: {mid}");
        advance(300);
        engine.tick_motion(&input, &mut map, None);
        assert_eq!(map.get(x).unwrap().opacity, 1.0, "final keyframe");
        assert!(
            engine.motion_targets(&map).is_empty(),
            "finished: idle again"
        );
    }

    /// The frames of an animation use the rules matched for the first one,
    /// until something else changes what matches; and always compute what a
    /// style from scratch is.
    #[test]
    fn frames_of_moving_elements_are_as_styled_anew() {
        let css = "@property --t { syntax: '<length>'; inherits: true; initial-value: 0px } \
             @keyframes go { from { transform: translateX(var(--far)) rotate(0deg); opacity: 0 } \
               50% { opacity: var(--half) } to { transform: scale(2); opacity: 1 } } \
             @keyframes hue { to { background-color: lime } } \
             :root { --far: 5em; --half: .8; --t: 2em } \
             #x { font-size: 20px; animation: go 1s linear both; border: 1px solid; margin: 1em; \
                  scale: 1.5; transition: opacity 1s } \
             #x.late { animation: go 1s linear, hue 1s linear } \
             @keyframes spin { to { rotate: 160deg } } \
             #x::before { content: 'a'; opacity: inherit; width: 3em } #x i { opacity: inherit } \
             #x.both::before, #x.part::before { animation: spin 1s linear both } \
             #x.part::before { opacity: 1; scale: var(--half) } #x.part { animation: none }";
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        for class in ["", "late", "both", "part"] {
            // Frame by frame and at once: the same.
            let at = |steps: &[u64]| {
                advance(0);
                let (engine, mut doc, sheets, x) = motion_fixture(css);
                doc.set_attribute(x, "class", class);
                let input = motion_input(&doc, &sheets, &media);
                let mut map = engine.compute_styles(&input);
                engine.tick_motion(&input, &mut map, None);
                for &ms in steps {
                    advance(ms);
                    engine.tick_motion(&input, &mut map, None);
                }
                let of = |s: &Arc<ComputedStyle>| (**s).clone();
                let before = map.pseudo(x, PseudoElement::Before).map(of);
                (of(map.get(x).unwrap()), before)
            };
            let stepped = at(&[100, 100, 150, 250, 300]);
            assert_eq!(stepped, at(&[900]), "{class}");
            assert!(class == "part" || stepped.0.opacity > 0.9 && stepped.0.transform.is_some());
            // Over: what is left is the style with the last keyframe.
            assert_eq!(at(&[500, 400, 200, 100]), at(&[1200]), "{class}");
        }
    }

    /// Elements that move, in others that do, go on from the style they have
    /// without that: nothing is cascaded again, with custom properties or
    /// without.
    #[test]
    fn frames_of_nested_movers_cascade_nothing() {
        let css = "@keyframes go { to { transform: translateY(99px); opacity: .2 } } \
             body, #x, #x::before { animation: go 1s linear infinite } #x::before { content: 'a' }";
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        for more in ["", "html { --a: 1px }", "@property --n { syntax: '*'; inherits: false; initial-value: 1 }"] {
            advance(0);
            let (engine, doc, sheets, x) = motion_fixture(&format!("{css} {more}"));
            let input = motion_input(&doc, &sheets, &media);
            let mut map = engine.compute_styles(&input);
            for _ in 0..2 {
                advance(50);
                engine.tick_motion(&input, &mut map, None);
            }
            BUILT.set(0);
            for _ in 0..5 {
                advance(100);
                engine.tick_motion(&input, &mut map, None);
            }
            assert_eq!(BUILT.get(), 0, "{more}");
            for style in [map.get(x), map.pseudo(x, PseudoElement::Before)] {
                assert!((style.unwrap().opacity - 0.52).abs() < 1e-4, "{more}");
            }
        }
    }

    /// An animation of a pseudo-element alone leaves the element's style as
    /// it is.
    #[test]
    fn frames_of_pseudo_elements_do_not_style_the_element() {
        advance(0);
        let (engine, doc, sheets, x) = motion_fixture(
            "@keyframes spin { to { rotate: 100deg } } \
             #x::before { content: 'a'; animation: spin 1s linear infinite }",
        );
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let input = motion_input(&doc, &sheets, &media);
        let mut map = engine.compute_styles(&input);
        // (The first frame notes what matches.)
        engine.tick_motion(&input, &mut map, None);
        let own = map.get(x).unwrap().clone();
        let turned = |map: &StyleMap| {
            let before = map.pseudo(x, PseudoElement::Before).unwrap();
            before.transform_matrix.clone()
        };
        let mut last = turned(&map);
        styled();
        for _ in 0..5 {
            advance(100);
            let damage = engine.tick_motion(&input, &mut map, None);
            assert_eq!(damage, StyleDamage::Transform);
            let now = turned(&map);
            assert_ne!(now, last);
            last = now;
        }
        assert_eq!(styled(), 0);
        assert!(Arc::ptr_eq(&own, map.get(x).unwrap()));
    }

    #[test]
    fn frames_match_rules_once() {
        advance(0);
        let (engine, mut doc, sheets, x) = motion_fixture(
            "@property --n { syntax: '<number>'; inherits: true; initial-value: 0 } \
             @keyframes go { from { --n: 0; opacity: 0 } to { --n: 100; opacity: 1 } } \
             :root { --c: red } \
             #x { --k: 1; animation: go 1s linear both; color: var(--c); order: 1 } \
             #x.on { --c: lime; order: 2 } \
             #x::before { content: 'a'; order: 3 } #x.on::before { order: 4 }",
        );
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let matched = || MATCHED.with(|c| c.replace(0));
        let input = motion_input(&doc, &sheets, &media);
        let mut map = engine.compute_styles(&input);
        engine.tick_motion(&input, &mut map, None);
        matched();
        let look = |map: &StyleMap| {
            let (s, b) = (map.get(x).unwrap(), map.pseudo(x, PseudoElement::Before));
            (s.color, s.order, b.unwrap().order)
        };
        for _ in 0..5 {
            advance(100);
            engine.tick_motion(&input, &mut map, None);
        }
        assert_eq!(matched(), 0);
        assert_eq!(look(&map), (Color::rgb(255, 0, 0), 1, 3));
        assert!((map.get(x).unwrap().opacity - 0.5).abs() < 1e-5);
        assert_eq!(engine.custom_property(&doc, &map, x, "--n").unwrap(), "50");
        // Another class: from the next style on, and in the frames after it.
        doc.set_attribute(x, "class", "on");
        let changes = doc.take_changes();
        let input = motion_input(&doc, &sheets, &media);
        engine.restyle(&input, &mut map, &changes);
        assert_eq!(look(&map), (Color::rgb(0, 255, 0), 2, 4));
        for _ in 0..2 {
            advance(100);
            engine.tick_motion(&input, &mut map, None);
            assert_eq!(look(&map), (Color::rgb(0, 255, 0), 2, 4));
        }
        assert_eq!(engine.custom_property(&doc, &map, x, "--n").unwrap(), "70");
    }

    /// `var()` in `animation` and `transition`, whole or in part.
    #[test]
    fn motion_shorthands_take_variables() {
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let lists = |css: &str| {
            let css =
                format!("@keyframes fade {{ from {{ opacity: 0 }} }} #x {{ --s: 2s; {css} }}");
            let (engine, doc, sheets, x) = motion_fixture(&css);
            let map = engine.compute_styles(&motion_input(&doc, &sheets, &media));
            let style = map.get(x).unwrap();
            let runs = style.animations.as_deref().unwrap_or_default();
            let items = style.transitions.as_deref().unwrap_or_default();
            (
                runs.first()
                    .map(|r| (r.name.to_string(), r.duration, r.fill)),
                items.first().map(|t| (t.property.to_string(), t.duration)),
            )
        };
        use lumen_common::style::AnimationFillMode as Fill;
        let fade = |duration, fill| Some(("fade".to_owned(), duration, fill));
        for (css, run, item) in [
            (
                "animation: fade var(--e, ease-out) var(--d, .25s); animation-fill-mode: forwards",
                fade(0.25, Fill::Forwards),
                None,
            ),
            (
                "--a: fade 3s both; animation: var(--a)",
                fade(3.0, Fill::Both),
                None,
            ),
            (
                "animation: fade 1s; animation-duration: var(--s)",
                fade(2.0, Fill::None),
                None,
            ),
            ("animation: fade var(--missing)", None, None),
            (
                "transition: opacity var(--s) var(--e, linear)",
                None,
                Some(("opacity".to_owned(), 2.0)),
            ),
            (
                "transition: color 1s; transition-property: var(--p, opacity)",
                None,
                Some(("opacity".to_owned(), 1.0)),
            ),
        ] {
            assert_eq!(lists(css), (run, item), "{css}");
        }
    }

    #[test]
    fn infinite_rotation_advances_without_ending() {
        advance(0);
        let (engine, doc, sheets, x) = motion_fixture(
            "@keyframes spin { to { transform: rotate(360deg) } } \
             #x { animation: spin 2s linear infinite }",
        );
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let input = motion_input(&doc, &sheets, &media);
        let mut map = engine.compute_styles(&input);
        advance(250);
        engine.tick_motion(&input, &mut map, None);
        let matrix = map
            .get(x)
            .unwrap()
            .transform_matrix
            .clone()
            .expect("rotated painted list");
        let TransformOp::Linear(m) = matrix[0] else {
            panic!("{matrix:?}");
        };
        // An eighth of a turn after 250 ms of a 2 s animation.
        let half = std::f32::consts::FRAC_1_SQRT_2;
        assert!(
            (m[0] - half).abs() < 1e-4 && (m[1] - half).abs() < 1e-4,
            "turned: {m:?}"
        );
        advance(100_000);
        engine.tick_motion(&input, &mut map, None);
        assert!(
            !engine.motion_targets(&map).is_empty(),
            "infinite never finishes"
        );
    }

    #[test]
    fn transition_interpolates_from_the_old_value() {
        advance(0);
        let (engine, doc, sheets, x) = motion_fixture(
            "#x { opacity: 0; background-color: #08f; color: #001; \
             transition: opacity .4s linear, background-color .4s linear, color .4s linear } \
             #x.go { opacity: 1; background-color: rgb(255, 51, 0); color: #fff }",
        );
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let mut doc = doc;
        let mut map = engine.compute_styles(&motion_input(&doc, &sheets, &media));
        assert_eq!(map.get(x).unwrap().opacity, 0.0);
        doc.set_attribute(x, "class", "go");
        let changes = doc.take_changes();
        let input = motion_input(&doc, &sheets, &media);
        engine.restyle(&input, &mut map, &changes);
        assert!(
            !engine.motion_targets(&map).is_empty(),
            "the transition started"
        );
        engine.tick_motion(&input, &mut map, None);
        let start = map.get(x).unwrap().opacity;
        assert_eq!(start, 0.0, "holds the old value");
        for _ in 0..10 {
            advance(16);
            engine.tick_motion(&input, &mut map, None);
        }
        {
            let s = map.get(x).unwrap();
            let mid = s.opacity;
            assert!((mid - 0.4).abs() < 1e-5, "interpolated: {mid}");
            assert_eq!(s.background_color, Color::rgb(102, 102, 153));
            assert_eq!(s.color, Color::rgb(102, 102, 112));
        }
        advance(240);
        engine.tick_motion(&input, &mut map, None);
        assert_eq!(map.get(x).unwrap().opacity, 1.0);
        assert_eq!(map.get(x).unwrap().background_color, Color::rgb(255, 51, 0));
        assert!(engine.motion_targets(&map).is_empty());
    }

    /// A script may start the next transition before any tick has removed
    /// the one that just ran out, and `transition: none` stops one at once.
    #[test]
    fn transitions_start_again_without_a_tick_and_stop_on_none() {
        advance(0);
        let (engine, mut doc, sheets, x) = motion_fixture(
            "#x { opacity: 1 } #x.go { opacity: 0; transition: opacity .1s linear }",
        );
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let mut map = engine.compute_styles(&motion_input(&doc, &sheets, &media));
        let set = |doc: &mut Document, map: &mut StyleMap, class: &str| {
            doc.set_attribute(x, "class", class);
            let changes = doc.take_changes();
            engine.restyle(&motion_input(doc, &sheets, &media), map, &changes);
            let starts = |e: &&MotionEvent| e.change == MotionChange::Start;
            let events = map.take_motion();
            let started = events.iter().filter(starts).count();
            (started, map.get(x).unwrap().opacity)
        };
        for round in 0..3 {
            // (The page's tick then puts it at its first value.)
            assert_eq!(set(&mut doc, &mut map, "go").0, 1, "round {round} starts");
            advance(150);
            assert_eq!(
                set(&mut doc, &mut map, ""),
                (0, 1.0),
                "round {round} resets"
            );
        }
        // The end itself starts nothing, with or without a tick.
        assert_eq!(set(&mut doc, &mut map, "go").0, 1);
        advance(150);
        assert_eq!(set(&mut doc, &mut map, "go now"), (0, 0.0));
        assert_eq!(set(&mut doc, &mut map, ""), (0, 1.0));
        // In the middle of one.
        assert_eq!(set(&mut doc, &mut map, "go").0, 1);
        for _ in 0..3 {
            advance(16);
            engine.tick_motion(&motion_input(&doc, &sheets, &media), &mut map, None);
        }
        assert!((map.get(x).unwrap().opacity - 0.52).abs() < 1e-5);
        assert_eq!(set(&mut doc, &mut map, ""), (0, 1.0), "canceled at once");
        assert!(engine.motion_targets(&map).is_empty());
    }

    /// Transitions and animations say when they are canceled, retargeted or
    /// retimed; a reversed transition takes as long as it ran.
    #[test]
    fn runs_report_what_happens_to_them() {
        use MotionChange::{Cancel, Retime, Start};
        advance(0);
        let (engine, mut doc, sheets, x) = motion_fixture(
            "#x { opacity: 1; transition: opacity .2s linear } #x.go { opacity: 0 }
             #x.half { opacity: .5 } #x.stop { opacity: 0; transition: none }
             @keyframes k { to { color: red } }
             #x.k { animation: k .4s } #x.long { animation: k 1s }
             #x.wait { animation: k .4s; animation-play-state: paused } #x.gone { display: none }",
        );
        let media = MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let mut map = engine.compute_styles(&motion_input(&doc, &sheets, &media));
        let mut set = |class: &str| {
            for _ in 0..3 {
                engine.tick_motion(&motion_input(&doc, &sheets, &media), &mut map, None);
            }
            advance(50);
            engine.tick_motion(&motion_input(&doc, &sheets, &media), &mut map, None);
            doc.set_attribute(x, "class", class);
            let changes = doc.take_changes();
            engine.restyle(&motion_input(&doc, &sheets, &media), &mut map, &changes);
            map.take_motion()
                .iter()
                .map(|e| (e.change, (e.duration * 1000.0).round()))
                .collect::<Vec<_>>()
        };
        assert_eq!(set("go"), [(Start, 200.0)]);
        assert_eq!(set("half"), [(Cancel, 200.0), (Start, 200.0)]);
        assert_eq!(set("stop"), [(Cancel, 200.0)]);
        assert_eq!(set(""), [(Start, 200.0)]);
        // Back after a quarter of the way.
        assert_eq!(set("go"), [(Cancel, 200.0), (Start, 50.0)]);
        assert_eq!(set(""), [(Start, 200.0)], "the other one was over");
        assert_eq!(set("gone"), [(Cancel, 200.0)]);
        assert_eq!(set("k"), [(Start, 400.0)]);
        assert_eq!(set("long"), [(Retime, 1000.0)]);
        assert_eq!(set("wait"), [(Retime, 400.0)]);
        assert_eq!(set(""), [(Cancel, 400.0)]);
    }
}
