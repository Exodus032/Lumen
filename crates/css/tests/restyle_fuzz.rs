//! Incremental restyles equal full ones: random trees, random selectors and
//! random batches of class, id, attribute, state and child list changes.
//! `LUMEN_RESTYLE_SEEDS=<n>` runs more documents.

use std::collections::HashMap;

use lumen_common::Url;
use lumen_common::dom::{ChangeLog, Document, ElementState, NodeId, ShadowRootData};
use lumen_common::fakes::{DocBuilder, FixedWidthText};
use lumen_common::geom::Size;
use lumen_common::style::{
    ColorScheme, ContainerSize, ContainerType, MediaContext, ScopedSheets, StyleEngine, StyleInput,
    StyleMap,
};
use lumen_css::CssEngine;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }
}

const TAGS: [&str; 3] = ["div", "p", "span"];
const CLASSES: [&str; 4] = ["a", "b", "c", "d"];
const STATES: [(&str, ElementState); 4] = [
    (":hover", ElementState::HOVER),
    (":active", ElementState::ACTIVE),
    (":focus-within", ElementState::FOCUS_WITHIN),
    (":checked", ElementState::CHECKED),
];

fn simple(r: &mut Rng, depth: usize) -> String {
    match r.below(if depth == 0 { 15 } else { 9 }) {
        0..=3 => format!(".{}", r.pick(&CLASSES)),
        4 => r.pick(&["#i", "#j"]).to_owned(),
        5 | 6 => STATES[r.below(STATES.len())].0.to_owned(),
        7 => r.pick(&["[k]", "[k=x]", "[class^=a]"]).to_owned(),
        8 => r
            .pick(&[":first-child", ":last-child", ":nth-child(2n)", ":empty"])
            .to_owned(),
        9 => format!(":not({})", compound(r, 1)),
        10 => format!(":is({}, {})", complex(r, 1), compound(r, 1)),
        12 => format!(":where({})", complex(r, 1)),
        13 => r.pick(&[":root", ":is(:root, .a)", "[class]"]).to_owned(),
        11 => {
            let lead = r.pick(&["", "", "> ", "+ ", "~ "]);
            format!(":has({lead}{})", complex(r, 1))
        }
        _ => format!(":nth-child(1 of {})", compound(r, 1)),
    }
}

fn compound(r: &mut Rng, depth: usize) -> String {
    let mut s = match r.below(3) {
        0 => r.pick(&TAGS).to_owned(),
        1 => "*".to_owned(),
        _ => String::new(),
    };
    for _ in 0..r.below(3) + usize::from(s.is_empty()) {
        s.push_str(&simple(r, depth));
    }
    s
}

fn complex(r: &mut Rng, depth: usize) -> String {
    let mut s = compound(r, depth);
    for _ in 0..r.below(3) {
        s.push_str(r.pick(&[" ", " ", " > ", " + ", " ~ "]));
        s.push_str(&compound(r, depth));
    }
    s
}

