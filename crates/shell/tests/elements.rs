//! Behaviour of HTML's elements through the real pipeline, with values from
//! a Chromium: forms, dialogs, image maps, editing commands, access keys.

mod support;

use lumen_common::Point;
use lumen_common::msg::{
    EngineCommand, InputEvent, Key, KeyEvent, Modifiers, MouseButton,
};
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
        page.run("a.value = 'x'; b.value = '1'; return a.checkValidity() + ' ' + b.checkValidity()"),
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
    assert_eq!(page.run(&format!("b.open = true; {open}")), "true,true,true");
    assert_eq!(page.run(open), "false,true,true", "in the next task");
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
        page.run(
            "return [[5,5],[40,40],[55,5]].map(p => document.elementFromPoint(...p).id)"
        ),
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
        ("<b>hello</b>", "'insertText',false,'new'", "true|<b>new</b>|input"),
        ("abc", "'insertHTML',false,'<i>z</i>'", "true|<i>z</i>|input"),
        ("abc", "'createLink',false,'http://a/'", "true|<a href=\"http://a/\">abc</a>|input"),
        ("<a href=x>abc</a>", "'unlink'", "true|abc|input"),
        ("<p>a</p><p>b</p>", "'insertUnorderedList'", "true|<ul><li>a</li><li>b</li></ul>|input"),
        ("<p>a</p>", "'formatBlock',false,'<h2>'", "true|<h2>a</h2>|input"),
        ("<p>a</p>", "'justifyCenter'", "true|<p style=\"text-align: center;\">a</p>|input"),
        ("abc", "'foreColor',false,'red'", "true|<font color=\"#ff0000\">abc</font>|input"),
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
