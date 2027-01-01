//! `focus()`, Tab, `scrollIntoView()` and `scrollIntoViewIfNeeded()` through
//! the real pipeline: which scroll containers move and where they end up.
//! The expected offsets are Chrome's for the same page and viewport.

mod support;

use support::Page;

/// A fixed dialog with a scroller, a scroller whose content escapes it, a
/// fixed box inside a transformed one, nested scrollers, a sticky header.
const PAGE: &str = r#"<!doctype html><style>
body{margin:0;height:4000px;position:relative}
button{position:absolute;left:10px;width:80px;height:30px;padding:0}
#fx{position:fixed;left:200px;top:50px;width:300px;height:300px}
#sc{position:absolute;inset:20px;overflow:auto}#sc>div{height:1200px;position:relative}
#st{position:sticky;top:0;height:50px}
#ns{position:absolute;left:600px;top:100px}#nsi{overflow:auto;width:200px;height:100px}#nsi>div{height:900px}
#tr{position:absolute;left:900px;top:2500px;width:200px;height:100px;transform:translateX(5px)}#tr button{position:fixed;top:20px}
#o1{position:absolute;left:600px;top:1500px;width:200px;height:200px;overflow:auto}#o1>div{height:1000px;position:relative}
#o2{position:absolute;top:600px;width:150px;height:150px;overflow:auto}#o2>div{height:700px;position:relative}
#tall{position:absolute;top:2000px;left:400px;height:900px;width:100px}
</style>
<div id=st><button id=sb style="top:10px"></button></div>
<button id=far style="top:2000px"></button><button id=part style="top:710px"></button><button id=near style="top:300px"></button>
<div id=fx><button id=fb style="top:0"></button><div id=sc><div><button id=s2 style="top:900px"></button></div></div><button id=below style="top:900px"></button></div>
<div id=ns><div id=nsi><div><button id=esc style="top:1600px"></button></div></div></div>
<div id=tr><button id=tb></button></div>
<div id=o1><div><div id=o2><div><button id=deep style="top:500px"></button></div></div></div></div>
<div id=tall tabindex=0></div>
<script>
const $ = i => document.getElementById(i);
const at = (id, y, f) => {
  document.activeElement.blur();
  scrollTo(0, y);
  for (const i of ['sc', 'nsi', 'o1', 'o2']) $(i).scrollTop = 0;
  f($(id));
  return [scrollY, ...['sc', 'nsi', 'o1', 'o2'].map(i => $(i).scrollTop)].map(Math.round).join();
};
</script>"#;

#[test]
fn only_containing_scrollers_move() {
    let page = Page::open(PAGE);
    // (element, document offset before, call, offsets after: document,
    // dialog scroller, escaped scroller, outer and inner nested scroller)
    let cases = [
        // Hidden: centered. Partly visible: the nearest edge.
        ("far", 0, "focus()", "1653,0,0,0,0"),
        ("far", 0, "focus({preventScroll: true})", "0,0,0,0,0"),
        ("near", 0, "focus()", "0,0,0,0,0"),
        ("part", 0, "focus()", "16,0,0,0,0"),
        ("near", 312, "focus()", "300,0,0,0,0"),
        // Stuck where it is visible.
        ("sb", 1000, "focus()", "1000,0,0,0,0"),
        ("sb", 1000, "scrollIntoView()", "1010,0,0,0,0"),
        // In a fixed box only the scrollers inside it move.
        ("fb", 1000, "focus()", "1000,0,0,0,0"),
        ("s2", 1000, "focus()", "1000,785,0,0,0"),
        ("below", 1000, "focus()", "1000,0,0,0,0"),
        ("s2", 1000, "scrollIntoView()", "1000,900,0,0,0"),
        (
            "s2",
            1000,
            "scrollIntoView({block: 'nearest'})",
            "1000,670,0,0,0",
        ),
        ("fb", 1000, "scrollIntoView()", "1000,0,0,0,0"),
        // Not a scroller below the containing block.
        ("esc", 0, "focus()", "1353,0,0,0,0"),
        ("esc", 0, "scrollIntoView()", "1700,0,0,0,0"),
        // `fixed` inside a transformed box scrolls with it.
        ("tb", 0, "focus()", "2173,0,0,0,0"),
        ("tb", 0, "scrollIntoView()", "2520,0,0,0,0"),
        // Every scroller aligns what the inner ones left visible.
        ("deep", 0, "focus()", "1238,0,0,575,440"),
        ("deep", 0, "scrollIntoView()", "1500,0,0,600,500"),
        ("deep", 0, "scrollIntoView(false)", "976,0,0,550,380"),
        ("far", 0, "scrollIntoViewIfNeeded()", "1653,0,0,0,0"),
        ("near", 0, "scrollIntoViewIfNeeded()", "0,0,0,0,0"),
        ("far", 0, "scrollIntoViewIfNeeded(false)", "1306,0,0,0,0"),
        // Taller than the viewport.
        ("tall", 0, "focus()", "2088,0,0,0,0"),
        ("tall", 1400, "focus()", "2000,0,0,0,0"),
        ("tall", 2100, "focus()", "2100,0,0,0,0"),
        ("tall", 2500, "focus()", "2176,0,0,0,0"),
        (
            "tall",
            3200,
            "scrollIntoView({block: 'nearest'})",
            "2176,0,0,0,0",
        ),
    ];
    for (id, y, call, want) in cases {
        let got = page.eval(&format!("at('{id}', {y}, e => e.{call})"));
        assert_eq!(got, want, "{id}.{call} from {y}");
    }
    page.close();
}

