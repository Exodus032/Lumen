//! Newer CSS through the real pipeline: animated pseudo-elements, sizes
//! that go to `auto`, closing popovers, view transitions, scroll snapping,
//! the boxes of carousels, `<details>` and page-drawn selects. The expected
//! values are Chromium 159's.

mod support;

use lumen_common::Point;
use lumen_common::msg::{EngineCommand, InputEvent, Modifiers, MouseButton};
use support::Page;

const HEAD: &str = "<!doctype html><style>body { margin: 0; font: 16px/20px Arial }</style>\
<script>const $ = i => document.getElementById(i);\
const css = (i, p, ps) => getComputedStyle($(i), ps).getPropertyValue(p);\
const seek = t => { for (const a of document.getAnimations()) { a.pause(); a.currentTime = t; } };\
const frame = () => new Promise(r => requestAnimationFrame(() => r()));</script>";

fn open(body: &str) -> Page {
    Page::open(&format!("{HEAD}{body}"))
}

fn click(page: &Page, x: f32, y: f32) {
    let (pos, button) = (Point::new(x, y), MouseButton::Left);
    let modifiers = Modifiers::default();
    page.send(EngineCommand::Input(InputEvent::MouseMove { pos }));
    page.send(EngineCommand::Input(InputEvent::MouseDown {
        pos,
        button,
        modifiers,
    }));
    page.send(EngineCommand::Input(InputEvent::MouseUp {
        pos,
        button,
        modifiers,
    }));
}

fn wait_for(page: &Page, condition: &str) {
    page.run(&format!(
        "while (!({condition})) await new Promise(r => setTimeout(r, 10)); return ''"
    ));
}

#[test]
fn pseudo_elements_run_animations() {
    let page = open(
        "<style>@keyframes k { from { width: 10px } to { width: 110px } }
         #p::before { content: 'x'; display: block; animation: k 100s linear }</style><div id=p></div>",
    );
    let at = page.run("await frame(); const [a] = document.getAnimations(); seek(50000);
         return a.effect.pseudoElement + ' ' + a.animationName + ' ' + css('p', 'width', '::before');",
    );
    assert_eq!(at, "::before k 60px");
}

#[test]
fn heights_go_to_auto() {
    let page = open(
        "<style>#a { height: 0; overflow: hidden; interpolate-size: allow-keywords;
         transition: height 100s linear } #a.on { height: auto }</style>
         <div id=a><div style='height:80px'></div></div><div id=b>b</div>",
    );
    let at = page.run("css('a', 'height'); $('a').className = 'on'; css('a', 'height'); await frame(); seek(50000);
         const half = $('a').getBoundingClientRect().height + ' ' + $('b').getBoundingClientRect().y;
         for (const a of document.getAnimations()) a.finish(); await frame();
         return half + ' ' + css('a', 'height');",
    );
    assert_eq!(at, "40 40 80px");
}

#[test]
fn a_closing_popover_fades_in_the_top_layer() {
    let page = open(
        "<style>#p { opacity: 0; transition: opacity 100s linear, display 100s allow-discrete,
         overlay 100s allow-discrete } #p:popover-open { opacity: 1 }</style><div id=p popover>p</div>",
    );
    let at = page.run("const p = $('p'); p.showPopover(); await frame(); for (const a of document.getAnimations()) a.finish();
         await frame(); p.hidePopover(); await frame(); seek(50000);
         const now = [css('p', 'display'), css('p', 'overlay'), css('p', 'opacity'), p.matches(':popover-open')].join(' ');
         for (const a of document.getAnimations()) a.finish(); await frame(); await frame();
         return now + ' | ' + css('p', 'display') + ' ' + css('p', 'overlay');",
    );
    assert_eq!(at, "block auto 0.5 false | none none");
}

