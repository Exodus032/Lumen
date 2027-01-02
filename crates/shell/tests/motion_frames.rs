//! CSS animations take frames only while they can show; what script reads,
//! events and final styles do not depend on that.
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId};
use lumen_common::{EngineServices, Point, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

type Events = Receiver<(TabId, EngineEvent)>;

fn open(body: &str) -> (Sender<EngineCommand>, Events) {
    let services = EngineServices {
        fetcher: Arc::new(lumen_net::NetFetcher::new()),
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
        script: Some(Arc::new(lumen_script::ScriptEngine::new())),
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(lumen_paint::PaintCanvas::new()),
        visited: Arc::new(Never),
        prefs: Arc::default(),
    };
    let (tx_sink, rx) = std::sync::mpsc::channel();
    let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen")).spawn(
        TabId(1),
        Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
    );
    tx.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 1.0,
    })
    .unwrap();
    let html = format!(
        "<!doctype html><style>@keyframes fade{{to{{opacity:0}}}}@keyframes move{{to{{transform:translateX(100px)}}}}\
         @keyframes turn{{to{{transform:rotate(360deg)}}}}@keyframes grow{{to{{height:80px}}}}\
         #x{{width:50px;height:50px;background:red}}</style>{body}"
    );
    let encoded: String = html
        .bytes()
        .map(|b| match b {
            b'#' | b'%' | b'\n' | b' ' => format!("%{b:02X}"),
            b => char::from(b).to_string(),
        })
        .collect();
    tx.send(EngineCommand::Navigate {
        url: Url::parse(&format!("data:text/html,{encoded}")).unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    })
    .unwrap();
    // The load's own frames.
    std::thread::sleep(Duration::from_millis(900));
    rx.try_iter().for_each(drop);
    (tx, rx)
}

/// Whether frames keep coming.
fn moving(rx: &Events) -> bool {
    rx.try_iter().for_each(drop);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut frames = 0;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Ok((_, EngineEvent::FrameReady(_))) = rx.recv_timeout(left) {
            frames += 1;
            if frames == 6 {
                return true;
            }
        }
    }
    false
}

/// Whether the frames stop (a busy machine may still paint the last change).
fn still(rx: &Events) -> bool {
    (0..10).any(|_| {
        rx.try_iter().for_each(drop);
        std::thread::sleep(Duration::from_millis(400));
        !rx.try_iter()
            .any(|(_, e)| matches!(e, EngineEvent::FrameReady(_)))
    })
}

fn title(rx: &Events, prefix: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Ok((_, EngineEvent::TitleChanged(t))) = rx.recv_timeout(left)
            && t.starts_with(prefix)
        {
            return t;
        }
    }
    panic!("no title {prefix}");
}

fn scroll_to(tx: &Sender<EngineCommand>, y: f32) {
    tx.send(EngineCommand::ScrollPosition(Point::new(0.0, y)))
        .unwrap();
}

#[test]
fn only_animations_that_can_show_take_frames() {
    let animated = |animation: &str, wrap: &str| {
        format!(
            "<div style='{wrap}'><div id=x style='animation:{animation} 1s infinite'></div></div>"
        )
    };
    for name in ["fade", "move", "turn"] {
        let (tx, rx) = open(&animated(name, ""));
        assert!(moving(&rx), "{name}: visible");
        tx.send(EngineCommand::SetVisible(false)).unwrap();
        assert!(still(&rx), "{name}: hidden tab");
        tx.send(EngineCommand::SetVisible(true)).unwrap();
        assert!(moving(&rx), "{name}: shown again");
        let _ = tx.send(EngineCommand::Shutdown);

        let (tx, rx) = open(&animated(name, "padding:3000px 0"));
        assert!(still(&rx), "{name}: far below");
        scroll_to(&tx, 2700.0);
        assert!(moving(&rx), "{name}: scrolled into view");
        scroll_to(&tx, 0.0);
        assert!(still(&rx), "{name}: scrolled away");
        let _ = tx.send(EngineCommand::Shutdown);

        for wrap in ["visibility:hidden", "opacity:0"] {
            let (tx, rx) = open(&animated(name, wrap));
            assert!(still(&rx), "{name}: {wrap}");
            let _ = tx.send(EngineCommand::Shutdown);
        }
    }
    // Content of an inline image shows with the image.
    let image = |wrap: &str| {
        format!(
            "<div style='{wrap}'><svg width=50 height=50 viewBox='0 0 50 50'>\
             <circle cx=25 cy=25 r=20 style='animation:fade 1s infinite'/></svg></div>"
        )
    };
    let (tx, rx) = open(&image(""));
    assert!(moving(&rx), "svg content");
    let _ = tx.send(EngineCommand::Shutdown);
    let (tx, rx) = open(&image("padding:3000px 0"));
    assert!(still(&rx), "svg content far below");
    let _ = tx.send(EngineCommand::Shutdown);
    // Layout may move anything, and a transform may bring its element in.
    let (tx, rx) = open(&animated("grow", "padding:3000px 0"));
    assert!(moving(&rx), "height");
    let _ = tx.send(EngineCommand::Shutdown);
    let (tx, rx) = open(
        "<style>@keyframes come{from{transform:translateY(-3000px)}to{transform:none}}</style>\
         <div style='padding:3000px 0'><div id=x style='animation:come 1s infinite'></div></div>",
    );
    assert!(moving(&rx), "flies through the viewport");
    let _ = tx.send(EngineCommand::Shutdown);
}

