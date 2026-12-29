//! Where two versions of one vector image differ: a page that animates a dot
//! of a large inline `<svg>` makes a new image with every frame.

use lumen_common::geom::Rect;
use resvg::tiny_skia::Transform;
use resvg::usvg::{
    BaseGradient, ClipPath, Fill, Group, Image, ImageKind, Mask, Node, Paint, Path, Stroke, Tree,
};

/// The boxes (in tree coordinates, strokes included) of what is another in
/// `a` than in `b`; `None`: not known.
pub(super) fn boxes(a: &Tree, b: &Tree) -> Option<Vec<Rect>> {
    let mut out = Vec::new();
    group(a.root(), b.root(), &mut out)?;
    Some(out)
}

fn same_tree(a: &Tree, b: &Tree) -> bool {
    a.size() == b.size() && same_group(a.root(), b.root())
}

fn same_group(a: &Group, b: &Group) -> bool {
    let mut out = Vec::new();
    group(a, b, &mut out).is_some() && out.is_empty()
}

fn add(out: &mut Vec<Rect>, node: &Node) -> Option<()> {
    let r = node.abs_layer_bounding_box()?;
    out.push(Rect::new(r.x(), r.y(), r.width(), r.height()));
    Some(())
}

fn group(a: &Group, b: &Group, out: &mut Vec<Rect>) -> Option<()> {
    let (mut x, mut y) = (a.children(), b.children());
    // (One more or one less moves the others on.)
    if x.len() != y.len() {
        while let ([p, rest @ ..], [q, others @ ..]) = (x, y)
            && same_node(p, q)
        {
            (x, y) = (rest, others);
        }
        while let ([rest @ .., p], [others @ .., q]) = (x, y)
            && same_node(p, q)
        {
            (x, y) = (rest, others);
        }
        return x.iter().chain(y).try_for_each(|n| add(out, n));
    }
    for (p, q) in x.iter().zip(y) {
        match (p, q) {
            (Node::Group(g), Node::Group(h)) if same_frame(g, h) => group(g, h, out)?,
            _ if same_node(p, q) => {}
            _ => {
                add(out, p)?;
                add(out, q)?;
            }
        }
    }
    Some(())
}

/// Whether two groups put what is in them onto the image alike, each pixel by
/// itself. (Filters do not.)
fn same_frame(a: &Group, b: &Group) -> bool {
    a.abs_transform() == b.abs_transform()
        && a.opacity() == b.opacity()
        && a.blend_mode() == b.blend_mode()
        && a.isolate() == b.isolate()
        && a.filters().is_empty()
        && b.filters().is_empty()
        && both(a.clip_path(), b.clip_path(), same_clip)
        && both(a.mask(), b.mask(), same_mask)
}

fn both<T: ?Sized>(a: Option<&T>, b: Option<&T>, same: impl Fn(&T, &T) -> bool) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => same(a, b),
        _ => false,
    }
}

fn same_clip(a: &ClipPath, b: &ClipPath) -> bool {
    a.transform() == b.transform()
        && both(a.clip_path(), b.clip_path(), same_clip)
        && same_group(a.root(), b.root())
}

fn same_mask(a: &Mask, b: &Mask) -> bool {
    a.rect() == b.rect()
        && a.kind() == b.kind()
        && both(a.mask(), b.mask(), same_mask)
        && same_group(a.root(), b.root())
}