#[test]
fn view_transitions_morph_and_end() {
    let page = open(
        "<style>#x { width: 100px; height: 100px; background: red; view-transition-name: hero }
         #x.on { width: 200px; height: 50px; margin-left: 300px }
         ::view-transition-group(*) { animation-duration: 100s; animation-timing-function: linear }</style><div id=x></div>",
    );
    let at = page.run("const log = []; const t = document.startViewTransition(() => { log.push('callback'); $('x').className = 'on'; });
         t.updateCallbackDone.then(() => log.push('done')); t.ready.then(() => log.push('ready'));
         await t.ready; for (const a of document.getAnimations()) { a.pause(); a.currentTime = 50000; }
         const g = getComputedStyle(document.documentElement, '::view-transition-group(hero)');
         log.push(g.width, g.height, g.transform);
         t.skipTransition(); await t.finished; log.push(String(document.activeViewTransition));
         return log.join(' ');",
    );
    assert_eq!(
        at,
        "callback done ready 150px 75px matrix(1, 0, 0, 1, 150, 0) null"
    );
}

#[test]
fn scrolls_end_on_snap_positions() {
    let page = open(
        "<style>#s { width: 300px; height: 50px; overflow: auto; display: flex; scroll-snap-type: x mandatory }
         #s > div { flex: 0 0 200px; scroll-snap-align: start }</style>
         <div id=s><div>1</div><div>2</div><div>3</div><div>4</div></div>",
    );
    assert_eq!(
        page.eval("$('s').scrollLeft = 170; $('s').scrollLeft"),
        "200"
    );
    assert_eq!(
        page.eval("$('s').scrollLeft = 260; $('s').scrollLeft"),
        "200"
    );
}

const CAROUSEL: &str = "<style>
#s { width: 300px; height: 50px; overflow: auto; display: flex; scroll-marker-group: after }
#s > div { flex: 0 0 300px }
#s::scroll-button(right) { content: '>' } #s::scroll-marker-group { height: 20px }
#s > div::scroll-marker { content: 'm'; color: rgb(1, 1, 1) }
#s > div::scroll-marker:target-current { color: rgb(9, 9, 9) }</style>
<div id=s><div>1</div><div>2</div><div>3</div></div><div id=after>after</div>";

#[test]
fn carousels_have_buttons_and_markers() {
    let page = open(CAROUSEL);
    let marks =
        "[...$('s').children].map(c => getComputedStyle(c, '::scroll-marker').color).join('|')";
    assert_eq!(
        page.run(&format!("await frame(); await frame(); return {marks}")),
        "rgb(9, 9, 9)|rgb(1, 1, 1)|rgb(1, 1, 1)"
    );
    // The button is below the scroller, the markers below that.
    assert_eq!(page.eval("$('after').getBoundingClientRect().y"), "91");
    click(&page, 10.0, 60.0);
    wait_for(&page, "$('s').scrollLeft > 200");
    click(&page, 5.0, 80.0);
    wait_for(&page, "$('s').scrollLeft === 0");
}

#[test]
fn details_content_is_a_box() {
    let page = open(
        "<style>#d::details-content { padding-left: 30px }</style>
         <details id=d><summary>s</summary><div id=c>c</div></details><div id=after></div>",
    );
    let at = page.run("await frame(); const shut = $('after').getBoundingClientRect().y + css('d', 'content-visibility', '::details-content');
         $('d').open = true; return shut + ' ' + $('c').getBoundingClientRect().x + ' ' + $('after').getBoundingClientRect().y;",
    );
    assert_eq!(at, "20hidden 30 40");
}

#[test]
fn base_selects_are_drawn_from_boxes() {
    let page = open(
        "<style>#s, #s::picker(select) { appearance: base-select }</style><select id=s>
         <button><selectedcontent></selectedcontent></button><option>One<option selected>Two <b>b</b></select>
         <script>const log = []; $('s').onchange = () => log.push('change ' + $('s').value);</script>",
    );
    let shown = page.run("await frame(); await frame(); return $('s').querySelector('selectedcontent').innerHTML + ' ' + css('s', 'display') + ' ' + $('s').matches(':open')",
    );
    assert_eq!(shown, "Two <b>b</b> inline-flex false");
    click(&page, 15.0, 15.0);
    wait_for(&page, "$('s').matches(':open')");
    let first = "const r = $('s').options[0].getBoundingClientRect(); return r.x + ' ' + r.y + ' ' + r.height";
    let place = page.run(&format!("await frame(); {first}"));
    assert_eq!(place, "1 31 24");
    click(&page, 20.0, 40.0);
    wait_for(&page, "log.length === 1");
    assert_eq!(
        page.eval("log[0] + ' ' + $('s').matches(':open') + ' ' + $('s').querySelector('selectedcontent').innerHTML"),
        "change One false One"
    );
}

