//! Layout benchmark and incremental-relayout check on a saved page
//! (`<style>`s only): times full layouts, then appends text to random
//! elements and checks each `relayout_subtrees` patch against a fresh full
//! layout.
//!
//! `cargo run --release -p lumen-shell --example layout_bench -- page.html [n] [edits] [images]`
//!
//! With `images`, every edit is the arrival of an `<img>`'s picture (of a
//! random size) instead.
#![allow(clippy::all)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::geom::Size;
use lumen_common::image::DecodedImage;
use lumen_common::layout::{
    ImageMap, LayoutDirty, LayoutEngine, LayoutInput, LayoutTree, Relayout,
};
use lumen_common::style::{
    ColorScheme, MediaContext, PseudoElement, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_css::CssEngine;
use lumen_html::Html5everParser;
use lumen_layout::TaffyLayout;
use lumen_text::LumenTextSystem;

const VIEWPORT: Size = Size::new(1280.0, 724.0);

fn styles(
    engine: &CssEngine,
    doc: &Document,
    sheets: &[Arc<dyn Stylesheet>],
    text: &LumenTextSystem,
) -> StyleMap {
    let media = MediaContext {
        viewport: VIEWPORT,
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: true,
        print: false,
    };
    engine.compute_styles(&StyleInput {
        document: doc,
        author_sheets: sheets,
        scoped_sheets: &[],
        media: &media,
        container_sizes: &std::collections::HashMap::new(),
        text,
    })
}

fn input<'a>(
    doc: &'a Document,
    styles: &'a StyleMap,
    text: &'a LumenTextSystem,
    images: &'a ImageMap,
) -> LayoutInput<'a> {
    LayoutInput {
        document: doc,
        styles,
        viewport: VIEWPORT,
        text,
        images,
        css_images: None,
        videos: lumen_common::media::empty_video_map(),
    }
}

