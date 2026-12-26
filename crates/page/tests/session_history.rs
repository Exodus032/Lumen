//! Fragment navigations and same-document traversals, with the real script
//! engine: the order of `popstate`, focus moves, scrolling and `hashchange`
//! is Chrome's (recorded there with the same steps on a page of the same
//! shape); each expected line is an event with what the page sees during it:
//! the scroll offset, the fragment, `history.state` and the focused element.

mod common;

use std::sync::Arc;

use common::script::{click, key, page};
use common::*;
use lumen_common::dom::Document;
use lumen_common::fakes::MapFetcher;
use lumen_common::msg::{
    Disposition, EngineCommand, EngineEvent, InputEvent, Key, LoadKind, NamedKey, NavEntry,
    NavList, SessionEntry,
};
use lumen_common::{Point, Url};

const RECORDER: &str = r#"
var log = [];
const frag = u => u.includes('#') ? u.slice(u.indexOf('#')) : '-';
const at = () => ` y=${scrollY} ${frag(location.href)} ${JSON.stringify(history.state)} ${document.activeElement.id || '-'}`;
for (const t of ['popstate', 'hashchange', 'focusin', 'focusout'])
  addEventListener(t, e => log.push(t + (t === 'popstate' ? JSON.stringify(e.state) : t === 'hashchange' ? frag(e.oldURL) + '>' + frag(e.newURL) : ':' + e.target.id) + at()));
"#;

/// Links `l1`…, then the sections `a`, `b` and (focusable) `c`, 800 px
/// apart (the fake layout stacks 20 px rows; the viewport is 600 px high).
fn document() -> Document {
    page(|b| {
        let mut b = b
            .open("script", &[])
            .text(RECORDER)
            .close()
            .open("a", &[("id", "l1"), ("href", "#b")])
            .close()
            .open("a", &[("id", "l2"), ("href", "#c")])
            .close()
            .open("a", &[("id", "l3"), ("href", "#none")])
            .close()
            .open("a", &[("id", "l4"), ("href", "#top")])
            .close();
        for name in ["a", "b", "c"] {
            let focusable: &[(&str, &str)] = &[("id", name), ("tabindex", "-1")];
            b = b
                .open("section", &focusable[..1 + usize::from(name == "c")])
                .close()
                .open("a", &[("id", &format!("in-{name}")), ("href", "/x")])
                .close();
            for _ in 0..38 {
                b = b.open("p", &[]).close();
            }
        }
        b
    })
}

/// The engine plus the part of the shell that keeps the entry list.
struct Tab {
    h: Harness,
    doc: Document,
    entries: Vec<(Url, SessionEntry)>,
    /// The same for the Navigation API.
    navs: Vec<NavEntry>,
    index: usize,
    scroll: Point,
}

impl Tab {
    fn load(url: &str) -> Tab {
        let doc = document();
        let fetcher = MapFetcher::new().with(HOME, "text/html", "<html>").with(
            "https://example.com/other",
            "text/html",
            "<html>",
        );
        let mut other = document();
        other.url = url_of("https://example.com/other");
        let h = Harness::with_script(
            Arc::new(fetcher),
            vec![doc.clone(), other],
            Some(Arc::new(lumen_script::ScriptEngine::new())),
        );
        let mut tab = Tab {
            h,
            doc,
            entries: Vec::new(),
            navs: Vec::new(),
            index: 0,
            scroll: Point::ZERO,
        };
        tab.open(url, 1);
        tab
    }

    /// A new document as a new entry.
    fn open(&mut self, url: &str, document: u64) {
        self.entries.truncate(self.index + 1);
        self.index = self.entries.len();
        let entry = SessionEntry {
            document,
            index: self.index as u32,
            length: self.index as u32 + 1,
            ..SessionEntry::default()
        };
        self.entries.push((url_of(url), entry));
        self.navs.truncate(self.index);
        self.navs.push(NavEntry {
            origin: Some(url_of(url).origin()),
            ..NavEntry::new(url_of(url), document)
        });
        self.navigate(LoadKind::Normal);
        self.scroll = Point::ZERO;
        let events = self.h.until_loaded();
        self.follow(&events);
    }

