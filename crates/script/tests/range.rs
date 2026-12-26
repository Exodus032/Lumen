//! DOM Ranges, the Selection and `elementFromPoint` (reddit's components
//! abort on `document.createRange()`; hit testing for tooltips/menus).

mod support;

use support::*;

fn run_logged(js: &str) -> Vec<String> {
    let mut f = fixture();
    f.run(js);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    f.host.borrow().logs()
}

#[test]
fn range_boundaries_text_and_comparisons() {
    let logs = run_logged(
        r#"
        const log = m => console.log(String(m));
        const p = document.getElementById('b');
        p.innerHTML = 'Hello <b>big</b> world';
        const [t1, b, t3] = p.childNodes;
        const r = document.createRange();
        log(r.startContainer === document && r.collapsed);
        r.setStart(t1, 2);
        r.setEnd(t3, 3);
        log(r.toString());
        log(r.commonAncestorContainer === p);
        log(r.comparePoint(b, 0) + ' ' + r.comparePoint(t1, 1) + ' ' + r.comparePoint(t3, 4));
        log(r.isPointInRange(b.firstChild, 1) + ' ' + r.intersectsNode(b) + ' ' + r.intersectsNode(document.getElementById('c')));
        const r2 = r.cloneRange();
        r2.selectNode(b);
        log(r.compareBoundaryPoints(Range.START_TO_START, r2) + ' ' + r.compareBoundaryPoints(Range.END_TO_END, r2));
        // An end before the start collapses the range to the new end.
        r2.setEnd(t1, 0);
        log(r2.collapsed + ' ' + (r2.startContainer === t1));
        try { r.setStart(t1, 99); } catch (e) { log(e.name); }
        try { r.selectNode(document); } catch (e) { log(e.name); }
        log([typeof Range, typeof StaticRange, typeof AbstractRange, r instanceof AbstractRange].join());
        log(new StaticRange({ startContainer: t1, startOffset: 1, endContainer: t1, endOffset: 1 }).collapsed);
        "#,
    );
    assert_eq!(
        logs,
        [
            "true",
            "llo big wo",
            "true",
            "0 -1 1",
            "true true false",
            "-1 1",
            "true true",
            "IndexSizeError",
            "InvalidNodeTypeError",
            "function,function,function,true",
            "true",
        ]
    );
}

#[test]
fn range_clone_extract_delete_insert_and_surround() {
    let logs = run_logged(
        r#"
        const log = m => console.log(String(m));
        const html = f => { const d = document.createElement('div'); d.appendChild(f); return d.innerHTML; };
        const p = document.getElementById('b');
        const reset = () => { p.innerHTML = 'Hello <b>big</b> world'; return p.childNodes; };
        let [t1, , t3] = reset();
        const r = document.createRange();
        r.setStart(t1, 2); r.setEnd(t3, 3);
        log(html(r.cloneContents()) + ' | ' + p.innerHTML);
        log(html(r.extractContents()) + ' | ' + p.innerHTML);
        log(r.collapsed + ' ' + (r.startContainer === p) + ' ' + r.startOffset);
        [t1, , t3] = reset();
        r.setStart(t1, 2); r.setEnd(t3, 3);
        r.deleteContents();
        log(p.innerHTML);
        reset();
        r.selectNodeContents(p); r.collapse(true);
        const s = document.createElement('span'); s.textContent = 'S';
        r.insertNode(s);
        log(p.innerHTML + ' ' + r.endOffset);
        [t1] = reset();
        r.setStart(t1, 1); r.setEnd(t1, 3);
        r.surroundContents(document.createElement('i'));
        log(p.innerHTML);
        [t1, , t3] = reset();
        r.setStart(t1, 2); r.setEnd(p.childNodes[1].firstChild, 1);
        try { r.surroundContents(document.createElement('i')); } catch (e) { log(e.name); }
        const frag = r.createContextualFragment('<i>x</i>y');
        log(frag.childNodes.length + ' ' + frag.firstChild.localName);
        "#,
    );
    assert_eq!(
        logs,
        [
            "llo <b>big</b> wo | Hello <b>big</b> world",
            "llo <b>big</b> wo | Herld",
            "true true 1",
            "Herld",
            "<span>S</span>Hello <b>big</b> world 1",
            "H<i>el</i>lo <b>big</b> world",
            "InvalidStateError",
            "2 i",
        ]
    );
}

