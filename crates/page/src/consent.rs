//! Cookie windows are answered with "Reject all"
//! ([`Prefs::answer_cookie_windows`]). [`lumen_common::consent`] reads a window
//! and decides; here is when to look and what follows.
//!
//! Nothing is looked at before something appears that may be a window: the
//! restyle notes such elements ([`Notes`]) for the first seconds of a visit
//! and for a moment after a click. A window in a frame of another document is
//! that frame's to answer: it is told to ([`CookieWindowCommand::Look`]) and
//! says when it did. The user's own click ends it all.
//!
//! [`Prefs::answer_cookie_windows`]: lumen_common::prefs::Prefs::answer_cookie_windows

use std::time::{Duration, Instant};

use lumen_common::consent::{Act, Look, Progress, Verdict, WINDOWS, name_of, whole_page};
use lumen_common::dom::NodeId;
use lumen_common::msg::{CookieWindowCommand, CookieWindowEvent, EngineCommand, EngineEvent};
use lumen_common::msg::{InputEvent, Key, Modifiers, MouseButton};
use lumen_common::permissions::PermissionName;
use lumen_common::style::{StyleChange, Visibility};

use crate::engine::Engine;
use crate::state::DocState;

/// Windows that come later after the load are not answered.
const FIRST: Duration = Duration::from_secs(20);
/// A page that loads for ever has an end, too.
const LONGEST: Duration = Duration::from_secs(60);
/// So long after a click.
const AFTER_CLICK: Duration = Duration::from_secs(5);
/// Between two looks at a page that keeps changing, at first and later.
const PAUSE: Duration = Duration::from_millis(200);
const LONG_PAUSE: Duration = Duration::from_secs(2);
/// A window without a button that refuses has said the same for so long before
/// anything else is done: some begin with a tool's own text, and the site's,
/// which may ask to pay, comes later.
const STEADY: Duration = Duration::from_millis(1200);
/// What a press does shows after so long.
const SETTLES: Duration = Duration::from_millis(350);
/// A refusal that did nothing is pressed again then (the page's scripts may
/// not have been there).
const AGAIN: Duration = Duration::from_millis(1500);
/// Presses of one button, and the time for all of it.
const TRIES: u8 = 3;
const ANSWERS_WITHIN: Duration = Duration::from_secs(20);

/// The document's part: what appeared that may be a cookie window.
#[derive(Default)]
pub(crate) struct Notes {
    on: bool,
    /// Everything was restyled: look through the whole document.
    all: bool,
    new: Vec<NodeId>,
    /// Lumen presses a button: no gesture of the user's, which would let the
    /// page play sound.
    pub(crate) pressing: bool,
}