    fn navigate(&mut self, kind: LoadKind) {
        let (url, mut entry) = self.entries[self.index].clone();
        (entry.index, entry.length) = (self.index as u32, self.entries.len() as u32);
        entry.nav = NavList {
            entries: Arc::new(self.navs.clone()),
            at: self.index,
        };
        self.h.send(EngineCommand::SetSessionEntry(entry));
        self.h.send(EngineCommand::Navigate {
            url,
            kind,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        });
    }

    fn follow(&mut self, events: &[EngineEvent]) {
        for e in events {
            match e {
                EngineEvent::ScrollTo(p) => self.scroll = *p,
                EngineEvent::HistoryUpdate {
                    url,
                    replace,
                    state,
                } => {
                    let current = &mut self.entries[self.index];
                    current.1.scroll = self.scroll;
                    if *replace {
                        *current = (
                            url.clone(),
                            SessionEntry {
                                state: state.clone(),
                                ..current.1.clone()
                            },
                        );
                    } else {
                        let next = current.1.pushed(state.clone());
                        self.entries.truncate(self.index + 1);
                        self.entries.push((url.clone(), next));
                        let current = self.navs[self.index].clone();
                        self.navs.truncate(self.index + 1);
                        self.navs.push(NavEntry {
                            url: url.clone(),
                            ..current
                        });
                        self.index += 1;
                    }
                }
                EngineEvent::NavigationEntry {
                    index,
                    key,
                    id,
                    state,
                } => {
                    let nav = &mut self.navs[*index as usize];
                    (nav.key, nav.id, nav.state) = (*key, *id, state.clone());
                }
                EngineEvent::ScrollRestoration(manual) => {
                    self.entries[self.index].1.manual_scroll = *manual;
                }
                _ => {}
            }
        }
    }

    /// Run `source`; its completion value, and the events up to it.
    fn eval(&mut self, source: &str) -> (String, Vec<EngineEvent>) {
        self.h.send(EngineCommand::Eval {
            source: source.to_owned(),
        });
        let events = self.h.until(|e| matches!(e, EngineEvent::EvalResult(_)));
        let Some(EngineEvent::EvalResult(Ok(value))) = events.last().cloned() else {
            panic!("{source}: {:?}", events.last());
        };
        self.follow(&events);
        (value.trim_matches('"').to_owned(), events)
    }

    /// The recorded lines since the last call (after queued tasks ran).
    fn log(&mut self) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        // A command runs before the tasks queued ahead of it: they are done
        // when this one is.
        self.eval("setTimeout(() => setTimeout(() => log.push('done')))");
        while lines.last().is_none_or(|l| l != "done") {
            let (text, _) = self.eval("(() => { const r = log.join('|').replaceAll('\"', \"'\"); log = []; return r; })()");
            lines.extend(text.split('|').filter(|l| !l.is_empty()).map(str::to_owned));
        }
        lines.pop();
        lines
    }

    fn click(&mut self, id: &str) -> Vec<String> {
        let at = point_of(&self.h, self.doc.element_by_id(id).unwrap());
        click(&self.h, at);
        self.log()
    }

    fn go(&mut self, delta: i32) -> Vec<String> {
        self.entries[self.index].1.scroll = self.scroll;
        self.index = (self.index as i32 + delta) as usize;
        self.navigate(LoadKind::Traverse);
        self.log()
    }

    fn scroll_to(&mut self, y: f32) {
        self.scroll = Point::new(0.0, y);
        self.h.send(EngineCommand::ScrollPosition(self.scroll));
    }

    fn y_of(&self, id: &str) -> f32 {
        let node = self.doc.element_by_id(id).unwrap();
        let layout = self.h.layout.last();
        layout.tree.first_fragment_for(node).unwrap().rect.y
    }
}