fn same_node(a: &Node, b: &Node) -> bool {
    match (a, b) {
        (Node::Group(a), Node::Group(b)) => same_frame(a, b) && same_group(a, b),
        (Node::Path(a), Node::Path(b)) => same_path(a, b),
        (Node::Image(a), Node::Image(b)) => same_image(a, b),
        (Node::Text(a), Node::Text(b)) => same_group(a.flattened(), b.flattened()),
        _ => false,
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.is_visible() == b.is_visible()
        && a.abs_transform() == b.abs_transform()
        && a.paint_order() == b.paint_order()
        && a.rendering_mode() == b.rendering_mode()
        && a.data() == b.data()
        && both(a.fill(), b.fill(), same_fill)
        && both(a.stroke(), b.stroke(), same_stroke)
}

fn same_fill(a: &Fill, b: &Fill) -> bool {
    a.opacity() == b.opacity() && a.rule() == b.rule() && same_paint(a.paint(), b.paint())
}

fn same_stroke(a: &Stroke, b: &Stroke) -> bool {
    a.width() == b.width()
        && a.opacity() == b.opacity()
        && a.linecap() == b.linecap()
        && a.linejoin() == b.linejoin()
        && a.miterlimit().get() == b.miterlimit().get()
        && a.dasharray() == b.dasharray()
        && a.dashoffset() == b.dashoffset()
        && same_paint(a.paint(), b.paint())
}

fn same_paint(a: &Paint, b: &Paint) -> bool {
    match (a, b) {
        (Paint::LinearGradient(a), Paint::LinearGradient(b)) => {
            [a.x1(), a.y1(), a.x2(), a.y2()] == [b.x1(), b.y1(), b.x2(), b.y2()]
                && same_gradient(a, b)
        }
        (Paint::RadialGradient(a), Paint::RadialGradient(b)) => {
            [a.cx(), a.cy(), a.fx(), a.fy()] == [b.cx(), b.cy(), b.fx(), b.fy()]
                && a.r() == b.r()
                && a.fr() == b.fr()
                && same_gradient(a, b)
        }
        (Paint::Pattern(a), Paint::Pattern(b)) => {
            a.transform() == b.transform() && a.rect() == b.rect() && same_group(a.root(), b.root())
        }
        _ => a == b,
    }
}

fn same_gradient(a: &BaseGradient, b: &BaseGradient) -> bool {
    let (x, y) = (a.stops(), b.stops());
    a.transform() == b.transform()
        && a.spread_method() == b.spread_method()
        && x.len() == y.len()
        && x.iter().zip(y).all(|(s, t)| {
            (s.offset(), s.color(), s.opacity()) == (t.offset(), t.color(), t.opacity())
        })
}

fn same_image(a: &Image, b: &Image) -> bool {
    a.is_visible() == b.is_visible()
        && a.abs_transform() == b.abs_transform()
        && a.size() == b.size()
        && a.rendering_mode() == b.rendering_mode()
        && match (a.kind(), b.kind()) {
            (ImageKind::JPEG(a), ImageKind::JPEG(b))
            | (ImageKind::PNG(a), ImageKind::PNG(b))
            | (ImageKind::GIF(a), ImageKind::GIF(b))
            | (ImageKind::WEBP(a), ImageKind::WEBP(b)) => a == b,
            (ImageKind::SVG(a), ImageKind::SVG(b)) => same_tree(a, b),
            _ => false,
        }
}

/// `r` after `transform` (the box around it).
pub(super) fn place(r: &Rect, transform: Transform) -> Rect {
    let mut corners = [
        (r.x, r.y),
        (r.max_x(), r.y),
        (r.x, r.max_y()),
        (r.max_x(), r.max_y()),
    ]
    .map(|(x, y)| resvg::tiny_skia::Point::from_xy(x, y));
    transform.map_points(&mut corners);
    let min = |of: fn(&resvg::tiny_skia::Point) -> f32| {
        corners.iter().map(of).fold(f32::INFINITY, f32::min)
    };
    let max = |of: fn(&resvg::tiny_skia::Point) -> f32| {
        corners.iter().map(of).fold(f32::NEG_INFINITY, f32::max)
    };
    let (x, y) = (min(|p| p.x), min(|p| p.y));
    Rect::new(x, y, max(|p| p.x) - x, max(|p| p.y) - y)
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn picture(dot: &str) -> Arc<dyn VectorImage> {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="120" viewBox="0 0 400 240"><defs><linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue" stop-opacity=".3"/></linearGradient><pattern id="p" width="8" height="8" patternUnits="userSpaceOnUse"><path d="M0 0H8V8" stroke="#333" fill="none"/></pattern><clipPath id="c"><circle cx="200" cy="120" r="110"/></clipPath><mask id="m"><rect width="400" height="240" fill="url(#g)"/></mask></defs><rect width="400" height="240" fill="url(#g)"/><g clip-path="url(#c)" opacity=".7"><rect width="400" height="240" fill="url(#p)"/>{dot}</g><g mask="url(#m)"><path d="M10 10L390 200" stroke="green" stroke-width="5"/></g></svg>"##
        );
        decode(svg.as_bytes(), None)
            .unwrap()
            .vector
            .clone()
            .unwrap()
    }

    #[test]
    fn a_moved_dot_changes_only_where_it_was_and_is() {
        let at = |x: i32| picture(&format!(r#"<circle cx="{x}" cy="100" r="6" fill="lime"/>"#));
        let (old, new) = (at(150), at(260));
        let (w, h) = (300, 180);
        let changed = new.changed_since(&*old, w as f32, h as f32).unwrap();
        assert_eq!(changed.len(), 2, "{changed:?}");
        assert!(changed.iter().all(|r| r.width < 10.0 && r.height < 10.0));
        let (a, b) = (old.render(w, h).unwrap(), new.render(w, h).unwrap());
        let mut differing = 0;
        for (i, (p, q)) in a.chunks(4).zip(b.chunks(4)).enumerate() {
            let (x, y) = ((i as u32 % w) as f32, (i as u32 / w) as f32);
            if p != q {
                differing += 1;
                let near = |r: &lumen_common::geom::Rect| {
                    x >= r.x - 2.0 && x < r.max_x() + 2.0 && y >= r.y - 2.0 && y < r.max_y() + 2.0
                };
                assert!(changed.iter().any(near), "{x} {y}");
            }
        }
        assert!(differing > 0);
        assert_eq!(new.changed_since(&*at(260), 300.0, 180.0), Some(vec![]));
    }

    #[test]
    fn whatever_differs_is_found() {
        let dot = r#"<circle cx="150" cy="100" r="6" fill="lime" stroke="red"/>"#;
        let old = picture(dot);
        for other in [
            "",
            r#"<circle cx="150" cy="100" r="7" fill="lime" stroke="red"/>"#,
            r#"<circle cx="150" cy="100" r="6" fill="blue" stroke="red"/>"#,
            r#"<circle cx="150" cy="100" r="6" fill="url(#g)" stroke="red"/>"#,
            r#"<circle cx="150" cy="100" r="6" fill="lime" stroke="red" stroke-width="3"/>"#,
            r#"<circle cx="150" cy="100" r="6" fill="lime" stroke="red" opacity=".5"/>"#,
            r#"<circle cx="150" cy="100" r="6" fill="lime" stroke="red"/><path d="M3 3h9v9"/>"#,
        ] {
            let changed = picture(other).changed_since(&*old, 200.0, 120.0);
            assert!(changed.is_some_and(|c| !c.is_empty()), "{other}");
        }
    }
}