#[test]
fn selection_holds_script_ranges() {
    let logs = run_logged(
        r#"
        const log = m => console.log(String(m));
        const sel = getSelection();
        log(sel === document.getSelection() && sel instanceof Selection);
        log(sel.rangeCount + ' ' + sel.type + ' ' + sel.anchorNode);
        const p = document.getElementById('b');
        sel.selectAllChildren(p);
        log(sel.rangeCount + ' ' + sel.type + ' ' + sel.toString() + ' ' + (sel.anchorNode === p));
        const t = p.firstChild;
        sel.setBaseAndExtent(t, 4, t, 1);
        log(sel.direction + ' ' + sel.anchorOffset + ' ' + sel.focusOffset + ' ' + sel.getRangeAt(0).toString());
        log(sel.containsNode(t, true) + ' ' + sel.containsNode(document.getElementById('c'), true));
        sel.collapseToEnd();
        log(sel.type + ' ' + sel.isCollapsed);
        sel.removeAllRanges();
        try { sel.getRangeAt(0); } catch (e) { log(e.name); }
        "#,
    );
    assert_eq!(
        logs,
        [
            "true",
            "0 None null",
            "1 Range hello true",
            "backward 4 1 ell",
            "true false",
            "Caret true",
            "IndexSizeError",
        ]
    );
}

#[test]
fn element_from_point_uses_layout_hit_testing() {
    let logs = run_logged(
        r#"
        const log = m => console.log(String(m));
        const a = document.getElementById('a');
        const r = a.getBoundingClientRect();
        log(document.elementFromPoint(r.left + 5, r.top + 5) === a);
        const text = document.getElementById('b').firstChild;
        log(document.elementFromPoint(-1, 5) + ' ' + document.elementFromPoint(5000, 5));
        const all = document.elementsFromPoint(r.left + 5, r.top + 5);
        log(all[0] === a && all[all.length - 1] === document.documentElement);
        log(text.nodeType);
        "#,
    );
    assert_eq!(logs, ["true", "null null", "true", "3"]);
}

/// Hits inside a shadow tree are retargeted: the document sees the host,
/// the shadow root sees its own element (archive.org's components hit-test
/// through `shadowRoot.elementFromPoint`).
#[test]
fn element_from_point_retargets_shadow_hits() {
    let logs = run_logged(
        r#"
        const log = m => console.log(String(m));
        const host = document.createElement('div');
        document.body.appendChild(host);
        const root = host.attachShadow({ mode: 'open' });
        const inner = document.createElement('span');
        root.appendChild(inner);
        const r = inner.getBoundingClientRect();
        log(document.elementFromPoint(r.left + 5, r.top + 5) === host);
        log(root.elementFromPoint(r.left + 5, r.top + 5) === inner);
        const all = document.elementsFromPoint(r.left + 5, r.top + 5);
        log(all[0] === host && !all.includes(inner) && all[all.length - 1] === document.documentElement);
        const mine = root.elementsFromPoint(r.left + 5, r.top + 5);
        log(mine[0] === inner && mine.includes(host));
        "#,
    );
    assert_eq!(logs, ["true", "true", "true", "true"]);
}

/// A shadow root's own selection has the places inside it, the document's
/// the host (CKEditor's custom element edits so).
#[test]
fn selections_inside_shadow_trees() {
    let mut f = fixture();
    f.run("var host = document.createElement('div'); document.body.append(host); var root = host.attachShadow({ mode: 'open' }); root.innerHTML = '<p>abc</p>'; var text = root.firstChild.firstChild; root.getSelection().setBaseAndExtent(text, 1, text, 2);");
    assert_eq!(
        f.eval("(s => [s.anchorNode === text, s.anchorOffset, s.focusOffset, s.type].join())(root.getSelection())"),
        "true,1,2,Range"
    );
    assert_eq!(
        f.eval("(s => [s.anchorNode === host.parentNode, s.anchorNode === text].join())(document.getSelection())"),
        "true,false"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}