#[test]
fn fragment_links_follow_chromes_order() {
    let mut t = Tab::load(HOME);
    let (b, c) = (t.y_of("b"), t.y_of("c"));
    let first = [
        "focusin:l1 y=0 - null l1".to_owned(),
        "popstatenull y=0 #b null l1".to_owned(),
        "focusout:l1 y=0 #b null -".to_owned(),
        format!("hashchange->#b y={b} #b null -"),
    ];
    assert_eq!(t.click("l1"), first);
    assert_eq!(t.scroll.y, b);
    t.scroll_to(0.0);
    // A focusable target takes the focus.
    assert_eq!(
        t.click("l2"),
        [
            "focusin:l2 y=0 #b null l2".to_owned(),
            "popstatenull y=0 #c null l2".to_owned(),
            "focusout:l2 y=0 #c null -".to_owned(),
            "focusin:c y=0 #c null c".to_owned(),
            format!("hashchange#b>#c y={c} #c null c"),
        ]
    );
    // A fragment visited before is a navigation like any other.
    t.scroll_to(0.0);
    let again = t.click("l1");
    assert_eq!(
        again.last(),
        Some(&format!("hashchange#c>#b y={b} #b null -"))
    );
    assert_eq!((t.index, t.entries.len()), (3, 4));
    // The current one replaces its entry, keeps its state and scrolls back.
    t.eval("history.replaceState({n: 1}, '')");
    t.scroll_to(0.0);
    assert_eq!(
        t.click("l1"),
        [
            "focusin:l1 y=0 #b {'n':1} l1",
            "popstatenull y=0 #b {'n':1} l1",
            "focusout:l1 y=0 #b {'n':1} -",
        ]
    );
    assert_eq!(t.scroll.y, b);
    assert_eq!((t.index, t.entries.len()), (3, 4));
    assert_eq!(t.entries[3].1.state.as_deref(), Some("{\"n\":1}"));
    // Without a target nothing moves; `#top` goes up. The focus stays.
    t.scroll_to(40.0);
    t.click("l3");
    assert_eq!(t.scroll.y, 40.0);
    let top = t.click("l4");
    assert_eq!(top.last().unwrap(), "hashchange#none>#top y=0 #top null l4");
    assert_eq!(t.scroll, Point::ZERO);
}

#[test]
fn traversals_restore_state_and_scroll() {
    let mut t = Tab::load(HOME);
    let (b, c) = (t.y_of("b"), t.y_of("c"));
    t.eval("history.replaceState('start', '')");
    t.click("l1");
    t.eval("history.pushState('pushed', '', '?q')");
    t.scroll_to(b + 100.0);
    t.eval("history.pushState('pushed again', '', '?q')");
    t.scroll_to(50.0);
    t.log();

    // Same URL, another entry: the state decides, not the URL.
    assert_eq!(t.go(-1), ["popstate'pushed' y=50 - 'pushed' -"]);
    assert_eq!(t.scroll.y, b + 100.0);
    // Another query: no hashchange although the fragment differs.
    assert_eq!(
        t.go(-1),
        ["popstatenull y=901 #b null -".replace("901", &(b + 100.0).to_string())]
    );
    assert_eq!(t.scroll.y, b);
    assert_eq!(
        t.go(-1),
        [
            format!("popstate'start' y={b} - 'start' -"),
            "hashchange#b>- y=0 - 'start' -".to_owned(),
        ]
    );
    assert_eq!(t.eval("history.length").0, "4");
    // A new entry drops the ones ahead.
    t.click("l2");
    assert_eq!(t.eval("history.length").0, "2");
    assert_eq!(t.scroll.y, c);
}

/// Until an offset was restored in the document, its fragment wins over the
/// entry's offset (Chrome's `did_restore_from_history`).
#[test]
fn the_first_traversal_ends_at_the_fragment() {
    let mut t = Tab::load(HOME);
    let b = t.y_of("b");
    t.click("l1");
    t.scroll_to(b + 60.0);
    t.click("l2");
    let first = t.go(-1);
    assert_eq!(first[1], format!("focusout:c y={} #b null -", b + 60.0));
    assert_eq!(t.scroll.y, b);
    t.go(1);
    t.go(-1);
    t.scroll_to(b + 60.0);
    t.go(1);
    let later = t.go(-1);
    assert_eq!(later.len(), 2, "focus stays: {later:?}");
    assert_eq!(t.scroll.y, b + 60.0);
}