/// A textarea is a scroller: fields that grow with their text ask for its
/// `scrollHeight` (Chromium's numbers).
#[test]
fn textareas_scroll_their_text() {
    use lumen_common::msg::{EngineCommand, InputEvent};
    let page = Page::open(
        "<!doctype html><style>body{margin:0;height:3000px}textarea{display:block;box-sizing:border-box;width:200px;padding:5px;border:1px solid;font:10px/20px sans-serif;resize:none;scrollbar-width:none}</style>
         <textarea id=a rows=2></textarea><textarea id=b rows=2 style='overflow:hidden' placeholder='1&#10;2&#10;3'></textarea>
         <script>const a = document.getElementById('a'), b = document.getElementById('b');
         const at = e => [e.scrollHeight, e.clientHeight, e.scrollTop].join(' ');
         let events = 0;
         a.onscroll = () => events++;</script>",
    );
    for (run, want) in [
        ("at(a)", "50 50 0"),
        ("at(b)", "70 50 0"),
        ("a.value = '1\\n2\\n3\\n4'; at(a)", "90 50 0"),
        ("a.value += '\\n'; at(a)", "110 50 0"),
        ("a.scrollTop = 33; at(a)", "110 50 33"),
        ("a.scrollTop = 999; at(a)", "110 50 60"),
        ("a.focus(); a.scrollTop = 30; at(a)", "110 50 30"),
        (
            "a.style.height = 'auto'; a.style.height = a.scrollHeight + 2 + 'px'; at(a)",
            "110 110 0",
        ),
        ("a.value = 'x'; at(a)", "110 110 0"),
        ("a.style.height = 'auto'; at(a)", "50 50 0"),
        (
            "b.value = '1\\n2\\n3\\n4\\n5'; b.scrollTop = 20; at(b)",
            "110 50 20",
        ),
    ] {
        assert_eq!(page.eval(run), want, "{run}");
    }
    assert_ne!(page.eval("events + ''"), "0");
    let wheel = |y: f32, dy: f32| {
        let pos = lumen_common::Point::new(50.0, y);
        page.send(EngineCommand::Input(InputEvent::Wheel { pos, dx: 0.0, dy }));
    };
    // The wheel moves it, past its end the page; not one that hides the rest.
    page.eval("a.blur(); a.value = '1\\n2\\n3\\n4\\n5'; 0");
    wheel(20.0, 40.0);
    assert_eq!(page.eval("at(a) + ' ' + scrollY"), "110 50 40 0");
    wheel(20.0, 40.0);
    wheel(20.0, 40.0);
    assert_eq!(page.eval("at(a) + ' ' + scrollY"), "110 50 60 40");
    page.eval("scrollTo(0, 0); 0");
    wheel(80.0, 30.0);
    assert_eq!(page.eval("at(b) + ' ' + scrollY"), "110 50 20 30");
    page.close();
}

/// Script sees its own scroll in the same task, also where boxes hold still.
#[test]
fn rects_follow_a_script_scroll_at_once() {
    let page = Page::open(PAGE);
    let tops = "scrollTo(0, 1500); \
                ['fx', 'st', 'near'].map(i => $(i).getBoundingClientRect().top).join() + ' ' + \
                document.elementFromPoint(20, 20).id";
    assert_eq!(page.eval(tops), "50,0,-1200 sb");
    page.close();
}