impl DocState {
    fn look<R>(&self, f: impl FnOnce(&Look<'_>) -> R) -> R {
        let scroll = self.viewport.scroll;
        let place = |node| {
            let all = self
                .rects_now(node)
                .into_iter()
                .reduce(|a, b| a.union(&b))?;
            Some(all.translate(-scroll.x, -scroll.y))
        };
        f(&Look {
            doc: &self.doc,
            styles: &self.styles,
            size: self.viewport.size,
            place: &place,
        })
    }

    /// The styles in `changes` are in place.
    pub(crate) fn note_windows(&mut self, changes: &[StyleChange]) {
        if !self.cookie_windows.on {
            return;
        }
        for c in changes.iter().filter(|c| c.pseudo.is_none()) {
            let Some(new) = self.styles.get(c.node) else {
                continue;
            };
            let was = c.old.as_deref().is_some_and(|o| {
                o.display != lumen_common::style::Display::None
                    && o.visibility == Visibility::Visible
                    && o.opacity > 0.01
                    && o.position == new.position
            });
            if !was
                && let Some(el) = self.doc.element(c.node)
                && lumen_common::consent::may_be_window(el, new)
            {
                self.cookie_windows.new.push(c.node);
            }
        }
    }

    pub(crate) fn all_restyled(&mut self) {
        self.cookie_windows.all |= self.cookie_windows.on;
    }
}

/// An answer under way.
struct Work {
    /// What asked, and what was opened from it.
    windows: Vec<NodeId>,
    progress: Progress,
    started: Instant,
    /// The last press, how often it was the same, and when.
    last: Option<(u8, NodeId)>,
    tries: u8,
    pressed: Instant,
    /// A frame answers; here only whether its window goes.
    frame: bool,
}

/// The engine's part.
#[derive(Default)]
pub(crate) struct CookieWindows {
    windows: Vec<NodeId>,
    began: Option<Instant>,
    /// New windows are answered until then.
    until: Option<Instant>,
    /// When to look.
    due: Option<Instant>,
    /// The last look: at which frame, when, and the pause after it.
    looked: Option<(u64, Instant)>,
    pause: Duration,
    /// What a window said, and since when.
    steady: Option<(NodeId, u64, Instant)>,
    work: Option<Work>,
    /// Nothing more in this document.
    over: bool,
    /// The user's switch for the site was asked for, and is on.
    allowed: bool,
    /// The parent's word that this document is a window.
    told: Option<Instant>,
    /// Frames that were told, and the windows they are in.
    frames: Vec<(NodeId, NodeId)>,
    /// The host of the site answered last: once per visit.
    answered: Option<String>,
    /// To say: answered by the page before this one.
    news: bool,
}

impl CookieWindows {
    fn stop(&mut self) {
        self.work = None;
        self.windows.clear();
        self.due = None;
    }
}

macro_rules! trace {
    ($($what:tt)*) => {
        if *crate::engine::TRACE_ENGINE {
            eprintln!("lumen-engine: cookie window: {}", format!($($what)*));
        }
    };
}

impl Engine {
    /// A document was installed.
    pub(crate) fn cookie_windows_begin(&mut self) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        let host = st.doc.url.host_str().map(str::to_owned);
        let web = matches!(st.doc.url.scheme(), "http" | "https");
        let old = std::mem::take(&mut self.cookie_windows);
        let same = |site: &Option<String>| match (site, &host) {
            (Some(site), Some(host)) => lumen_common::site::same_site_hosts(site, host),
            _ => false,
        };
        // (A refusal that leads on to the page, or loads it again.)
        let led_here = old
            .work
            .as_ref()
            .is_some_and(|w| w.progress.refused && w.pressed.elapsed() < ANSWERS_WITHIN);
        let answered = old.answered.filter(|site| same(&Some(site.clone())));
        let new = &mut self.cookie_windows;
        new.told = old.told.filter(|until| Instant::now() < *until);
        new.news = led_here && answered.is_some();
        new.pause = PAUSE;
        let asked = match self.frame_parent {
            Some(_) => new.told.is_some(),
            None => web,
        };
        new.over = !asked || self.initial || answered.is_some();
        new.answered = answered;
        st.cookie_windows = Notes {
            on: !new.over,
            all: !new.over,
            ..Notes::default()
        };
    }

    /// The parent's word ([`EngineCommand::CookieWindow`]).
    pub(crate) fn cookie_windows_told(&mut self, command: CookieWindowCommand) {
        match command {
            CookieWindowCommand::Stop => self.cookie_windows_end(),
            CookieWindowCommand::Look if self.cookie_windows.told.is_none() => {
                self.cookie_windows.told = Some(Instant::now() + ANSWERS_WITHIN);
                self.cookie_windows_begin();
            }
            CookieWindowCommand::Look => {}
        }
    }

    fn cookie_windows_end(&mut self) {
        self.cookie_windows.stop();
        self.cookie_windows.over = true;
        if let Some(state) = self.state() {
            state.borrow_mut().cookie_windows = Notes::default();
        }
        for (_, frame) in std::mem::take(&mut self.cookie_windows.frames) {
            self.send_to_frame(
                frame,
                EngineCommand::CookieWindow(CookieWindowCommand::Stop),
            );
        }
    }

