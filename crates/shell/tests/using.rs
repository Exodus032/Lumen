//! What pages do when they are used: keys, clicks, fields. Expectations are
//! Chromium's.

mod support;

use lumen_common::msg::{EngineCommand, InputEvent, Key, KeyEvent, Modifiers, NamedKey};
use support::Page;

fn press(page: &Page, key: NamedKey) {
    page.send(EngineCommand::Input(InputEvent::KeyDown(KeyEvent {
        key: Key::Named(key),
        modifiers: Modifiers::default(),
        repeat: false,
    })));
}

/// Clicks a script dispatches do what the user's do (MDN's search opens its
/// results by them).
#[test]
fn dispatched_clicks_activate() {
    let page = Page::open(
        r##"<!doctype html><div id=box><a id=a href="#a"><b id=b>x</b></a><input type=checkbox id=k><label id=l for=k>l</label><details id=d><summary id=s><i id=i>s</i></summary>t</details><form id=f><button id=go>go</button><button id=off disabled><u id=u>x</u></button><button id=rs type=reset>r</button><input id=v value=1></form><input type=radio name=r id=r1 checked><input type=radio name=r id=r2><input type=checkbox id=kd disabled></div>
<script>window.out=[];const L=x=>out.push(x),click=(o)=>new MouseEvent('click',{bubbles:true,cancelable:true,...o});
f.addEventListener('submit',e=>{L('submit:'+e.submitter?.id+':'+e.isTrusted);e.preventDefault()});for(const t of ['change','input'])box.addEventListener(t,e=>L(t+':'+e.target.id+':'+e.target.checked));
box.addEventListener('click',e=>L('click:'+e.target.id+':'+e.isTrusted));
const go=(n,el,ev)=>{L('> '+n);const r=el.dispatchEvent(ev);L(r+':'+location.hash+':'+[k,r1,r2,kd].map(x=>+x.checked).join('')+':'+d.open);if(location.hash)location.hash=''};
go('link',b,click());go('no bubble',b,click({bubbles:false}));go('no bubble a',a,click({bubbles:false,cancelable:false}));go('plain event',a,new Event('click',{bubbles:true,cancelable:true}));go('pointer',a,new PointerEvent('click',{bubbles:true}));
go('box',k,click());go('box no',k,(()=>{const e=click();k.addEventListener('click',e=>{L('in '+k.checked);e.preventDefault()},{once:true});return e})());go('label',l,click());go('summary',i,click());go('submit',window.go2=document.getElementById('go'),click());go('off',off,click());go('u in off',u,click());v.value=2;go('reset',rs,click());L(v.value);
go('radio',r2,click());go('kd',kd,click());const n=document.createElement('a');n.href='#loose';go('loose',n,click());go('mousedown',a,new MouseEvent('mousedown',{bubbles:true}));L('> off.click');off.click();u.click();L('end')</script>"##,
    );
    let log = page.eval("out.join(' ')");
    let steps: Vec<&str> = log.split(" > ").collect();
    assert_eq!(
        steps,
        [
            "> link click:b:false true:#a:0100:false",
            "no bubble true::0100:false",
            "no bubble a true:#a:0100:false",
            "plain event click:a:false true::0100:false",
            "pointer click:a:false true:#a:0100:false",
            "box click:k:false input:k:true change:k:true true::1100:false",
            "box no in false click:k:false false::1100:false",
            "label click:l:false click:k:false input:k:false change:k:false true::0100:false",
            "summary click:i:false true::0100:true",
            "submit click:go:false submit:go:true true::0100:true",
            "off click:off:false true::0100:true",
            "u in off click:u:false true::0100:true",
            "reset click:rs:false true::0100:true 1",
            "radio click:r2:false input:r2:true change:r2:true true::0010:true",
            "kd click:kd:false input:kd:true change:kd:true true::0011:true",
            "loose true:#loose:0011:true",
            "mousedown true::0011:true",
            "off.click click:u:false end"
        ]
    );
    page.close();
}

#[test]
fn escape_empties_a_search_field() {
    let page = Page::open(
        "<dialog id=d><input type=search id=s value=abc><input id=t value=abc></dialog><script>window.S=[];d.showModal();
         for (const t of ['input','search','change','cancel']) document.addEventListener(t, e => S.push(t + ':' + e.target.value + ':' + e.cancelable), true); s.focus()</script>",
    );
    press(&page, NamedKey::Escape);
    assert_eq!(
        page.eval("s.value + d.open + S.splice(0).join()"),
        "trueinput::false,search::false"
    );
    page.eval("s.value = 'x'");
    press(&page, NamedKey::Enter);
    assert_eq!(page.eval("S.splice(0).join()"), "search:x:false");
    page.eval("t.focus()");
    press(&page, NamedKey::Escape);
    assert_eq!(page.eval("t.value + d.open"), "abcfalse");
    page.close();
}

/// A key scrolls the nearest scroller around the focus that has room, by its
/// own page, else the document (GitHub's tabs lie in a scroller of their own).
#[test]
fn keys_scroll_what_has_room() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0;height:4000px}#c{height:100px;overflow:auto}#c>div{height:300px}#n{overflow-x:auto;overflow-y:hidden;height:40px}#h{overflow:hidden;height:50px}#h>div{height:90px}</style>
         <div id=c tabindex=0><div>x</div></div><nav id=n tabindex=0>nav</nav><div id=h tabindex=0><div>hid</div></div>",
    );
    let key = |key| {
        press(&page, key);
        page.eval("document.activeElement.scrollTop + ',' + scrollY + ',' + innerHeight")
    };
    let tall = "724";
    page.eval("c.focus({preventScroll: true})");
    for (k, want) in [
        (NamedKey::PageDown, "87,0"),
        (NamedKey::PageDown, "174,0"),
        (NamedKey::PageDown, "200,0"),
        (NamedKey::PageDown, "200,633"),
        (NamedKey::Home, "0,633"),
        (NamedKey::Home, "0,0"),
        (NamedKey::End, "200,0"),
        (NamedKey::End, "200,3276"),
    ] {
        assert_eq!(key(k), format!("{want},{tall}"), "{k:?}");
    }
    page.eval("scrollTo(0, 0); n.focus({preventScroll: true})");
    assert_eq!(key(NamedKey::PageDown), "0,633,724");
    page.eval("scrollTo(0, 0); h.focus({preventScroll: true})");
    assert_eq!(key(NamedKey::End), "0,3276,724");
    page.close();
}