#[test]
fn animations_a_script_paused_stay_paused_through_style_changes() {
    let page = open(
        "<style>@keyframes k { to { transform: translateX(100px) } }
         #a { animation: k 100s linear } .on { color: red }</style><div id=a>a</div>",
    );
    let at = page.run(
        "const a = $('a').getAnimations()[0]; a.pause(); a.currentTime = 50000;
         $('a').className = 'on'; await frame(); await frame();
         const held = a.playState + ' ' + a.currentTime + ' ' + css('a', 'transform');
         $('a').style.animationPlayState = 'paused'; css('a', 'color');
         $('a').style.animationPlayState = 'running'; css('a', 'color');
         return held + ' ' + a.playState;",
    );
    assert_eq!(at, "paused 50000 matrix(1, 0, 0, 1, 50, 0) paused");
}

#[test]
fn file_buttons_take_author_styles() {
    let page = open(
        "<style>input { font: 16px/20px Arial; display: block }
         .b::file-selector-button { border: 0; padding: 10px 20px; margin-right: 30px }
         .n::file-selector-button { display: none }</style>
         <input type=file id=a><input type=file id=b class=b><input type=file id=c class=n>",
    );
    let height = |id: &str| page.eval(&format!("$('{id}').getBoundingClientRect().height"));
    assert_eq!(height("a"), "26");
    assert_eq!(height("b"), "40");
    assert_eq!(height("c"), "20");
    page.eval("$('a').className = 'b'");
    assert_eq!(height("a"), "40");
}

#[test]
fn snapping_tells_script() {
    let page = open(
        "<style>#s { width: 300px; height: 50px; overflow: auto; scroll-snap-type: y mandatory }
         #s > div { height: 50px; scroll-snap-align: start }</style>
         <div id=s><div id=a>1</div><div id=b>2</div></div><script>const log = [];</script>",
    );
    let seen = page.run(
        "await frame(); await frame();
         for (const t of ['scrollsnapchanging', 'scrollsnapchange']) $('s').addEventListener(t,
           e => log.push([t, e.snapTargetBlock.id, e.snapTargetInline, e.constructor.name].join(' ')));
         $('s').scrollTop = 40; for (let i = 0; i < 6; i++) await frame(); return log.join(', ');",
    );
    assert_eq!(
        seen,
        "scrollsnapchanging b  SnapEvent, scrollsnapchange b  SnapEvent"
    );
}

#[test]
fn styles_keep_only_what_works() {
    let page = open("<div id=a></div>");
    let kept = page.eval(
        "const s = $('a').style; s.setProperty('margin-trim', 'block'); s.setProperty('foo', '1');
         s.color = 'var(--x)'; s.setProperty('width', 'calc-size(auto, size)'); s.cssText",
    );
    assert_eq!(kept, "color: var(--x); width: calc-size(auto, size);");
}

#[test]
fn media_states_are_selectors() {
    let page = open("<video id=v muted></video><video id=w></video>");
    let m = "['v', 'w'].map(i => $(i).matches(':muted')).join()";
    assert_eq!(page.eval(m), "true,false");
    page.eval("$('v').muted = false; $('w').muted = true");
    assert_eq!(page.eval(m), "false,true");
    assert_eq!(
        page.eval("$('v').matches(':is(:seeking, :buffering, :stalled)')"),
        "false"
    );
}

#[test]
fn flex_bases_are_calculated() {
    let page = open(
        "<style>#f { display: flex; width: 900px } #f > div { flex: 0 0 calc-size(max-content, size + 20px); width: 5px }</style>
         <div id=f><div id=a><p style='width: 100px'></p></div></div>",
    );
    assert_eq!(page.eval("$('a').getBoundingClientRect().width"), "120");
}