#[test]
fn manual_scroll_restoration_leaves_the_offset_alone() {
    let mut t = Tab::load(HOME);
    t.eval("history.scrollRestoration = 'manual'");
    t.click("l1");
    assert!(t.entries.iter().all(|(_, e)| e.manual_scroll), "inherited");
    t.scroll_to(100.0);
    assert_eq!(
        t.go(-1),
        [
            "popstatenull y=100 - null -",
            "hashchange#b>- y=100 - null -"
        ]
    );
    assert_eq!(t.scroll.y, 100.0);
    t.eval("history.scrollRestoration = 'auto'");
    t.go(1);
    // The mode belongs to the entry.
    assert_eq!(t.eval("history.scrollRestoration").0, "manual");
    t.go(-1);
    assert_eq!(t.eval("history.scrollRestoration").0, "auto");
}

#[test]
fn script_navigates_fragments_synchronously() {
    let mut t = Tab::load(HOME);
    let (b, c) = (t.y_of("b"), t.y_of("c"));
    let run = |t: &mut Tab, code: &str| {
        t.eval(&format!("{code}; log.push('done' + at()); 0"));
        t.log()
    };
    assert_eq!(
        run(&mut t, "location.hash = 'b'"),
        [
            "popstatenull y=0 #b null -".to_owned(),
            format!("done y={b} #b null -"),
            format!("hashchange->#b y={b} #b null -"),
        ]
    );
    assert_eq!(t.scroll.y, b);
    t.scroll_to(10.0);
    assert_eq!(run(&mut t, "location.hash = 'b'"), ["done y=10 #b null -"]);
    assert_eq!(t.entries.len(), 2);
    assert_eq!(
        run(&mut t, "location.replace('#c')")[2..],
        [
            format!("done y={c} #c null c"),
            format!("hashchange#b>#c y={c} #c null c"),
        ]
    );
    assert_eq!(t.entries.len(), 2);
    run(&mut t, "document.getElementById('l1').click()");
    assert_eq!((t.scroll.y, t.entries.len()), (b, 3));
}

#[test]
fn entries_of_other_documents_load() {
    let mut t = Tab::load(HOME);
    t.click("l1");
    t.eval("history.replaceState({deep: true}, '')");
    t.open("https://example.com/other", 2);
    t.entries[1].1.scroll = Point::new(0.0, 40.0);
    t.index = 1;
    t.navigate(LoadKind::Traverse);
    let events = t.h.until_loaded();
    assert!(names(&events).contains(&"LoadStarted"));
    assert!(
        !names(&events).contains(&"ScrollTo"),
        "the shell restores the offset; the fragment must not override it"
    );
    assert_eq!(
        t.eval("JSON.stringify([history.state, history.length]).replaceAll('\"', '')")
            .0,
        "[{deep:true},3]"
    );
    // The entry before it was made by the same document: no load.
    t.log();
    let back = t.go(-1);
    assert_eq!(back[0], "popstatenull y=0 - null -");

    // A reload is a load, whatever the fragment, and keeps the state.
    t.go(1);
    t.navigate(LoadKind::ScriptReload);
    let events = t.h.until_loaded();
    assert!(names(&events).contains(&"LoadStarted"));
    assert_eq!(t.eval("history.state.deep").0, "true");
    // `location.reload()` asks the shell for one.
    let (_, events) = t.eval("location.reload()");
    assert!(events.contains(&EngineEvent::HistoryTraverse(0)));
    assert!(!events.iter().any(|e| matches!(
        e,
        EngineEvent::OpenUrl {
            disposition: Disposition::CurrentTabReplace,
            ..
        }
    )));
}