/// The element whose content `n` is.
fn around(doc: &Document, n: NodeId) -> Option<NodeId> {
    let p = doc.node(n).parent()?;
    Some(doc.shadow_host(p).unwrap_or(p))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let html = std::fs::read(&args[1]).unwrap();
    let n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(20);
    let edits: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let url = Url::parse("https://example.com/").unwrap();
    let mut doc = Html5everParser::new().parse(&html, None, &url, false);
    let text = LumenTextSystem::new();
    let engine = CssEngine::new();
    let sheets: Vec<Arc<dyn Stylesheet>> = doc
        .descendants(doc.root())
        .filter(|&n| doc.element(n).is_some_and(|e| e.is("style")))
        .map(|n| engine.parse_stylesheet(&doc.text_content(n), &url, &[]))
        .collect();
    let only_images = args.get(4).is_some_and(|s| s == "images");
    let mut images = ImageMap::new();
    let layout = TaffyLayout::new();
    let mut st = styles(&engine, &doc, &sheets, &text);
    let mut tree = layout.layout(&input(&doc, &st, &text, &images));
    println!("fragments {}", tree.fragments.len());
    let t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(layout.layout(&input(&doc, &st, &text, &images)));
    }
    println!(
        "full layout {:.2} ms",
        t.elapsed().as_secs_f64() * 1e3 / n.max(1) as f64
    );

    // Candidate edit targets: displayed elements in the body with a box.
    let laid: std::collections::HashSet<NodeId> =
        tree.fragments.iter().filter_map(|f| f.node).collect();
    let targets: Vec<NodeId> = doc
        .ids()
        .filter(|&id| {
            doc.element(id).is_some_and(|e| !only_images || e.is("img")) && laid.contains(&id)
        })
        .collect();
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rand = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let (mut patched, mut moved, mut refused, mut wrong) = (0, 0, 0, 0);
    let mut t_moved = Duration::ZERO;
    let (mut t_patch, mut t_full, mut t_refused) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    for k in 0..edits {
        let el = targets[rand(targets.len())];
        if !doc.is_connected(el) {
            continue;
        }
        let words = [
            "x",
            " more text here",
            " a",
            "longer words appended to this element ",
        ];
        // Text into the element (root: it), or a change of the element
        // itself (root: its parent element).
        let root = match k % 5 {
            _ if only_images => {
                let (w, h) = (1 + rand(1200) as u32, 1 + rand(900) as u32);
                images.insert(
                    el,
                    Arc::new(DecodedImage::raster(w, h, vec![0; (w * h * 4) as usize])),
                );
                around(&doc, el).unwrap_or(el)
            }
            0 | 1 => {
                doc.append_text(el, words[k % words.len()]);
                el
            }
            2 => {
                doc.set_attribute(el, "style", "padding: 1.5px 3px; margin-top: 2.25px");
                around(&doc, el)
                    .filter(|&p| doc.element(p).is_some())
                    .unwrap_or(el)
            }
            3 => {
                doc.set_attribute(el, "hidden", "");
                around(&doc, el)
                    .filter(|&p| doc.element(p).is_some())
                    .unwrap_or(el)
            }
            _ => match doc.children(el).find(|&c| doc.element(c).is_some()) {
                Some(c) => {
                    doc.detach(c);
                    el
                }
                None => {
                    doc.set_attribute(el, "style", "font-size: 13.5px");
                    around(&doc, el)
                        .filter(|&p| doc.element(p).is_some())
                        .unwrap_or(el)
                }
            },
        };
        if !doc.is_connected(root) {
            continue;
        }
        let old = std::mem::replace(&mut st, styles(&engine, &doc, &sheets, &text));
        // As the page does: the parent of every element whose style changed
        // (its pseudo-elements': the element), outermost only.
        let mut roots = vec![root];
        let mut touched = vec![el];
        for id in doc.ids() {
            if doc.element(id).is_none() || !doc.is_connected(id) {
                continue;
            }
            let pseudo = [
                PseudoElement::Before,
                PseudoElement::After,
                PseudoElement::Marker,
            ]
            .into_iter()
            .any(|p| old.pseudo(id, p) != st.pseudo(id, p));
            if old.get(id) != st.get(id) {
                touched.push(id);
                match around(&doc, id).filter(|&p| doc.element(p).is_some()) {
                    Some(p) => roots.push(p),
                    None => roots.push(id),
                }
            } else if pseudo {
                touched.push(id);
                roots.push(id);
            }
        }
        let inside = |a: NodeId, r: NodeId| a == r || doc.ancestors(a).any(|x| x == r);
        let all = roots.clone();
        roots.retain(|&r| !all.iter().any(|&o| o != r && inside(r, o)));
        roots.sort();
        roots.dedup();
        let inp = input(&doc, &st, &text, &images);
        let before: LayoutTree = tree.clone();
        let t0 = Instant::now();
        let dirty = LayoutDirty {
            roots: &roots,
            touched: Some(&touched),
        };
        let done = layout.relayout_subtrees(&inp, &mut tree, dirty);
        let dt = t0.elapsed();
        let ok = done != Relayout::Refused;
        if done == Relayout::Moved {
            moved += 1;
            t_moved += dt;
        }
        let t1 = Instant::now();
        let full = layout.layout(&inp);
        t_full += t1.elapsed();
        if ok {
            patched += 1;
            t_patch += dt;
            if tree != full {
                wrong += 1;
                let i = (0..full.fragments.len().max(tree.fragments.len()))
                    .find(|&i| tree.fragments.get(i) != full.fragments.get(i));
                let desc = |n: NodeId| {
                    doc.element(n)
                        .map(|e| {
                            format!(
                                "{}#{}.{}",
                                e.name,
                                e.id().unwrap_or(""),
                                e.attr("class").unwrap_or("")
                            )
                        })
                        .unwrap_or_default()
                };
                let show = |t: &LayoutTree| {
                    i.and_then(|i| t.fragments.get(i)).map(|f| {
                        let s = format!(
                            "{:?} {:?} {:?} {:?} b{:?} p{:?} m{:?} ch{:?} {}",
                            f.node.map(desc),
                            f.rect,
                            f.sub,
                            (f.style.display, f.style.position),
                            f.border,
                            f.padding,
                            f.margin,
                            f.children.len(),
                            format!("{:?}", f.kind)
                                .chars()
                                .take(300)
                                .collect::<String>()
                        );
                        s
                    })
                };
                eprintln!(
                    "MISMATCH edit {k} op {} on {} root {}: fragment {i:?} (lens {} {})\n patched {:?}\n full    {:?}",
                    k % 5,
                    desc(el),
                    desc(root),
                    tree.fragments.len(),
                    full.fragments.len(),
                    show(&tree),
                    show(&full)
                );
                let j = (0..full.fragments.len().max(tree.fragments.len())).find(|&j| {
                    tree.fragments.get(j).map(|f| (f.node, f.rect))
                        != full.fragments.get(j).map(|f| (f.node, f.rect))
                });
                if let Some(j) = j {
                    for t in [&tree, &full] {
                        for q in j.saturating_sub(3)..(j + 4).min(t.fragments.len()) {
                            let f = &t.fragments[q];
                            eprintln!(
                                "   {q} {:?} {:?} {:?} {:?} {}",
                                f.node.map(desc),
                                f.rect,
                                f.sub,
                                f.style.display,
                                format!("{:?}", f.kind).chars().take(80).collect::<String>()
                            );
                        }
                        eprintln!("   --");
                    }
                }
                if tree.fragments == full.fragments {
                    eprintln!(
                        "  fragments equal; other fields: docsize {:?} {:?} transforms {} {} scroll {} {} cs {} {} tl {:?} {:?}",
                        tree.document_size,
                        full.document_size,
                        tree.transforms.len(),
                        full.transforms.len(),
                        tree.scroll_overflow.len(),
                        full.scroll_overflow.len(),
                        tree.container_sizes.len(),
                        full.container_sizes.len(),
                        tree.top_layer,
                        full.top_layer
                    );
                }
                tree = full;
            }
        } else {
            refused += 1;
            t_refused += dt;
            assert!(tree == before, "refusal changed the tree");
            tree = full;
        }
    }
    if edits > 0 {
        println!(
            "edits {edits}: patched {} (avg {:.3} ms), rest kept {moved} (avg {:.3} ms), refused {refused} (avg {:.3} ms), wrong {wrong}; full avg {:.2} ms",
            patched - moved,
            (t_patch - t_moved).as_secs_f64() * 1e3 / (patched - moved).max(1) as f64,
            t_moved.as_secs_f64() * 1e3 / moved.max(1) as f64,
            t_refused.as_secs_f64() * 1e3 / refused.max(1) as f64,
            t_full.as_secs_f64() * 1e3 / edits as f64
        );
    }
}