    /// The user presses something: whatever is under way ends, and a window
    /// that comes of it is a new one — unless the user wants to see it.
    pub(crate) fn cookie_windows_input(&mut self, event: &InputEvent) {
        if self.cookie_windows.over && self.cookie_windows.frames.is_empty() {
            return;
        }
        let pressed = match event {
            InputEvent::MouseDown {
                pos,
                button: MouseButton::Left,
                ..
            } => self.hit(*pos).and_then(|hit| hit.element),
            InputEvent::KeyDown(key) if matches!(key.key, Key::Character(' ')) => {
                self.focused_node()
            }
            InputEvent::KeyDown(key)
                if key.key == Key::Named(lumen_common::msg::NamedKey::Enter) =>
            {
                self.focused_node()
            }
            _ => return,
        };
        let now = Instant::now();
        let Some(state) = self.state() else { return };
        let own = pressed.is_some_and(|node| {
            let st = state.borrow();
            let windows = &self.cookie_windows;
            let worked = windows.work.as_ref().map_or(&[][..], |w| &w.windows);
            let framed = windows.frames.iter().any(|&(_, frame)| frame == node);
            framed || st.look(|l| l.is_within(node, worked) || l.leads_to_cookies(node))
        });
        if own || self.cookie_windows.work.is_some() {
            trace!("the user's now");
            return self.cookie_windows_end();
        }
        let windows = &mut self.cookie_windows;
        windows.stop();
        windows.began = Some(now);
        windows.until = Some(now + AFTER_CLICK);
        windows.looked = None;
        windows.pause = PAUSE;
        let mut st = state.borrow_mut();
        st.cookie_windows = Notes {
            on: true,
            ..Notes::default()
        };
    }

    fn focused_node(&self) -> Option<NodeId> {
        self.state().and_then(|s| s.borrow().doc.focused())
    }

    /// When [`Self::cookie_windows_step`] has something to do.
    pub(crate) fn cookie_windows_due(&self) -> Option<Instant> {
        self.cookie_windows.due.filter(|_| self.may_look())
    }

    /// The document is there, its scripts ran, and somebody sees it.
    fn may_look(&self) -> bool {
        self.visible && self.load.is_none() && !self.cookie_windows.over
    }

    /// The end of a turn.
    pub(crate) fn cookie_windows_step(&mut self, now: Instant) {
        if self.cookie_windows.news && self.load.is_none() {
            self.cookie_windows.news = false;
            self.emit(EngineEvent::CookieWindow(CookieWindowEvent::Rejected));
        }
        if !self.may_look() {
            return;
        }
        if self.cookie_windows.work.is_some() {
            if self.cookie_windows.due.is_none_or(|t| t <= now) {
                self.cookie_windows.due = None;
                self.cookie_windows_go_on(now);
            }
            return;
        }
        let Some(state) = self.state() else { return };
        let generation = self.generation;
        let whole = self.cookie_windows.told.is_some();
        let windows = &mut self.cookie_windows;
        let began = *windows.began.get_or_insert(now);
        let loading = self.loading.is_some();
        let until = *windows.until.get_or_insert(now + FIRST);
        if loading && now < began + LONGEST && windows.looked.is_none_or(|(_, at)| at >= began) {
            windows.until = Some(until.max(now + FIRST));
        } else if now >= until {
            trace!("no more looks");
            windows.stop();
            state.borrow_mut().cookie_windows = Notes::default();
            // (A click begins anew.)
            return;
        }
        let fresh = {
            let mut st = state.borrow_mut();
            let notes = &mut st.cookie_windows;
            if !notes.on {
                return;
            }
            let mut new = std::mem::take(&mut notes.new);
            if std::mem::take(&mut notes.all) {
                new = st.look(|l| l.windows_now());
                if whole || st.doc.url.host_str().is_some_and(whole_page) {
                    new.extend(st.doc.body());
                }
            }
            new.retain(|n| !windows.windows.contains(n));
            let any = !new.is_empty();
            windows.windows.extend(new);
            let over = windows.windows.len().saturating_sub(WINDOWS);
            windows.windows.drain(..over);
            any
        };
        if windows.windows.is_empty() {
            return;
        }
        let changed = windows.looked.is_none_or(|(seen, _)| seen != generation);
        if (fresh || changed) && windows.due.is_none() {
            let after = windows.looked.map_or(now, |(_, at)| at + windows.pause);
            windows.due = Some(after.max(now));
        }
        if windows.due.is_some_and(|t| t <= now) {
            windows.due = None;
            windows.looked = Some((generation, now));
            windows.pause = (windows.pause * 5 / 4).min(LONG_PAUSE);
            self.cookie_windows_look(now);
        }
    }