#[test]
fn tab_continues_from_the_fragment_target() {
    let mut t = Tab::load(HOME);
    let press = |t: &mut Tab, shift: bool| {
        let mut k = key(Key::Named(NamedKey::Tab));
        k.modifiers.shift = shift;
        t.h.input(InputEvent::KeyDown(k));
        t.eval("document.activeElement.id").0
    };
    t.click("l1");
    assert_eq!(press(&mut t, false), "in-b");
    t.click("l1");
    assert_eq!(press(&mut t, true), "in-a");
    t.click("l2");
    assert_eq!(press(&mut t, false), "in-c");
    // Off the end, then around again from the start.
    assert_eq!(press(&mut t, false), "");
    assert_eq!(press(&mut t, false), "l1");
    // A click on plain content moves it too.
    let at = point_of(&t.h, t.doc.element_by_id("b").unwrap());
    click(&t.h, at);
    assert_eq!(press(&mut t, false), "in-b");
}

const NAVIGATION: &str = r#"
var seen = [];
navigation.addEventListener('navigate', e => {
  seen.push(`${e.navigationType} ${new URL(e.destination.url).pathname}${new URL(e.destination.url).hash} ${+e.cancelable}${+e.canIntercept}${+e.userInitiated}${+e.hashChange}`);
  if (window.plan) plan(e);
});
navigation.addEventListener('currententrychange', e => seen.push(`now ${navigation.currentEntry.index} ${navigation.entries().length}`));
navigation.addEventListener('navigatesuccess', () => seen.push('success'));
navigation.addEventListener('navigateerror', e => seen.push('error ' + e.error.name));
const take = () => seen.splice(0).join('|');
"#;

#[test]
fn the_navigate_event_sees_and_stops_navigations() {
    let mut t = Tab::load(HOME);
    t.eval(NAVIGATION);
    t.click("l1");
    assert_eq!(t.eval("take()").0, "push /#b 1111|now 1 2|success");
    // A canceled link goes nowhere.
    t.eval("plan = e => e.preventDefault(); 0");
    t.click("l2");
    assert_eq!(
        t.eval("take() + ' ' + location.hash").0,
        "push /#c 1111|error AbortError #b"
    );
    // A cross-document link the page takes over keeps the document.
    t.eval("plan = e => e.intercept({ focusReset: 'manual', handler: async () => { seen.push('handler ' + location.pathname); } }); 0");
    let at = point_of(&t.h, t.doc.element_by_id("in-a").unwrap());
    click(&t.h, at);
    t.log();
    // (The handler's promise settles in a later turn.)
    for _ in 0..50 {
        if t.eval("seen.at(-1)").0 == "success" {
            break;
        }
    }
    assert_eq!(
        t.eval("take() + ' ' + location.pathname + ' ' + history.length")
            .0,
        "push /x 1110|now 2 3|handler /x|success /x 3"
    );
}

#[test]
fn navigation_entries_survive_traversals() {
    let mut t = Tab::load(HOME);
    t.eval(NAVIGATION);
    t.eval("navigation.navigate('#b', { state: { n: 1 } }); 0");
    t.eval("navigation.navigate('#c', { info: 7 }); keys = navigation.entries().map(e => e.key).join(); 0");
    assert_eq!(
        t.eval("take()").0,
        "push /#b 1101|now 1 2|success|push /#c 1101|now 2 3|success"
    );
    // The user's back button: the event cannot be canceled.
    t.go(-1);
    let (value, _) = t.eval(
        "[take(), keys === navigation.entries().map(e => e.key).join(), navigation.currentEntry.getState().n,\
          navigation.canGoBack, navigation.canGoForward].join(' ')",
    );
    assert_eq!(value, "traverse /#b 0111|now 1 3|success true 1 true true");
}

/// Entries of other origins do not exist for script.
#[test]
fn navigation_entries_of_other_origins_are_hidden() {
    let mut t = Tab::load(HOME);
    t.navs[0].origin = Some(url_of("https://elsewhere.example/").origin());
    t.open("https://example.com/other", 2);
    assert_eq!(
        t.eval("[navigation.entries().length, navigation.currentEntry.index, navigation.canGoBack, navigation.currentEntry.url].join(' ')").0,
        "1 0 false https://example.com/other"
    );
}
