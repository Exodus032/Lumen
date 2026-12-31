//! Behaviour of HTML's elements through the real pipeline, with values from
//! a Chromium: forms, dialogs, image maps, editing commands, access keys.

mod support;

use lumen_common::Point;
use lumen_common::msg::{EngineCommand, InputEvent, Key, KeyEvent, Modifiers, MouseButton};
use support::Page;

#[test]
fn a_pattern_counts_as_soon_as_script_asks() {
    let page = Page::open(
        "<!doctype html><input id=a pattern='[a-z]+' value=9><input id=b pattern='[a-z]+' value=x>\
         <input id=c pattern='(' value=9>",
    );
    assert_eq!(
        page.run("return [a, b, c].map(i => i.validity.patternMismatch + '' + i.checkValidity())"),
        "truefalse,falsetrue,falsetrue"
    );
    assert_eq!(
        page.run(
            "a.value = 'x'; b.value = '1'; return a.checkValidity() + ' ' + b.checkValidity()"
        ),
        "true false"
    );
    page.close();
}

#[test]
fn a_dialog_form_submitted_by_script_closes_it() {
    let page = Page::open(
        "<!doctype html><dialog id=d><form id=f method=dialog><button id=k value=yes>k</button></form></dialog>",
    );
    assert_eq!(
        page.run("d.showModal(); k.click(); return d.open + d.returnValue"),
        "falseyes"
    );
    assert_eq!(
        page.run("d.showModal(); f.requestSubmit(); return d.open"),
        "false"
    );
    page.close();
}

#[test]
fn details_of_a_group_close_each_other() {
    let page = Page::open(
        "<!doctype html><details name=g id=a open>1</details><details name=g id=b open>2</details>\
         <details name=h id=c open>3</details>",
    );
    let open = "return [a, b, c].map(d => d.open)";
    assert_eq!(page.run(open), "true,false,true");
    assert_eq!(
        page.run(&format!("b.open = true; {open}")),
        "true,true,true"
    );
    let later = format!("await new Promise(r => setTimeout(r, 0)); {open}");
    assert_eq!(page.run(&later), "false,true,true", "in the next task");
    page.close();
}

#[test]
fn image_maps_are_hit_and_clicked() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0}</style>\
         <img id=i usemap=#m style='width:60px;height:60px;display:block' \
         src='data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"60\" height=\"60\"/>'>\
         <map name=m><area id=r coords='0,0,20,20' href='#hit'><area id=c shape=circle coords='40,40,9' href='#c'></map>",
    );
    assert_eq!(
        page.run("return [[5,5],[40,40],[55,5]].map(p => document.elementFromPoint(...p).id)"),
        "r,c,i"
    );
    let pos = Point::new(5.0, 5.0);
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    for event in [
        InputEvent::MouseMove { pos },
        InputEvent::MouseDown {
            pos,
            button,
            modifiers,
        },
        InputEvent::MouseUp {
            pos,
            button,
            modifiers,
        },
    ] {
        page.send(EngineCommand::Input(event));
    }
    assert_eq!(page.run("return location.hash"), "#hit");
    page.close();
}

#[test]
fn access_keys_click_and_focus() {
    let page = Page::open(
        "<!doctype html><button id=b accesskey=s onclick='this.id += 1'>x</button><input id=i accesskey=F>",
    );
    let alt = |c| {
        page.send(EngineCommand::Input(InputEvent::KeyDown(KeyEvent {
            key: Key::Character(c),
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            repeat: false,
        })));
        page.run("return document.activeElement.id")
    };
    assert_eq!(alt('s'), "b1");
    assert_eq!(alt('f'), "i");
    assert_eq!(alt('q'), "i");
    page.close();
}

#[test]
fn fragments_open_what_hides_their_target() {
    let page = Page::open(
        "<!doctype html><details id=d><summary id=s>s</summary><p id=p>x</p></details>\
         <div id=u hidden=until-found><p id=q>y</p></div>",
    );
    assert_eq!(
        page.run("location.hash = 's'; return [d.open, u.hidden]"),
        "false,until-found"
    );
    page.run("location.hash = 'p'; return 0");
    page.run("u.onbeforematch = () => window.told = 1; location.hash = 'q'; return 0");
    assert_eq!(
        page.run("return [d.open, u.hidden, window.told]"),
        "true,false,1"
    );
    page.close();
}