#[test]
fn unseen_animations_read_and_finish_exactly() {
    let (tx, rx) = open(
        r#"<div style="padding:3000px 0"><div id=x style="animation:move 2s linear both"></div></div><script>
const x = document.getElementById('x'), log = [];
let start, lag;
x.addEventListener('animationstart', () => { start = performance.now(); });
x.addEventListener('animationend', e => {
  const at = Math.abs(performance.now() - start - 2000) < 500;
  document.title = ['done', e.animationName, at, getComputedStyle(x).transform, x.getBoundingClientRect().x, log.join()].join(' ');
});
const probe = () => {
  // The event may come a little after the start: compare the progress.
  const read = new DOMMatrix(getComputedStyle(x).transform).e, now = performance.now() / 2000 * 100, box = x.getBoundingClientRect().x - 8;
  if (read > 90) return;
  if (lag === undefined) lag = now - read;
  if (Math.abs(now - lag - read) > 3 || Math.abs(box - read) > 3) log.push(now - lag + ':' + read + ':' + box);
  setTimeout(probe, 100);
};
setTimeout(probe, 300);
</script>"#,
    );
    let t = title(&rx, "done");
    assert_eq!(t, "done move true matrix(1, 0, 0, 1, 100, 0) 108");
    let _ = tx.send(EngineCommand::Shutdown);
}

/// Chrome's timeline moves on with frames: a transition shows its old value
/// to the script that starts it, wherever its element is, and runs on time.
#[test]
fn unseen_transitions_start_from_the_old_value() {
    for wrap in ["", "padding:3000px 0"] {
        let (tx, rx) = open(&format!(
            r#"<div style="{wrap}"><div id=x style="transition:opacity 1.5s linear"></div></div><script>
const x = document.getElementById('x'), op = () => +getComputedStyle(x).opacity;
setTimeout(() => {{
  op();
  const start = performance.now();
  x.style.opacity = 0;
  const first = [op(), op()];
  // Longer than a tick, without a frame in between.
  while (performance.now() - start < 40);
  first.push(op());
  let middle, late;
  setTimeout(() => {{ middle = Math.abs(1 - (performance.now() - start) / 1500 - op()) < .1; }}, 500);
  setTimeout(() => {{ late = Math.abs(1 - (performance.now() - start) / 1500 - op()) < .1; }}, 1000);
  // The final style, although no frame has come since the end.
  x.addEventListener('transitionend', () => {{ document.title = ['done', first, middle, late, op()].join(' '); }});
}}, 300);
</script>"#
        ));
        assert_eq!(title(&rx, "done"), "done 1,1,1 true true 0", "{wrap}");
        let _ = tx.send(EngineCommand::Shutdown);
    }
}

/// The listener of an end event reads the final style, frame or not.
#[test]
fn end_events_see_the_final_style() {
    let (tx, rx) = open(
        r#"<div id=x></div><script>
const x = document.getElementById('x'), log = [];
let left = 40;
const turn = () => {
  x.style.transition = 'none'; x.style.opacity = 1; getComputedStyle(x).opacity;
  x.style.transition = 'opacity ' + (60 + left) + 'ms linear'; x.style.opacity = 0;
};
x.addEventListener('transitionend', () => {
  log.push(getComputedStyle(x).opacity);
  if (--left) setTimeout(turn, 0);
  else document.title = 'done ' + [...new Set(log)] + ' ' + log.length;
});
setTimeout(turn, 300);
</script>"#,
    );
    assert_eq!(title(&rx, "done"), "done 0 40");
    let _ = tx.send(EngineCommand::Shutdown);
}

