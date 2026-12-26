//! Leaving a document: `beforeunload`, then `pagehide`, `visibilitychange`
//! and `unload`, in the document and in those of its frames that share its
//! runtime (each before the ones in it, as Chromium does).

use std::rc::Rc;
use std::time::{Duration, Instant};

use lumen_common::dom::NodeId;
use lumen_common::msg::{ConsoleLevel, DialogKind, DialogRequest};
use lumen_common::script::{Departure, Leave};
use lumen_common::security::UNLOAD;
use rquickjs::{Ctx, Function, Object};

use crate::context::{Linker, enter};
use crate::natives;
use crate::shared::Shared;

/// `beforeunload` handlers run at most this long together; then the page may
/// go.
const ASK_LIMIT: Duration = Duration::from_millis(1000 * SLOWNESS);

/// The handlers of a document that goes, with its frames (Chrome's limit for
/// closing a tab).
const UNLOAD_LIMIT: Duration = Duration::from_millis(500 * SLOWNESS);

/// Debug builds take their time for the same work.
const SLOWNESS: u64 = if cfg!(debug_assertions) { 6 } else { 1 };

const NO_GESTURE: &str = "Blocked attempt to show a 'beforeunload' confirmation panel for a frame that never had a user gesture since its load. https://www.chromestatus.com/feature/5082396709879808";
const ONE_PANEL: &str =
    "Blocked attempt to show multiple 'beforeunload' confirmation panels for a single navigation.";

/// The realm of `shared` and those of its frames in this runtime, in document
/// order. Without those that have gone already.
fn family(shared: &Rc<Shared>, out: &mut Vec<Rc<Linker>>) {
    if shared.left.get() {
        return;
    }
    let Some(realm) = shared.realms.linker(shared.doc_id) else {
        return;
    };
    out.push(realm);
    let listed = shared.host.borrow_mut().frame_list();
    let place = |element: NodeId| {
        let at = listed.iter().position(|f| f.element == element);
        at.unwrap_or(listed.len())
    };
    let mut frames: Vec<(usize, u32)> = shared
        .frame_docs
        .borrow()
        .iter()
        .map(|(&doc, &element)| (place(element), doc))
        .collect();
    frames.sort_unstable();
    for (_, doc) in frames {
        if let Some(frame) = shared.realms.shared_of_doc(doc) {
            family(&frame, out);
        }
    }
}

/// Run `f` in `realm`: until `deadline`, or as a part of the script that is
/// running, whose own limit holds then.
fn run<R>(
    realm: &Linker,
    deadline: Instant,
    f: impl for<'js> FnOnce(&Ctx<'js>, &Object<'js>) -> rquickjs::Result<R>,
) -> Option<R> {
    let s = &realm.shared;
    let nested = s.realms.nested();
    if !nested {
        s.deadline.set(Some(deadline));
        s.interrupted.set(false);
    }
    let result = enter(s, &realm.context, |ctx| {
        let i = realm.internals.clone().restore(&ctx).ok()?;
        natives::sync_policies(&ctx, s);
        let mut result = i
            .get::<_, Function>("mark")
            .and_then(|mark| mark.call::<_, ()>(()))
            .and_then(|()| f(&ctx, &i));
        if !nested && result.is_ok() {
            // (A failing job is told of like any other error.)
            while let Err(job) = ctx.drain_jobs() {
                let Ok(thrown) = job.into_value(&ctx) else {
                    break;
                };
                let report = i.get::<_, Function>("report");
                if let Err(e) = report.and_then(|r| r.call::<_, ()>((thrown,))) {
                    result = Err(e);
                    break;
                }
            }
        }
        if let Err(rquickjs::Error::Exception) = &result {
            let _ = ctx.catch();
        }
        result.ok()
    });
    if !nested {
        s.deadline.set(None);
        if s.interrupted.replace(false) {
            s.console(
                ConsoleLevel::Error,
                "A script that ran as the page was left took too long and was aborted",
                None,
            );
        }
    }
    result
}

/// Dispatch the event `kind`; whether it was canceled.
fn fire(realm: &Linker, deadline: Instant, kind: &'static str, how: (bool, bool)) -> bool {
    // (Only those that have started may finish.)
    if Instant::now() >= deadline && !realm.shared.realms.nested() {
        return false;
    }
    let s = &realm.shared;
    let before = s.dismissal.replace(Some(kind));
    let canceled = run(realm, deadline, |_, i| {
        let (bubbles, cancelable) = how;
        i.get::<_, Function>("leaving")?
            .call::<_, bool>((kind, bubbles, cancelable))
    });
    s.dismissal.set(before);
    canceled.unwrap_or(false)
}

/// The user has used the document `s` or one around it in this runtime,
/// which all have its origin.
fn used(s: &Rc<Shared>) -> bool {
    s.host.borrow().user_activated()
        || s.parent_doc
            .get()
            .and_then(|parent| s.realms.shared_of_doc(parent))
            .is_some_and(|parent| used(&parent))
}