#[test]
fn editing_commands_change_the_markup() {
    let page = Page::open("<!doctype html><div id=e contenteditable></div>");
    let run = |html: &str, command: &str| {
        page.run(&format!(
            "e.innerHTML = '{html}'; e.focus(); getSelection().selectAllChildren(e); \
             const l = []; e.oninput = v => l.push(v.type); e.onbeforeinput = e.oninput; \
             const done = document.execCommand({command}); return [done, e.innerHTML, l].join('|')"
        ))
    };
    for (html, command, want) in [
        (
            "<b>hello</b>",
            "'insertText',false,'new'",
            "true|<b>new</b>|input",
        ),
        (
            "abc",
            "'insertHTML',false,'<i>z</i>'",
            "true|<i>z</i>|input",
        ),
        (
            "abc",
            "'createLink',false,'http://a/'",
            "true|<a href=\"http://a/\">abc</a>|input",
        ),
        ("<a href=x>abc</a>", "'unlink'", "true|abc|input"),
        (
            "<p>a</p><p>b</p>",
            "'insertUnorderedList'",
            "true|<ul><li>a</li><li>b</li></ul>|input",
        ),
        (
            "<p>a</p>",
            "'formatBlock',false,'<h2>'",
            "true|<h2>a</h2>|input",
        ),
        (
            "<p>a</p>",
            "'justifyCenter'",
            "true|<p style=\"text-align: center;\">a</p>|input",
        ),
        (
            "abc",
            "'foreColor',false,'red'",
            "true|<font color=\"#ff0000\">abc</font>|input",
        ),
        ("<b>a</b>", "'removeFormat'", "true|a|input"),
        ("abc", "'noSuchThing'", "false|abc|"),
    ] {
        let got = run(html, command).replace('\\', "");
        assert_eq!(got, want, "{command} on {html}");
    }
    page.close();
}

#[test]
fn a_direction_follows_the_value() {
    let page = Page::open("<!doctype html><input id=i dir=auto dirname=d name=n>");
    assert_eq!(
        page.run("i.value = '\\u05d0'; return getComputedStyle(i).direction"),
        "rtl"
    );
    page.close();
}

/// `<?…>` in the page's own source; a comment that looks like one stays a
/// comment.
#[test]
fn processing_instructions_of_the_page_are_nodes() {
    let kinds = "return [...d.childNodes].map(n => n.nodeType + n.nodeName)";
    let page = Page::open("<!doctype html><div id=d><?doc x?><?xml a?><!--c--></div>");
    assert_eq!(page.run(kinds), "7doc,8#comment,8#comment");
    page.close();
    let page = Page::open("<!doctype html><div id=d><!--?doc x?--></div>");
    assert_eq!(page.run(kinds), "8#comment");
    page.close();
}

#[test]
fn a_picture_with_sources_takes_the_size_of_the_chosen_one() {
    let page = Page::open(
        "<!doctype html><picture><source media='(max-width: 1px)' srcset=x width=5 height=5>\
         <source srcset=y width=40 height=30><img id=i src=z width=10 height=10></picture>",
    );
    assert_eq!(
        page.run("return getComputedStyle(i).width + getComputedStyle(i).height"),
        "40px30px"
    );
    page.close();
}

#[test]
fn what_can_be_written_in_matches_read_write() {
    let page = Page::open(
        "<!doctype html><div id=h contenteditable><b id=b>x</b><i id=i contenteditable=false>y</i></div>\
         <input id=t><input id=c type=checkbox><input id=r readonly>",
    );
    assert_eq!(
        page.run("return [h, b, i, t, c, r].map(e => +e.matches(':read-write'))"),
        "1,1,0,1,0,0"
    );
    page.close();
}

/// The places Chrome puts the parts of a formula, in the font it takes.
#[test]
fn formulas_are_laid_out() {
    let page = Page::open(
        "<!doctype html><style>body { margin: 0; font-size: 16px } math { font-family: Cambria Math }</style>\
         <math id=m display=block><mo id=l>(</mo><mfrac id=f><mi id=a>a</mi><mi id=b>b</mi></mfrac><mo id=r>)</mo></math>\
         <math><msubsup><mi id=x>x</mi><mi id=i>i</mi><mn id=n>2</mn></msubsup><mo id=p>+</mo><mn id=o>1</mn></math>",
    );
    let boxes = "const R = e => e.getBoundingClientRect();";
    // Over each other, and the brackets as high as both.
    assert_eq!(
        page.run(&format!(
            "{boxes} return [R(a).bottom < R(b).top, R(l).height >= R(f).height, R(l).height < 45, \
             Math.abs(R(l).left + R(r).right - R(m).width) < 2, R(m).height > 25]"
        )),
        "true,true,true,true,true"
    );
    // The scripts are smaller, one above and one below; the operator keeps
    // its distance.
    assert_eq!(
        page.run(&format!(
            "{boxes} return [R(n).top < R(x).top, R(i).bottom > R(x).bottom, R(n).left >= R(x).right, \
             R(n).height < R(o).height, R(o).left - R(p).right > 3]"
        )),
        "true,true,true,true,true"
    );
    page.close();
}
