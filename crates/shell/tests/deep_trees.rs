//! Deeply nested pages. Layout, painting and the DOM operations walk the
//! tree, and a stack overflow aborts the whole browser.

mod support;

use support::Page;

const STYLE: &str = "<!DOCTYPE html><style>
.flex{display:flex} .column{display:flex;flex-direction:column} .grid{display:grid}
.inline{display:inline-block} .table{display:table} .float{float:left}
.stack{position:relative;z-index:0} .group{opacity:.99} .columns{columns:2}
.absolute{position:absolute} .scroll{overflow:auto;height:50px}
.container{container-type:inline-size} .item{display:list-item}
</style>";

/// Defines `nest(depth, tag, ...classes)`: a tree of that many elements, one
/// inside the other, with the classes in turn and a text at the bottom.
/// (Joined from copies of one part: wrappers for all of it would take
/// longer than the test.)
const NEST: &str = "
globalThis.nest = (depth, tag, ...classes) => {
  const part = document.createElement(tag);
  part.className = classes[0] || '';
  let low = part;
  for (let i = 1; i < 500; i++) {
    const e = document.createElement(tag);
    e.className = classes[i % classes.length] || '';
    low.appendChild(e);
    low = e;
  }
  low.id = 'low';
  let root = document.createTextNode('deep');
  for (let made = 0; made < depth; made += 500) {
    const copy = part.cloneNode(true);
    low = copy.querySelector('#low');
    low.removeAttribute('id');
    low.appendChild(root);
    root = copy;
  }
  return root;
};
document.body.replaceChildren(); 'ready'";

fn page() -> Page {
    let page = Page::open(&format!("{STYLE}<body></body>"));
    page.eval(NEST);
    page
}

/// 100,000 nested elements, as the parser leaves them (at most 513 deep).
#[test]
fn parsed_nesting_is_rendered() {
    for class in ["", "table", "grid", "columns"] {
        let nested = format!("<div class={class:?}>").repeat(100_000);
        let page = Page::open(&format!("{STYLE}<body>{nested}deep"));
        assert_eq!(
            page.eval("[document.querySelectorAll('div').length, document.body.innerText].join()"),
            "100000,deep"
        );
    }
}

/// Script nests without a limit: what is too deep to lay out is not
/// displayed.
#[test]
fn built_nesting_is_rendered() {
    let page = page();
    for class in [
        "",
        "flex",
        "column",
        "grid",
        "inline",
        "table",
        "float",
        "stack",
        "group",
        "columns",
        "absolute",
        "scroll",
        "container",
        "item",
    ] {
        let js = format!(
            "document.body.replaceChildren(nest(20000, 'div', '{class}'));
             document.body.firstChild.getClientRects().length"
        );
        assert_eq!(page.eval(&js), "1", "{class}");
        page.tab(false);
    }
    // Text, whose boxes are cut out of inline elements, and images.
    page.eval("document.body.replaceChildren(nest(20000, 'span')); document.body.offsetHeight");
    page.eval(
        "const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
         let low = svg;
         for (let i = 0; i < 2000; i++) {
           const g = document.createElementNS(svg.namespaceURI, 'g');
           low.appendChild(g); low = g;
         }
         document.body.replaceChildren(svg); document.body.offsetHeight",
    );
    // Through shadow trees and slots.
    page.eval(
        "const host = () => {
           const e = document.createElement('div');
           e.attachShadow({ mode: 'open' }).appendChild(document.createElement('slot'));
           return e;
         };
         const inside = host(), slotted = host();
         for (let i = 0, a = inside, b = slotted; i < 2000; i++) {
           a = a.shadowRoot.appendChild(host()); b = b.appendChild(host());
         }
         document.body.replaceChildren(inside, slotted); document.body.offsetHeight",
    );
    assert_eq!(
        page.eval("document.body.replaceChildren(); 'alive'"),
        "alive"
    );
}

/// Script asks for a layout where its own stack ends.
#[test]
fn layout_at_the_end_of_the_script_stack() {
    let page = page();
    let js = "document.body.replaceChildren(nest(2000, 'div', 'table'));
              let asked = 0;
              const dive = () => {
                try { dive(); } catch { if (!asked++) document.body.offsetHeight; }
              };
              dive(); asked > 0";
    assert_eq!(page.eval(js), "true");
}

/// Every level laid out its content (at least) twice for these.
#[test]
fn nested_layouts_do_not_multiply() {
    let page = page();
    for classes in ["'absolute'", "'columns', 'grid'", "'columns', 'column'"] {
        let js = format!(
            "document.body.replaceChildren(nest(500, 'div', {classes}));
             document.body.firstChild.getClientRects().length"
        );
        assert_eq!(page.eval(&js), "1", "{classes}");
    }
}

/// The DOM operations that go through a whole tree.
#[test]
fn deep_trees_are_walked_without_recursion() {
    let page = page();
    page.eval("globalThis.root = nest(100000, 'div'); document.body.replaceChildren(root); 0");
    let import = "document.implementation.createHTMLDocument('')";
    for (js, expected) in [
        ("root.textContent", "deep"),
        ("document.body.innerText", ""),
        ("root.outerHTML.length", "2000004"),
        ("root.cloneNode(true).textContent", "deep"),
        ("root.isEqualNode(root.cloneNode(true))", "true"),
        ("document.querySelector('div:empty')", "null"),
        (
            "getSelection().selectAllChildren(root), getSelection().toString()",
            "",
        ),
        ("document.elementFromPoint(10, 10).tagName", "HTML"),
        (
            &format!("{import}.importNode(root, true).textContent"),
            "deep",
        ),
        (
            &format!("{import}.body.appendChild(root).textContent"),
            "deep",
        ),
    ] {
        assert_eq!(page.eval(js), expected, "{js}");
        page.tab(false);
    }
    // One deeper than script's own stack.
    page.eval("root = nest(5000, 'div'); root.normalize(); root.textContent");
}