#[test]
fn tab_in_a_fixed_dialog_leaves_the_page_where_it_is() {
    let page = Page::open(
        "<!doctype html><body style=margin:0><div style=height:3000px></div>\
         <div style=position:fixed;top:100px;left:100px;width:300px;height:200px>\
         <button id=b1>1</button><button id=b2>2</button></div>\
         <div style=height:3000px><button id=after>3</button></div>",
    );
    page.eval("scrollTo(0, 900); document.getElementById('b1').focus()");
    assert_eq!(page.tab(false), "900 b2");
    assert_eq!(page.tab(true), "900 b1");
    page.tab(false);
    let after = page.tab(false);
    assert!(
        after.ends_with(" after") && !after.starts_with("900 "),
        "{after}"
    );
    page.close();
}

/// What script can focus: rendered, visible elements of a focusable kind
/// that are not inert, a host's delegate; the expectations are Chrome's.
#[test]
fn focus_needs_a_rendered_visible_element() {
    let page = Page::open(
        "<!doctype html><button id=plain>x</button>\
         <div style=visibility:hidden><button id=hidden>x</button>\
         <button id=visible style=visibility:visible>x</button></div>\
         <div style=display:none><button id=none>x</button></div>\
         <div id=contents style=display:contents tabindex=0>x</div>\
         <div inert><button id=inert>x</button></div><canvas><button id=canvas>x</button></canvas>\
         <details><summary id=first>s</summary><summary id=second>s</summary></details>\
         <div id=word tabindex=x>x</div><div id=one tabindex=1a>x</div>\
         <div id=plaintext contenteditable=false>x</div><input id=secret type=hidden>\
         <button id=off disabled tabindex=0>x</button><div id=host></div>",
    );
    page.eval(
        "host.attachShadow({ mode: 'open', delegatesFocus: true }).innerHTML = '<p><button>x</button>'; \
         window.focused = () => [...document.querySelectorAll('[id]')].filter(e => { \
         document.activeElement.blur(); e.focus(); return document.activeElement === e; }) \
         .map(e => e.id).join(); 0",
    );
    assert_eq!(
        page.eval("focused()"),
        "plain,visible,canvas,first,one,host"
    );
    // The page behind an inert element takes the click.
    let hit = "(() => { const r = document.getElementById('inert').getBoundingClientRect(); \
               return document.elementFromPoint(r.x + 5, r.y + 5).tagName; })()";
    assert_eq!(page.eval(hit), "BODY");
    page.eval("document.querySelector('[inert]').inert = false");
    assert_eq!(page.eval(hit), "BUTTON");
    page.eval("document.getElementById('inert').focus()");
    assert_eq!(page.eval("document.activeElement.id"), "inert");
}

