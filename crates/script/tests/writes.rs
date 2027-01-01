//! Writes to the tree from script, which take shortcuts when nobody watches:
//! they do the same as the long way.

mod support;

use support::*;

const PAGE: &str = "document.body.innerHTML = '<p id=a>one</p><p id=b>one</p>'; \
    const a = document.getElementById('a'), b = document.getElementById('b');";

fn check(cases: &[(&str, &str)]) {
    let mut f = fixture();
    f.run(PAGE);
    for (js, want) in cases {
        assert_eq!(
            f.eval(&format!("String((() => {{ {js} }})())")),
            *want,
            "{js}"
        );
    }
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn text_content_replaces_the_children() {
    check(&[
        // The text nobody has seen may stay, one that script holds goes.
        ("a.textContent = 'two'; return a.innerHTML", "two"),
        (
            "const old = a.firstChild; a.textContent = 'three'; \
             return [old.data, old.parentNode, a.firstChild === old, a.firstChild.data]",
            "two,,false,three",
        ),
        (
            "const old = a.firstChild; a.textContent = 'three'; \
             return [a.firstChild === old, old.isConnected]",
            "false,false",
        ),
        (
            "a.innerHTML = 'x<b>y</b><!--z-->'; const y = a.children[0]; a.textContent = 7; \
             return [a.childNodes.length, a.innerHTML, y.parentNode, y.textContent]",
            "1,7,,y",
        ),
        (
            "a.textContent = ''; return [a.childNodes.length, a.firstChild]",
            "0,",
        ),
        ("a.textContent = null; return a.childNodes.length", "0"),
        (
            "const f = document.createDocumentFragment(); f.append(document.createElement('i')); \
             f.textContent = 'f'; return [f.childNodes.length, f.firstChild.data]",
            "1,f",
        ),
        (
            "const t = document.createTextNode('t'), c = document.createComment('c'); \
             t.textContent = 'u'; c.textContent = null; return [t.data, c.data, document.textContent]",
            "u,,",
        ),
    ]);
}

/// A node before itself: nothing where it is a child, an error where it is not
/// (that ended the page), on the short way and on the long one.
#[test]
fn nodes_go_before_themselves() {
    let code = "a.innerHTML = '<i></i><b></b>'; const said = []; \
                for (const p of [a, b]) { \
                try { p.insertBefore(a.firstChild, a.firstChild); said.push('ok'); } catch (e) { said.push(e.name); } } \
                return said.concat(a.innerHTML)";
    let watched =
        format!("new MutationObserver(() => {{}}).observe(b, {{ childList: true }}); {code}");
    let want = "ok,NotFoundError,<i></i><b></b>";
    check(&[(code, want), (&watched, want)]);
}

#[test]
fn text_content_tells_those_who_watch() {
    check(&[
        // The focus leaves what is removed.
        (
            "a.innerHTML = '<input>'; a.firstChild.focus(); const had = document.activeElement.localName; \
             a.textContent = 'x'; return [had, document.activeElement.localName]",
            "input,body",
        ),
        // A range in the text goes to the parent.
        (
            "a.textContent = 'hello'; const r = document.createRange(); r.setStart(a.firstChild, 2); \
             a.textContent = 'x'; return [r.startContainer === a, r.startOffset]",
            "true,0",
        ),
        (
            "const mo = new MutationObserver(() => {}); mo.observe(a, { childList: true }); \
             const old = a.firstChild; a.textContent = 'y'; const r = mo.takeRecords(); mo.disconnect(); \
             return [r.length, r[0].removedNodes[0] === old, r[0].addedNodes[0] === a.firstChild]",
            "1,true,true",
        ),
    ]);
}

#[test]
fn class_lists_are_ordered_sets() {
    check(&[
        (
            "a.className = ' x  y x\\tz '; a.classList.add('w', 'y'); return a.className",
            "x y z w",
        ),
        (
            "a.classList.remove('x', 'z', 'no'); return a.className",
            "y w",
        ),
        (
            "return [a.classList.toggle('y'), a.classList.toggle('q'), a.className]",
            "false,true,w q",
        ),
        // The second argument is a boolean like any other.
        (
            "return [a.classList.toggle('n', 0), a.classList.toggle('n', 1), \
             a.classList.toggle('n', 'yes'), a.classList.toggle('n', null), a.className]",
            "false,true,true,false,w q",
        ),
        ("a.classList.add(1, null); return a.className", "w q 1 null"),
        (
            "a.classList.remove('w', 'q', '1', 'null'); return [a.hasAttribute('class'), a.className]",
            "true,",
        ),
        (
            "b.classList.remove('x'); b.classList.toggle('x', false); b.classList.add(); \
             return b.hasAttribute('class')",
            "false",
        ),
        (
            "const e = f => { try { f(); return 'none'; } catch (e) { return e.name; } }; \
             a.className = 'k'; return [e(() => a.classList.add('ok', '')), e(() => a.classList.add('a b')), \
             e(() => a.classList.toggle('', false)), e(() => a.classList.remove('a\\n')), \
             e(() => Element.prototype.classList), e(() => Element.prototype.childNodes), a.className]",
            "SyntaxError,InvalidCharacterError,SyntaxError,InvalidCharacterError,TypeError,TypeError,k",
        ),
        // (That was asked of the prototype, which must not keep a list for all.)
        (
            "return [a.classList === b.classList, a.classList.length]",
            "false,1",
        ),
        (
            "const mo = new MutationObserver(() => {}); mo.observe(a, { attributes: true, attributeOldValue: true }); \
             a.classList.add('l'); const r = mo.takeRecords(); mo.disconnect(); \
             return [r.length, r[0].attributeName, r[0].oldValue]",
            "1,class,k",
        ),
    ]);
}

#[test]
fn styles_of_elements_are_their_own() {
    check(&[
        // The same writes to two elements, then different ones.
        (
            "for (const e of [a, b]) { e.style.width = '10px'; e.style.color = 'red'; } \
             a.style.width = '12.50px'; b.style.width = '11px'; a.style.left = '1px'; \
             return [a.getAttribute('style'), b.getAttribute('style')]",
            "width: 12.5px; color: red; left: 1px;,width: 11px; color: red;",
        ),
        (
            "a.style.width = '11px'; a.style.left = ''; const same = a.style.cssText === b.style.cssText; \
             b.style.color = 'blue'; return [same, a.style.color, b.style.color]",
            "true,red,blue",
        ),
        // No value, and values that are none.
        (
            "b.style.color = 'nonsense'; b.style.width = null; b.style.height = ''; return b.getAttribute('style')",
            "color: blue;",
        ),
        (
            "b.style.color = ''; return [b.hasAttribute('style'), b.style.length]",
            "true,0",
        ),
        (
            "b.style.margin = '1px 2px'; b.style.marginTop = ' 3px '; const m = b.style.margin; \
             b.style.margin = ''; return [m, b.getAttribute('style')]",
            "3px 2px 1px,",
        ),
        (
            "b.style.setProperty('color', 'red', 'important'); b.style.setProperty('--x', ' y '); \
             const s = b.getAttribute('style'); b.style.color = 'red'; return [s, b.style.cssText]",
            "color: red !important; --x: y;,color: red; --x: y;",
        ),
        (
            "b.style.setProperty('left', '1px'); b.style.setProperty('left', '2px', 'wrong'); \
             const s = b.style.left; b.style.setProperty('left', '', 'wrong'); return [s, b.style.left]",
            "1px,",
        ),
        (
            "b.style.foo = 1; return [b.style.foo, b.style.cssText]",
            "1,color: red; --x: y;",
        ),
        (
            "const mo = new MutationObserver(() => {}); mo.observe(b, { attributes: true, attributeOldValue: true }); \
             b.style.color = ''; b.style.color = ''; const r = mo.takeRecords(); mo.disconnect(); \
             return [r.length, r[0].attributeName, r[0].oldValue]",
            "1,style,color: red; --x: y;",
        ),
        (
            "const said = []; customElements.define('x-s', class extends HTMLElement { \
             static observedAttributes = ['style']; attributeChangedCallback(n, o, v) { said.push(n + o + v); } }); \
             const x = document.createElement('x-s'); x.style.left = '1px'; x.style.left = ''; return said.join()",
            "stylenullleft: 1px;,styleleft: 1px;",
        ),
    ]);
}

/// Accessors of the prototypes are found behind the helper proxies between
/// them, and so is what script puts there.
#[test]
fn accessors_are_found_behind_links() {
    check(&[
        (
            "Object.defineProperty(Node.prototype, 'mine', { get() { return this.id; }, set(v) { this.id = v; }, configurable: true }); \
             const get = e => e.mine, set = (e, v) => { e.mine = v; }; \
             const before = get(a); set(a, 'c'); const now = [before, get(a), a.id, 'mine' in a, Object.hasOwn(a, 'mine')]; \
             a.id = 'a'; delete Node.prototype.mine; now.push(get(a)); set(a, 5); now.push(Object.hasOwn(a, 'mine'), get(a)); \
             return now",
            "a,c,c,true,false,,true,5",
        ),
        (
            "let n = 0; const f = () => n++, on = (e, f) => { e.onclick = f; return e.onclick; }; \
             const was = on(a, f) === f; a.click(); return [was, n, on(a, null)]",
            "true,1,",
        ),
        // A getter alone: a write is refused.
        (
            "'use strict'; try { a.localName = 'x'; } catch (e) { return e.name; }",
            "TypeError",
        ),
        (
            "const read = o => o.nothing; return [read(a), read(document), read([]), read('')]",
            ",,,",
        ),
    ]);
}

#[test]
fn events_have_their_own_state() {
    check(&[
        (
            "const e = new Event('x', { bubbles: 1, cancelable: true }), f = new Event('y'); let path; \
             document.body.addEventListener('x', e => { e.preventDefault(); path = e.composedPath().length; }, { once: true }); \
             const r = a.dispatchEvent(e); \
             return [r, path, e.defaultPrevented, e.target === a, e.composedPath().length, f.bubbles, f.type, f.target, f.composed]",
            "false,5,true,true,0,false,y,,false",
        ),
        // A listener made on the way is heard, one of a node passed is not.
        (
            "const said = []; a.addEventListener('z', () => { \
             a.addEventListener('z', () => said.push('a'), { once: true }); \
             document.body.addEventListener('z', () => said.push('body'), { once: true }); \
             document.documentElement.setAttribute('onz', ''); }, { once: true }); \
             a.dispatchEvent(new Event('z', { bubbles: true })); return said.join()",
            "body",
        ),
    ]);
}