/// Ask the user whether to leave.
fn panel(s: &Shared, reload: bool) -> bool {
    s.paused(|| {
        s.host.borrow_mut().dialog(DialogRequest {
            kind: DialogKind::Leave { reload },
            message: String::new(),
            default_text: String::new(),
        })
    })
    .accepted
}

/// See [`lumen_common::script::ScriptContext::before_unload`].
pub(crate) fn ask(shared: &Rc<Shared>, reload: bool, show: bool) -> Leave {
    // (Another one is being asked already.)
    if shared.dismissal.get().is_some() {
        return Leave::Stay;
    }
    let mut realms = Vec::new();
    family(shared, &mut realms);
    // (Those of this origin in frames of another.)
    let below = shared.host.borrow().contexts_below();
    for frame in below {
        if let Some(frame) = shared.realms.shared_of_context(frame) {
            family(&frame, &mut realms);
        }
    }
    let mut deadline = Instant::now() + ASK_LIMIT;
    let elsewhere: Vec<_> = realms
        .iter()
        .flat_map(|r| r.shared.host.borrow_mut().ask_frames())
        .collect();
    let mut objects = false;
    for realm in realms {
        let s = &realm.shared;
        if s.left.get() {
            continue;
        }
        s.host.borrow_mut().departing(Departure::Asking);
        let canceled = fire(&realm, deadline, "beforeunload", (false, true));
        s.host.borrow_mut().departing(Departure::Asked);
        if !canceled {
            continue;
        }
        let refusal = match (used(s), objects) {
            (false, _) => Some(NO_GESTURE),
            (true, true) => Some(ONE_PANEL),
            (true, false) => None,
        };
        if let Some(why) = refusal {
            s.console(ConsoleLevel::Error, why, None);
            continue;
        }
        objects = true;
        if show {
            let shown = Instant::now();
            if !panel(s, reload) {
                return Leave::Stay;
            }
            deadline += shown.elapsed();
        }
    }
    for answer in elsewhere {
        let left = deadline.saturating_duration_since(Instant::now());
        if !answer.recv_timeout(left).unwrap_or(false) {
            continue;
        }
        if std::mem::replace(&mut objects, true) {
            shared.console(ConsoleLevel::Error, ONE_PANEL, None);
        } else if show {
            let shown = Instant::now();
            if !panel(shared, reload) {
                return Leave::Stay;
            }
            deadline += shown.elapsed();
        }
    }
    if objects && !show {
        Leave::Objects
    } else {
        Leave::Go
    }
}

/// Script of `shared` navigates its own document elsewhere (`reload`: to
/// itself): whether it may.
pub(crate) fn may_go(shared: &Rc<Shared>, reload: bool) -> bool {
    let go = ask(shared, reload, true) == Leave::Go;
    if go {
        shared.host.borrow_mut().departing(Departure::Agreed);
    }
    go
}

/// Whether the document gets `unload` events.
pub(crate) fn may_unload(s: &Shared) -> bool {
    s.with_doc(|d| {
        let policy = d.security.as_ref().map(|s| &s.policy);
        policy.and_then(|p| p.allows_feature(UNLOAD)) == Some(true)
    })
}

/// See [`lumen_common::script::ScriptContext::unload`].
pub(crate) fn unload(shared: &Rc<Shared>) {
    let mut realms = Vec::new();
    family(shared, &mut realms);
    let deadline = Instant::now() + UNLOAD_LIMIT;
    for realm in realms {
        let s = &realm.shared;
        if s.left.replace(true) {
            continue;
        }
        s.host.borrow_mut().departing(Departure::Leaving);
        fire(&realm, deadline, "pagehide", (true, true));
        let shown = s.host.borrow().viewport().visible;
        s.host.borrow_mut().departing(Departure::Hidden);
        if shown {
            s.visible.set(false);
            fire(&realm, deadline, "visibilitychange", (true, false));
        }
        if may_unload(s) {
            fire(&realm, deadline, "unload", (false, false));
        }
    }
}

/// `nodes` leave the document `shared`: so do the documents of the frames
/// among them and in them.
pub(crate) fn removing(shared: &Rc<Shared>, nodes: &[NodeId]) {
    // (Told while they still have the windows around them.)
    unload_frames(shared, nodes);
    shared.host.borrow_mut().detach_frames(nodes);
}

fn unload_frames(shared: &Rc<Shared>, nodes: &[NodeId]) {
    if shared.frame_docs.borrow().is_empty() {
        return;
    }
    let mut frames: Vec<(NodeId, u32)> = shared
        .frame_docs
        .borrow()
        .iter()
        .map(|(&doc, &element)| (element, doc))
        .collect();
    frames.sort_unstable_by_key(|(element, _)| *element);
    shared.with_doc(|d| {
        frames.retain(|&(element, _)| {
            d.is_connected(element)
                && nodes
                    .iter()
                    .any(|&n| n == element || d.ancestors(element).any(|a| a == n))
        });
    });
    for (_, doc) in frames {
        if let Some(frame) = shared.realms.shared_of_doc(doc) {
            unload(&frame);
        }
    }
}