fn change(r: &mut Rng, doc: &mut Document, body: NodeId, shadow: Option<NodeId>) {
    if let Some(root) = shadow.filter(|_| r.below(4) == 0) {
        // The children of the shadow root itself.
        let first = doc.children(root).next();
        match r.below(3) {
            0 if doc.children(root).count() > 1 => doc.detach(first.unwrap()),
            n => {
                let new = doc.create_element(r.pick(&TAGS), Vec::new());
                doc.set_attribute(new, "class", r.pick(&CLASSES));
                match first {
                    Some(first) if n == 1 => doc.insert_before(root, new, first),
                    _ => doc.append_child(root, new),
                }
            }
        }
        return;
    }
    let within = shadow.filter(|_| r.below(2) == 0).unwrap_or(body);
    let all: Vec<NodeId> = doc
        .descendants(within)
        .filter(|&n| doc.element(n).is_some())
        .collect();
    if all.is_empty() {
        return;
    }
    let el = all[r.below(all.len())];
    match r.below(15) {
        0..=3 => {
            let mut list: Vec<&str> = CLASSES.to_vec();
            list.retain(|_| r.below(3) == 0);
            doc.set_attribute(el, "class", list.join(" "));
        }
        4 => {
            let id = r.pick(&["i", "j", ""]);
            doc.set_attribute(el, "id", id);
        }
        5 => {
            if r.below(2) == 0 {
                doc.set_attribute(el, "k", r.pick(&["x", "y"]));
            } else {
                doc.remove_attribute(el, "k");
            }
        }
        6..=9 => {
            let (_, state) = STATES[r.below(STATES.len())];
            // As the page does it: the element and its ancestors.
            let on = r.below(2) == 0;
            let chain: Vec<NodeId> = std::iter::once(el)
                .chain(doc.ancestors(el).filter(|&a| doc.element(a).is_some()))
                .collect();
            for n in chain {
                doc.set_element_state(n, state, on);
            }
        }
        10 => {
            let new = doc.create_element(r.pick(&TAGS), Vec::new());
            doc.set_attribute(new, "class", r.pick(&CLASSES));
            match doc.node(el).parent() {
                Some(p) if r.below(2) == 0 => doc.insert_before(p, new, el),
                _ => doc.append_child(el, new),
            }
        }
        11 | 12 => {
            // Text comes, changes and goes.
            let text = r.pick(&["", "x"]);
            match doc.children(el).find(|&c| doc.text(c).is_some()) {
                Some(t) if r.below(2) == 0 => doc.set_text(t, text),
                Some(t) => doc.detach(t),
                None => {
                    let t = doc.create_text(text);
                    doc.append_child(el, t);
                }
            }
        }
        13 => {
            // Elsewhere, not into itself.
            let to = all[r.below(all.len())];
            if to != el && !doc.ancestors(to).any(|a| a == el) {
                doc.append_child(to, el);
            }
        }
        _ if all.len() > 8 + doc.descendants(el).count() => doc.detach(el),
        _ => {}
    }
}

fn document(r: &mut Rng) -> Document {
    let mut b = DocBuilder::new("https://a.test/")
        .open("html", &[])
        .open("body", &[]);
    let mut depth = 0;
    for _ in 0..30 {
        while depth > 0 && r.below(5) < 2 {
            b = b.close();
            depth -= 1;
        }
        let class = format!("{} {}", r.pick(&CLASSES), r.pick(&CLASSES));
        b = b.open(r.pick(&TAGS), &[("class", &class)]);
        depth += 1;
    }
    for _ in 0..depth {
        b = b.close();
    }
    b.close().close().finish()
}

/// The rules are looked up by what their selectors ask for: those looked up
/// for an element are at least those that match it.
fn looked_up_as_it_matches(
    engine: &CssEngine,
    doc: &Document,
    media: &MediaContext,
    selector: &str,
) {
    let rule = format!("{selector} {{ outline-width: 9px }}");
    let base = Url::parse("https://a.test/").unwrap();
    let sheets = [engine.parse_stylesheet(&rule, &base, &[])];
    let styles = engine.compute_styles(&StyleInput {
        document: doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        container_sizes: &HashMap::new(),
        media,
        text: &FixedWidthText,
    });
    for id in doc.ids().filter(|&n| styles.get(n).is_some()) {
        assert_eq!(
            styles.get(id).unwrap().outline_width == 9.0,
            engine.matches(doc, id, selector).unwrap(),
            "{selector} on {:?}",
            doc.element(id)
        );
    }
}