    fn cookie_windows_look(&mut self, now: Instant) {
        let Some(state) = self.state() else { return };
        let counted = lumen_common::tally::start();
        let verdict = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let whole =
                self.cookie_windows.told.is_some() || st.doc.url.host_str().is_some_and(whole_page);
            st.look(|l| l.judge(&self.cookie_windows.windows, whole, Progress::default()))
        };
        lumen_common::tally::add(counted, 1, || "look for a cookie window".to_owned());
        let frames = match &verdict {
            Verdict::Do { .. } => Vec::new(),
            _ if self.frames.is_empty() => Vec::new(),
            _ => state
                .borrow()
                .look(|l| l.window_frames(&self.cookie_windows.windows)),
        };
        if let Verdict::Leave(why) = &verdict {
            trace!("left alone: {why}");
        }
        if matches!(verdict, Verdict::Do { .. }) || !frames.is_empty() {
            if !self.cookie_windows_allowed() {
                trace!("off for this site");
                return self.cookie_windows_end();
            }
            if let Verdict::Do { window, act } = verdict {
                if !matches!(act, Act::Refuse(_)) {
                    let says = state.borrow().look(|l| l.words_in(window));
                    let steady = &mut self.cookie_windows.steady;
                    let since = match *steady {
                        Some((node, said, since)) if (node, said) == (window, says) => since,
                        _ => now,
                    };
                    *steady = Some((window, says, since));
                    if now < since + STEADY {
                        self.cookie_windows.due = Some(since + STEADY);
                        return;
                    }
                }
                self.cookie_windows.work = Some(Work {
                    windows: vec![window],
                    progress: Progress::default(),
                    started: now,
                    last: None,
                    tries: 0,
                    pressed: now,
                    frame: false,
                });
                return self.cookie_windows_press(window, act, now);
            }
        }
        for found in frames {
            if !self.cookie_windows.frames.contains(&found) {
                self.cookie_windows.frames.push(found);
                self.send_to_frame(
                    found.1,
                    EngineCommand::CookieWindow(CookieWindowCommand::Look),
                );
            }
        }
    }

    /// The user's switch for the site. (Asked for once a window is there.)
    fn cookie_windows_allowed(&mut self) -> bool {
        if self.frame_parent.is_some() || self.cookie_windows.allowed {
            return true;
        }
        let (Some(script), Some(state)) = (&self.services.script, self.state()) else {
            return false;
        };
        let url = state.borrow().doc.url.clone();
        let usual = self.services.prefs.get().answer_cookie_windows;
        let on = script.switched(&url, PermissionName::CookieWindows, usual);
        self.cookie_windows.allowed = on;
        on
    }

    /// Do `act` in `window`.
    fn cookie_windows_press(&mut self, window: NodeId, act: Act, now: Instant) {
        let Some(state) = self.state() else { return };
        let host = state.borrow().doc.url.host_str().map(str::to_owned);
        // (Whatever comes of it, the site had its answer.)
        self.cookie_windows.answered = host;
        let Some(work) = self.cookie_windows.work.as_mut() else {
            return;
        };
        if !work.windows.contains(&window) {
            work.windows.push(window);
        }
        let (kind, node) = match &act {
            Act::Refuse(n) => (0, *n),
            Act::Script(_) => (1, window),
            Act::Settings(n) => (2, *n),
            Act::TurnOff(all) => (3, all.first().copied().unwrap_or(window)),
            Act::Interests(n) => (4, *n),
            Act::Save(n) => (5, *n),
            Act::Close(n) => (6, *n),
        };
        work.tries = match work.last == Some((kind, node)) {
            true => work.tries + 1,
            false => 1,
        };
        if work.tries > TRIES {
            return self.cookie_windows_give_up("it does not react");
        }
        work.last = Some((kind, node));
        work.pressed = now;
        let refused = work.progress.refused;
        match act {
            Act::Refuse(_) | Act::Script(_) | Act::Save(_) => work.progress.refused = true,
            Act::Settings(_) => work.progress.choices = true,
            Act::Interests(_) => work.progress.interests = true,
            Act::TurnOff(_) | Act::Close(_) => {}
        }
        let says = work.progress.refused && !refused;
        self.cookie_windows.due = Some(now + SETTLES);
        trace!(
            "{} {}",
            KINDS[kind as usize],
            name_of(&state.borrow().doc, node)
        );
        if says && self.frame_parent.is_some() {
            // (The press may end this document.)
            self.emit(EngineEvent::CookieWindow(CookieWindowEvent::Rejected));
        }
        match act {
            Act::Refuse(n)
            | Act::Settings(n)
            | Act::Interests(n)
            | Act::Save(n)
            | Act::Close(n) => {
                self.press_itself(n);
            }
            Act::TurnOff(all) => {
                for node in all {
                    if !state.borrow().doc.is_connected(node) {
                        break;
                    }
                    self.press_itself(node);
                }
            }
            Act::Script(family) => {
                let source = format!(
                    "(()=>{{try{{{};return 1}}catch(e){{return 0}}}})()",
                    family.script
                );
                let ran = self.with_script(|ctx| ctx.eval_to_string(&source));
                trace!("{}: {ran:?}", family.name);
            }
        }
    }

    fn press_itself(&mut self, node: NodeId) {
        let Some(state) = self.state() else { return };
        state.borrow_mut().cookie_windows.pressing = true;
        self.synthetic_click(node, Modifiers::default());
        state.borrow_mut().cookie_windows.pressing = false;
    }

    /// See what the last press did, and do the next.
    fn cookie_windows_go_on(&mut self, now: Instant) {
        let Some(state) = self.state() else { return };
        let Some(work) = self.cookie_windows.work.as_ref() else {
            return;
        };
        let waited = now.duration_since(work.pressed);
        let progress = work.progress;
        let late = now.duration_since(work.started) >= ANSWERS_WITHIN;
        let (gone, verdict) = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let mut candidates = work.windows.clone();
            if progress.choices {
                let new = std::mem::take(&mut st.cookie_windows.new);
                self.cookie_windows.windows.extend(new);
                candidates.reverse();
                candidates.extend(self.cookie_windows.windows.iter().rev());
            }
            let gone =
                progress.refused && !st.look(|l| work.windows.iter().any(|&w| l.asks_still(w)));
            let whole =
                self.cookie_windows.told.is_some() || st.doc.url.host_str().is_some_and(whole_page);
            // (A window takes its time to go; what is left of it then says
            // what it still wants.)
            let wait = match () {
                () if gone || work.frame => true,
                () if progress.refused => waited < AGAIN,
                () => false,
            };
            let verdict = match wait {
                true => Verdict::Nothing,
                false => match st.look(|l| l.judge(&candidates, whole, progress)) {
                    Verdict::Do { window, act } => Verdict::Do { window, act },
                    // The first press came too early?
                    _ if progress.refused && waited >= AGAIN => {
                        let again = Progress {
                            refused: false,
                            ..progress
                        };
                        st.look(|l| l.judge(&candidates, whole, again))
                    }
                    other => other,
                },
            };
            (gone, verdict)
        };
        if gone {
            trace!("rejected");
            self.cookie_windows_end();
            if self.frame_parent.is_none() {
                self.emit(EngineEvent::CookieWindow(CookieWindowEvent::Rejected));
            }
            return;
        }
        if late {
            return self.cookie_windows_give_up("no end to it");
        }
        match verdict {
            Verdict::Do { window, act } => self.cookie_windows_press(window, act, now),
            _ => self.cookie_windows.due = Some(now + SETTLES),
        }
    }

    fn cookie_windows_give_up(&mut self, why: &str) {
        trace!("given up: {why}");
        self.cookie_windows_end();
    }

    /// The frame `element` refused for its window.
    pub(crate) fn cookie_window_in_frame(&mut self, element: NodeId) {
        let now = Instant::now();
        let windows = &mut self.cookie_windows;
        let told = windows.frames.iter().find(|(_, frame)| *frame == element);
        let Some(&(window, _)) = told.filter(|_| !windows.over && windows.work.is_none()) else {
            return;
        };
        windows.due = Some(now + SETTLES);
        windows.work = Some(Work {
            windows: vec![window],
            progress: Progress {
                refused: true,
                ..Progress::default()
            },
            started: now,
            last: None,
            tries: 0,
            pressed: now,
            frame: true,
        });
        let host = self
            .state()
            .and_then(|s| s.borrow().doc.url.host_str().map(str::to_owned));
        self.cookie_windows.answered = host;
    }

    /// The frame `element` has another document: it was not there to be told.
    pub(crate) fn cookie_window_frame_loaded(&self, element: NodeId) {
        if self
            .cookie_windows
            .frames
            .iter()
            .any(|(_, frame)| *frame == element)
        {
            self.send_to_frame(
                element,
                EngineCommand::CookieWindow(CookieWindowCommand::Look),
            );
        }
    }
}

/// The acts, for the trace.
const KINDS: [&str; 7] = [
    "refuse",
    "script",
    "settings",
    "turn off",
    "interests",
    "save",
    "close",
];