/// `visibility` transitions keep a closing element shown and an opening one
/// hidden until the first frame (focus traps skip it, as in Chrome).
#[test]
fn visibility_transitions_change_at_their_ends() {
    let page = Page::open(
        "<!doctype html><style>button{visibility:hidden;transition:visibility 0s .2s}\
         #b{transition:visibility .2s}.on{visibility:visible!important}</style>\
         <button id=a class=on>x</button><button id=b>x</button>",
    );
    let seen = "getComputedStyle(a).visibility + ' ' + getComputedStyle(b).visibility";
    page.eval(
        "window.ends = []; addEventListener('transitionend', e => ends.push(e.target.id)); \
         window.a = document.getElementById('a'); window.b = document.getElementById('b'); 0",
    );
    assert_eq!(page.eval(seen), "visible hidden");
    page.eval("a.className = ''; b.className = 'on'; b.focus(); 0");
    assert_eq!(page.eval("document.activeElement.tagName"), "BODY");
    for _ in 0..200 {
        if page.eval("ends.length") == "2" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(page.eval("ends.length"), "2");
    assert_eq!(page.eval(seen), "hidden visible");
}

/// A wheel over a frame scrolls the frame, at its end the page around it;
/// `overscroll-behavior` keeps it in. (A `srcdoc` document is in no quirks
/// mode: the margins of its text count.)
#[test]
fn wheels_leave_frames_at_their_end() {
    use lumen_common::Point;
    use lumen_common::msg::{EngineCommand, InputEvent};

    let page = Page::open(
        r#"<!doctype html><style>body{margin:0;height:4000px}iframe{position:absolute;top:0;border:0;width:200px;height:200px}</style>
<iframe srcdoc="<p style='height:400px'>"></iframe>
<iframe style="left:300px" srcdoc="<style>html{overscroll-behavior:contain}</style><p>short"></iframe>
<script>
const scrolled = async (own, top) => {
  while (frames[0].scrollY !== own || scrollY !== top) await new Promise(r => setTimeout(r, 5));
  return [frames[0].scrollY, scrollY].join();
};
</script>"#,
    );
    let ready = "while (frames.length < 2 || [frames[0], frames[1]].some(f => !f.document.querySelector('p'))) await new Promise(r => setTimeout(r, 5)); return 'ready'";
    assert_eq!(page.run(ready), "ready");
    let wheel = |x: f32| {
        page.send(EngineCommand::Input(InputEvent::Wheel {
            pos: Point::new(x, 100.0),
            dx: 0.0,
            dy: 300.0,
        }));
    };
    wheel(100.0);
    assert_eq!(page.run("return scrolled(232, 0)"), "232,0");
    wheel(400.0);
    wheel(100.0);
    assert_eq!(page.run("return scrolled(232, 300)"), "232,300");
    page.close();
}

/// Keys a frame has no room for are the page's around it, but for Space.
#[test]
fn space_stays_in_the_frame() {
    use lumen_common::msg::{
        EngineCommand, EngineEvent, InputEvent, Key, KeyEvent, Modifiers, NamedKey,
    };

    let page = Page::open(
        "<!doctype html><body style='height:4000px'><iframe srcdoc='<p>short'></iframe>",
    );
    let ready = "while (!frames[0].document.querySelector('p')) await new Promise(r => setTimeout(r, 5)); frames[0].focus(); return document.activeElement.localName";
    assert_eq!(page.run(ready), "iframe");
    for key in [Key::Character(' '), Key::Named(NamedKey::ArrowDown)] {
        page.send(EngineCommand::Input(InputEvent::KeyDown(KeyEvent {
            key,
            modifiers: Modifiers::default(),
            repeat: false,
        })));
    }
    let passed = page.until(|e| matches!(e, EngineEvent::KeyUnhandled(_)));
    assert!(
        matches!(&passed, EngineEvent::KeyUnhandled(k) if k.key == Key::Named(NamedKey::ArrowDown)),
        "{passed:?}"
    );
    page.close();
}

/// Script that focuses a frame's window or something in it focuses the
/// frame; what has the focus outside takes it from what is in the frame.
#[test]
fn focus_goes_into_frames_and_out_again() {
    let page =
        Page::open("<!doctype html><body><input id=i><iframe id=f srcdoc='<input id=j>'></iframe>");
    page.send(lumen_common::msg::EngineCommand::SetFocus(true));
    let got = page.run(
        "while (!frames[0].document.getElementById('j')) await new Promise(r => setTimeout(r, 5));
         const inner = frames[0].document, at = () => [document.activeElement.id, inner.activeElement.id, inner.hasFocus()].join();
         const out = []; i.focus(); frames[0].focus(); out.push(at());
         inner.getElementById('j').focus(); out.push(at());
         i.focus(); while (inner.activeElement.id) await new Promise(r => setTimeout(r, 5)); out.push(at());
         return out.join(' ');",
    );
    assert_eq!(got, "f,,true f,j,true i,,false");
    page.close();
}

/// A frame of another origin that nobody sees and that takes the focus back
/// whenever it loses it (react-focus-lock in a login frame of espn.com) does
/// not fight for it for ever. What has it afterwards is as in Chromium.
#[test]
fn unseen_frames_do_not_fight_for_the_focus() {
    for (style, active) in [("display:none", "BODY"), ("visibility:hidden", "IFRAME")] {
        let page = Page::open(&format!(
            "<!doctype html><body><iframe style='{style}' sandbox=allow-scripts srcdoc=\"<input id=j><script>
               let blurs = 0; addEventListener('blur', () => {{ blurs++; setTimeout(() => j.focus()) }});
               onmessage = () => {{ j.focus(); setTimeout(() => parent.postMessage(blurs, '*'), 600) }};
               parent.postMessage('ready', '*');</script>\"></iframe>"
        ));
        page.send(lumen_common::msg::EngineCommand::SetFocus(true));
        let got = page.run(
            "const said = () => new Promise(r => onmessage = e => r(e.data));
             const t = setInterval(() => frames[0].postMessage('go', '*'), 50);
             let blurs = await said(); clearInterval(t);
             if (blurs === 'ready') { frames[0].postMessage('go', '*'); blurs = await said(); }
             return blurs + document.activeElement.tagName;",
        );
        assert_eq!(got, format!("0{active}"), "{style}");
        page.close();
    }
}

/// Where the focus goes when a dialog opens: its first element that takes
/// focus from a click, else itself, shown as a popover as well.
#[test]
fn dialogs_focus_what_a_click_could() {
    let page = Page::open(
        "<!doctype html><style>.s{overflow:auto;height:30px}.s p{height:200px}</style><button id=o>o</button>
         <dialog id=a><p id=x tabindex=-1>t</p><button>b</button></dialog>
         <dialog id=b><div id=y class=s><p>t</p></div><button>b</button></dialog>
         <dialog id=c><p>t</p></dialog><dialog id=d popover><p>t</p></dialog><dialog id=e style='display:block'>t</dialog>",
    );
    let got = page.run(
        "const out = [], now = () => out.push(document.activeElement.id);
         for (const d of [a, b, c]) { o.focus(); d.showModal(); now(); d.close(); now(); }
         d.showPopover(); now(); d.hidePopover(); e.focus(); now(); return out.join();",
    );
    assert_eq!(got, "x,o,y,o,c,o,d,e");
    page.close();
}

/// Links around blocks (the cards of news sites) have no line of their own.
#[test]
fn links_around_blocks_scroll_into_view() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0}.s{height:1500px}</style><div class=s></div>\
         <div id=box style=height:100px;overflow:auto><div style=height:400px></div><a id=a href=#><span><div style=height:20px>b</div></span></a><div style=height:400px></div></div>\
         <a id=c href=#><div style=height:20px>c</div></a><div class=s></div>",
    );
    for (id, call, want) in [
        ("a", "scrollIntoView()", "1500,400"),
        ("a", "scrollIntoView({block: 'nearest'})", "876,320"),
        ("c", "scrollIntoView()", "1600,0"),
    ] {
        let got = page.eval(&format!(
            "scrollTo(0, 0); box.scrollTop = 0; {id}.{call}; scrollY + ',' + box.scrollTop"
        ));
        assert_eq!(got, want, "{id}.{call}");
    }
    assert_eq!(
        page.eval("scrollTo(0, 0); c.focus(); String(scrollY > 1000 && scrollY < 1500)"),
        "true"
    );
    page.close();
}