/// SVG animations (SMIL): also without a script in the page, in sight only,
/// and until they are over.
#[test]
fn svg_animations_take_frames_in_sight() {
    let turning = "<animateTransform attributeName=transform type=rotate from=0 to=360 dur=1s repeatCount=indefinite />";
    let svg = |inner: &str| {
        format!(
            "<svg width=100 height=100><rect width=50 height=50 id=r>{inner}</rect></svg>\
             <div style='height:3000px'></div>"
        )
    };
    let (tx, rx) = open(&svg(turning));
    assert!(moving(&rx));
    tx.send(EngineCommand::ScrollPosition(Point::new(0.0, 2000.0)))
        .unwrap();
    assert!(still(&rx));
    tx.send(EngineCommand::ScrollPosition(Point::ZERO)).unwrap();
    assert!(moving(&rx));

    // Over: nothing goes on.
    let (_tx, rx) = open(&svg(
        "<animate attributeName=x to=40 dur=.3s fill=freeze />",
    ));
    assert!(still(&rx));
    // Hidden: neither.
    let (_tx, rx) = open(&format!("<div style='display:none'>{}</div>", svg(turning)));
    assert!(still(&rx));
}

/// What moves inside a box that clips it shows there only: snow over a banner
/// that is scrolled away, however far it falls.
#[test]
fn clipped_animations_take_frames_where_they_show() {
    let snow = |clip: &str| {
        format!(
            "<style>@keyframes fall{{to{{transform:translateY(3000px)}}}}</style>\
             <div style='position:relative;height:300px;{clip}'>\
             <div style='position:absolute;inset:0'>\
             <div id=x style='position:absolute;animation:fall 20s linear infinite'></div></div></div>\
             <div style='height:4000px'></div>"
        )
    };
    for clip in ["overflow:hidden", "contain:paint"] {
        let (tx, rx) = open(&snow(clip));
        assert!(moving(&rx), "{clip}: in view");
        scroll_to(&tx, 1500.0);
        assert!(still(&rx), "{clip}: scrolled away");
        scroll_to(&tx, 0.0);
        assert!(moving(&rx), "{clip}: back again");
        let _ = tx.send(EngineCommand::Shutdown);
    }
    // Without a clip, or past one that is not around its containing block, it
    // falls into view.
    for clip in ["", "position:static;overflow:hidden"] {
        let (tx, rx) = open(&snow(clip));
        scroll_to(&tx, 1500.0);
        assert!(moving(&rx), "{clip}: falls through the view");
        let _ = tx.send(EngineCommand::Shutdown);
    }
}

/// A canvas whose script draws the same picture again and again is at rest.
#[test]
fn a_canvas_with_the_same_picture_takes_no_frames() {
    for (color, moves) in [("red", false), ("`rgb(${n%200},0,0)`", true)] {
        let color = color.replace("red", "'red'");
        let (tx, rx) = open(&format!(
            "<canvas id=x></canvas><script>let n=0;const c=x.getContext('2d');\
             (function f(){{n++;c.clearRect(0,0,300,150);c.fillStyle={color};\
             c.fillRect(9,9,90,90);requestAnimationFrame(f)}})()</script>"
        ));
        match moves {
            true => assert!(moving(&rx), "{color}"),
            false => assert!(still(&rx), "{color}"),
        }
        let _ = tx.send(EngineCommand::Shutdown);
    }
}

/// What script changes in every frame far outside of the view is painted
/// twice a second, and at once when it comes into view.
#[test]
fn changes_that_nobody_sees_are_painted_together() {
    for change in [
        "style.opacity=n%2?'.5':'.6'",
        "style.transform=`translateX(${n%90}px)`",
        "title;c.fillRect(0,0,n%90,9)",
    ] {
        let (tx, rx) = open(&format!(
            "<div style='height:3000px'></div><canvas id=x></canvas><div style='height:3000px'></div>\
             <script>let n=0;const c=x.getContext('2d');(function f(){{n++;x.{change};requestAnimationFrame(f)}})()</script>"
        ));
        let frames = |from: Duration| {
            rx.try_iter().for_each(drop);
            std::thread::sleep(from);
            let frame = |(_, e): &(TabId, EngineEvent)| matches!(e, EngineEvent::FrameReady(_));
            rx.try_iter().filter(frame).count()
        };
        let far = frames(Duration::from_secs(2));
        assert!((1..=6).contains(&far), "{change}: {far} frames out of view");
        scroll_to(&tx, 2900.0);
        assert!(moving(&rx), "{change}: in view");
        scroll_to(&tx, 0.0);
        std::thread::sleep(Duration::from_millis(600));
        let far = frames(Duration::from_secs(2));
        assert!((1..=6).contains(&far), "{change}: {far} frames out again");
    }
}