fn run(seed: u64, with_shadow: bool) {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut doc = document(&mut r);
    doc.set_change_tracking(true);
    let engine = CssEngine::new();
    let media = MediaContext {
        viewport: Size::new(800.0, 600.0),
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: false,
        print: false,
    };
    let mut rules = vec![".c { container-type: inline-size }".to_owned()];
    for i in 0..12 {
        let selector = complex(&mut r, 0);
        looked_up_as_it_matches(&engine, &doc, &media, &selector);
        let unit = r.pick(&["px", "px", "cqw"]);
        let zoom = r.pick(&["", "", "", "; zoom: 1.5", "; zoom: 1"]);
        let rule = format!("{selector} {{ outline-width: {}{unit}{zoom} }}", i + 1);
        rules.push(match r.below(4) {
            0 => format!("@container (min-width: 300px) {{ {rule} }}"),
            _ => rule,
        });
    }
    let sheets = [engine.parse_stylesheet(
        &rules.join("\n"),
        &Url::parse("https://a.test/").unwrap(),
        &[],
    )];
    let mut widths: HashMap<NodeId, f32> = HashMap::new();
    let mut sizes = HashMap::new();
    let body = doc.elements_by_tag("body").next().unwrap();
    let shadow = with_shadow.then(|| {
        let host = doc.elements_by_tag("div").next().unwrap_or(body);
        let root = doc.attach_shadow(host, ShadowRootData::default()).unwrap();
        let mut at = root;
        for _ in 0..8 {
            let new = doc.create_element(r.pick(&TAGS), Vec::new());
            doc.set_attribute(new, "class", r.pick(&CLASSES));
            doc.append_child(at, new);
            at = if r.below(2) == 0 { new } else { root };
        }
        root
    });
    let scoped: Vec<ScopedSheets> = (shadow.iter())
        .map(|&scope| ScopedSheets {
            scope,
            sheets: sheets.to_vec(),
        })
        .collect();
    let mut styles: Option<StyleMap> = None;
    for step in 0..12 {
        if step > 0 {
            for _ in 0..1 + r.below(4) {
                change(&mut r, &mut doc, body, shadow);
            }
            let all: Vec<NodeId> = doc.descendants(body).collect();
            for _ in 0..r.below(3) {
                widths.insert(all[r.below(all.len())], [100.0, 400.0][r.below(2)]);
            }
        }
        let changes = doc.take_changes();
        let mut input = StyleInput {
            document: &doc,
            author_sheets: &sheets,
            scoped_sheets: &scoped,
            container_sizes: &sizes,
            media: &media,
            text: &FixedWidthText,
        };
        let styles = match &mut styles {
            Some(styles) => {
                engine.restyle(&input, styles, &changes);
                styles
            }
            none => none.insert(engine.compute_styles(&input)),
        };
        // Then layout says how wide the containers are.
        let container = |n: &NodeId| {
            let style = styles.get(*n)?;
            let width = widths.get(n).copied().unwrap_or(200.0);
            let size = ContainerSize {
                width,
                ..ContainerSize::default()
            };
            (style.container_type != ContainerType::Normal).then_some((*n, size))
        };
        let measured = doc.ids().filter_map(|n| container(&n)).collect();
        input.container_sizes = &measured;
        engine.restyle(&input, styles, &ChangeLog::default());
        let full = engine.compute_styles(&input);
        for id in doc.ids().filter(|&n| doc.is_connected(n)) {
            assert_eq!(
                styles.get(id).map(|s| s.outline_width),
                full.get(id).map(|s| s.outline_width),
                "seed {seed} shadow {with_shadow} step {step} {id:?} {:?}\nchanges {:?}\n{}",
                doc.element(id),
                changes.changes,
                rules.join("\n")
            );
        }
        sizes = measured;
        doc.release_recycled();
    }
}

#[test]
fn incremental_restyles_equal_full_ones() {
    let seeds = std::env::var("LUMEN_RESTYLE_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    for seed in std::env::var("LUMEN_RESTYLE_FROM").map_or(1, |v| v.parse().unwrap())..=seeds {
        run(seed, false);
        run(seed, true);
    }
}