/// What loads above the visible part does not push it away.
#[test]
fn the_page_scrolls_along_with_what_grows_above() {
    let page = Page::open(
        r#"<!doctype html><style>body{margin:0}p{height:100px;margin:0}#top{height:50px}.none{overflow-anchor:none}#w{padding-top:10px}</style><div id=w><div id=top></div><main id=m></main></div>
<script>for(let i=0;i<60;i++)m.append(Object.assign(document.createElement('p'),{textContent:i}));
const frame=()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>setTimeout(r,20))));
const at=async(y,f)=>{w.style.cssText='';m.className='';top_.style.height='50px';m.firstChild.style.height='100px';scrollTo(0,0);await frame();scrollTo(0,y);await frame();await frame();const h=[];const l=()=>h.push('s');addEventListener('scroll',l);f();const now=scrollY;await frame();await frame();removeEventListener('scroll',l);return [now,scrollY,...h].join()};const top_=document.getElementById('top');
window.all=async()=>{const o=[];o.push(await at(1000,()=>top_.style.height='350px'),await at(1000,()=>top_.style.height='0px'),await at(1000,()=>m.children[2].style.height='400px'),await at(0,()=>top_.style.height='350px'),
await at(1000,()=>m.children[20].style.height='400px'),await at(1000,()=>{top_.style.height='350px';scrollBy(0,300)}),await at(1000,()=>{w.style.paddingTop='200px'}),await at(1000,()=>{top_.style.position='absolute'}));
document.documentElement.className='none';o.push(await at(1000,()=>top_.style.height='350px'));document.documentElement.className='';
o.push(await at(99999,()=>top_.style.height='350px'),await at(1000,()=>m.children[9].remove()),await at(1000,()=>{const e=m.children[10];e.remove()}));return o.join(' ')}</script>"#,
    );
    let got = page.run("return await all();");
    assert_eq!(
        got,
        "1300,1300,s 950,950,s 1300,1300,s 0,0 1000,1000 1600,1600,s 1000,1000 1000,1000 1000,1000 5886,5886 1000,1000 1000,1000"
    );
    page.close();
}
