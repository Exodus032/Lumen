//! Media natives: the `M` object the `media` chunk builds on first use
//! (`N.media()`), plus the delivery of player events into the JS state
//! machine. Payloads arrive as `PlayerEvent`s drained on the tab thread;
//! everything else is a thin forwarding call into the player.
//!
//! Players live in [`Shared::media`](crate::shared::Shared::media) for the
//! whole context (dropped when the element detaches or the context dies);
//! script only sees ids. The page learns about surfaces through
//! [`ScriptHost::media_surface_changed`](lumen_common::script::ScriptHost::media_surface_changed).

use std::rc::Rc;

use lumen_common::csp::Directive;
use lumen_common::dom::NodeId;
use lumen_common::media::{
    AppendError, MediaErrorCode, MediaPlayer, PlayerEvent, PlayerSource, ReadyState,
};
use lumen_common::net::{CacheMode, Credentials, Destination, Mode, Request};
use lumen_common::webvtt::{self, Align, Anchor, Node, Settings, Shown, ShownCue, Vertical};
use rquickjs::{Array, ArrayBuffer, Ctx, Function, Object, Result, Value};

use crate::natives::{Nullable, js_bytes, node};
use crate::shared::{MediaSlot, Shared};

fn add_player(sh: &Shared, mut player: Box<dyn MediaPlayer>, element: Option<NodeId>) -> u32 {
    let surface = player.surface();
    if let Some(wake) = sh.waker.borrow().clone() {
        player.set_event_waker(wake);
    }
    let id = {
        let mut media = sh.media.borrow_mut();
        if media.muted {
            player.set_volume(1.0, true);
        }
        let id = media.next_id;
        media.next_id = id.wrapping_add(1).max(1);
        media.players.insert(
            id,
            MediaSlot {
                player,
                element,
                surface: surface.clone(),
                seen: true,
                volume: 1.0,
                muted: false,
            },
        );
        id
    };
    if let Some(el) = element {
        sh.host
            .borrow_mut()
            .media_surface_changed(el, Some(surface));
    }
    id
}

/// The first eight of a cue's numbers, as `M.cues` gets them.
fn cue_settings(n: &[f64; 9]) -> Settings {
    let auto = |n: f64| (!n.is_nan()).then_some(n);
    let anchor = |n: f64| match n as u8 {
        1 => Anchor::Start,
        2 => Anchor::Center,
        3 => Anchor::End,
        _ => Anchor::Auto,
    };
    Settings {
        vertical: match n[0] as u8 {
            1 => Vertical::GrowingLeft,
            2 => Vertical::GrowingRight,
            _ => Vertical::Horizontal,
        },
        snap: n[1] != 0.0,
        line: auto(n[2]),
        line_align: anchor(n[3]),
        position: auto(n[4]),
        position_align: anchor(n[5]),
        size: n[6],
        align: match n[7] as u8 {
            0 => Align::Start,
            2 => Align::End,
            3 => Align::Left,
            4 => Align::Right,
            _ => Align::Center,
        },
    }
}

fn flat(ranges: &[(f64, f64)]) -> Vec<f64> {
    let mut out = Vec::with_capacity(ranges.len() * 2);
    for &(a, b) in ranges {
        out.push(a);
        out.push(b);
    }
    out
}

fn ready_index(r: ReadyState) -> u8 {
    match r {
        ReadyState::HaveNothing => 0,
        ReadyState::HaveMetadata => 1,
        ReadyState::HaveCurrentData => 2,
        ReadyState::HaveFutureData => 3,
        ReadyState::HaveEnoughData => 4,
    }
}

/// Build `M`.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    s.services.media.prepare();
    let m = crate::natives::private_object(ctx)?;
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            m.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
    }

    def!("canPlayType", |sh, mime: String| -> String {
        let _ = &sh;
        sh.services.media.can_play_type(&mime).as_str().to_owned()
    });
    def!("isTypeSupported", |sh, mime: String| -> bool {
        sh.services.media.is_type_supported(&mime)
    });
    def!("powerEfficient", |sh, mime: String| -> bool {
        sh.services.media.power_efficient(&mime)
    });
    // A media element matches `:playing` or `:paused`.
    def!("playing", |sh,
                     ctx: Ctx<'js>,
                     raw: u32,
                     on: bool|
     -> Result<()> {
        sh.with_doc_mut(|d| {
            let id = crate::natives::node(&ctx, d, raw)?;
            d.set_element_state(id, lumen_common::dom::ElementState::PLAYING, on);
            Ok(())
        })
    });
    // The states of a media element that selectors ask for.
    def!("states", |sh,
                    ctx: Ctx<'js>,
                    raw: u32,
                    names: Vec<String>|
     -> Result<()> {
        sh.with_doc_mut(|d| {
            let id = crate::natives::node(&ctx, d, raw)?;
            d.set_custom_states(id, names.into_iter().map(Into::into).collect());
            Ok(())
        })
    });
    def!("pictureAllowed", |sh| -> bool {
        let policy = sh.with_doc(|d| {
            let policy = d.security.as_ref().map(|s| &s.policy);
            policy.and_then(|p| p.allows_feature("picture-in-picture"))
        });
        policy.unwrap_or(true)
    });
    // A window for the video (its answer: `I.pictureNews`), or the end of it.
    def!("picture", |sh,
                     ctx: Ctx<'js>,
                     raw: Option<u32>|
     -> Result<bool> {
        let id = raw
            .map(|raw| sh.with_doc(|d| crate::natives::node(&ctx, d, raw)))
            .transpose()?;
        if id.is_some() {
            sh.consume_activation();
        }
        Ok(sh.host.borrow_mut().picture_in_picture(id))
    });
    def!("activated", |sh| -> bool {
        sh.may_play_sound() || crate::mstream::capturing(&sh)
    });
    // Encrypted media natives, built when the `eme` chunk first loads.
    def!("eme", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::eme::install(&ctx, &sh)
    });
    // Collect cycles now: finished elements hold players.
    def!("collect", |sh, ctx: Ctx<'js>| -> () {
        let _ = &sh;
        ctx.run_gc();
    });

    // Progressive resource: `create(element | null, url, video, crossOrigin | null)`.
    def!("create", |sh,
                    ctx: Ctx<'js>,
                    raw: Option<u32>,
                    url: String,
                    video: bool,
                    cross_origin: Option<String>|
     -> Result<Nullable<u32>> {
        let element = match raw {
            Some(raw) => Some(sh.with_doc(|d| node(&ctx, d, raw))?),
            None => None,
        };
        let Some(url) = sh.with_doc(|d| d.resolve_url(&url)) else {
            return Ok(Nullable(None));
        };
        let mut request = Request::from_client(url, Destination::Other, &sh.client());
        request.cache = CacheMode::NoStore;
        request.passive = true;
        request.amend_checks(|check| check.directive = Directive::MediaSrc);
        (request.mode, request.credentials) = match cross_origin.as_deref() {
            None => (Mode::NoCors, Credentials::Include),
            Some("use-credentials") => (Mode::Cors, Credentials::Include),
            Some(_) => (Mode::Cors, Credentials::SameOrigin),
        };
        let source = PlayerSource::Url {
            request,
            fetcher: sh.services.fetcher.clone(),
        };
        match sh.services.media.create_player(source, video) {
            Ok(player) => Ok(Nullable(Some(add_player(&sh, player, element)))),
            Err(_) => Ok(Nullable(None)),
        }
    });
    // MSE: bytes arrive through `append`.
    def!("createMse", |sh,
                       ctx: Ctx<'js>,
                       video: bool|
     -> Result<Nullable<u32>> {
        let _ = &ctx;
        match sh
            .services
            .media
            .create_player(PlayerSource::MediaSource, video)
        {
            Ok(player) => Ok(Nullable(Some(add_player(&sh, player, None)))),
            Err(_) => Ok(Nullable(None)),
        }
    });

    // `srcObject`: the tracks come with `streamTracks`.
    def!("createStream", |sh,
                          ctx: Ctx<'js>,
                          raw: u32,
                          video: bool|
     -> Result<Nullable<u32>> {
        let element = sh.with_doc(|d| node(&ctx, d, raw))?;
        let player = sh.services.media.create_player(PlayerSource::Stream, video);
        Ok(Nullable(
            player.ok().map(|p| add_player(&sh, p, Some(element))),
        ))
    });
    // The element came into the viewport, or left it.
    def!("seen", |sh, id: u32, seen: bool| -> () {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.seen = seen;
            slot.player.set_visible(seen && sh.visible.get());
        }
    });
    // Whether script may read what the player plays.
    def!("readable", |sh, id: u32| -> bool {
        let media = sh.media.borrow();
        media
            .players
            .get(&id)
            .is_none_or(|s| s.player.origin_clean())
    });
    // Track ids (`video` 0: none).
    def!("streamTracks", |sh,
                          id: u32,
                          video: u32,
                          audio: Vec<u32>|
     -> () {
        let video = crate::mstream::track(&sh, video);
        let audio = audio
            .iter()
            .filter_map(|&id| crate::mstream::track(&sh, id))
            .collect();
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.set_tracks(video, audio);
        }
    });

    def!("attachElement", |sh, id: u32, el: u32| -> Result<()> {
        let element = sh.with_doc(|d| {
            if (el as usize) < d.len() {
                Some(NodeId::from_index(el as usize))
            } else {
                None
            }
        });
        let Some(element) = element else {
            return Ok(());
        };
        let (surface, old) = {
            let mut media = sh.media.borrow_mut();
            let Some(slot) = media.players.get_mut(&id) else {
                return Ok(());
            };
            (slot.surface.clone(), slot.element.replace(element))
        };
        let mut host = sh.host.borrow_mut();
        if let Some(old) = old.filter(|&o| o != element) {
            host.media_surface_changed(old, None);
        }
        host.media_surface_changed(element, Some(surface));
        Ok(())
    });
    def!("detachElement", |sh, id: u32| -> Result<()> {
        let old = {
            let mut media = sh.media.borrow_mut();
            media.players.get_mut(&id).and_then(|s| s.element.take())
        };
        if let Some(old) = old {
            sh.host.borrow_mut().media_surface_changed(old, None);
        }
        Ok(())
    });
    def!("drop", |sh, id: u32| -> Result<()> {
        let slot = sh.media.borrow_mut().players.remove(&id);
        if let Some(slot) = slot
            && let Some(el) = slot.element
        {
            sh.host.borrow_mut().media_surface_changed(el, None);
        }
        Ok(())
    });

    // A WebVTT file: `[STYLE blocks, [id, text]…, ten numbers per cue]`.
    def!("vtt", |sh,
                 ctx: Ctx<'js>,
                 text: String|
     -> Result<Nullable<Array<'js>>> {
        let _ = &sh;
        let Some(file) = webvtt::parse(&text) else {
            return Ok(Nullable(None));
        };
        let mut texts = Vec::with_capacity(file.cues.len() * 2);
        let mut numbers = Vec::with_capacity(file.cues.len() * 10);
        for cue in file.cues {
            let s = cue.settings;
            numbers.extend([cue.start, cue.end]);
            numbers.extend([f64::from(s.vertical as u8), f64::from(u8::from(s.snap))]);
            numbers.extend([s.line.unwrap_or(f64::NAN), f64::from(s.line_align as u8)]);
            numbers.extend([
                s.position.unwrap_or(f64::NAN),
                f64::from(s.position_align as u8),
            ]);
            numbers.extend([s.size, f64::from(s.align as u8)]);
            texts.extend([cue.id, cue.text]);
        }
        let out = Array::new(ctx)?;
        out.set(0, file.styles)?;
        out.set(1, texts)?;
        out.set(2, numbers)?;
        Ok(Nullable(Some(out)))
    });
    // A cue's text: texts, times, `[tag, classes, value | null]` and `null`
    // where the last open tag ends.
    def!("cueNodes", |sh,
                      ctx: Ctx<'js>,
                      text: String|
     -> Result<Array<'js>> {
        let out = Array::new(ctx.clone())?;
        for (i, node) in webvtt::cue_nodes(&text, sh.services.html.as_ref())
            .into_iter()
            .enumerate()
        {
            match node {
                Node::Text(text) => out.set(i, text)?,
                Node::Time(time) => out.set(i, time)?,
                Node::Close => out.set(i, Value::new_null(ctx.clone()))?,
                Node::Open {
                    tag,
                    classes,
                    value,
                } => {
                    let element = Array::new(ctx.clone())?;
                    element.set(0, tag.name())?;
                    element.set(1, classes.join(" "))?;
                    element.set(2, Nullable(value))?;
                    out.set(i, element)?;
                }
            }
        }
        Ok(out)
    });
    // The cues on screen: nine numbers and a text for each.
    def!("cues", |sh,
                  ctx: Ctx<'js>,
                  raw: u32,
                  numbers: Vec<f64>,
                  texts: Vec<String>,
                  styles: Vec<String>,
                  now: f64,
                  on: bool|
     -> Result<()> {
        let cues = numbers
            .as_chunks::<9>()
            .0
            .iter()
            .zip(texts)
            .map(|(n, text)| ShownCue {
                settings: cue_settings(n),
                text,
                track: n[8] as u32,
            })
            .collect();
        let shown = Shown {
            cues,
            styles,
            now,
            on,
        };
        let element = sh.with_doc(|d| node(&ctx, d, raw))?;
        sh.host.borrow_mut().media_cues_changed(element, shown);
        Ok(())
    });

    def!("play", |sh, id: u32| -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.play();
        }
        Ok(())
    });
    def!("pause", |sh, id: u32| -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.pause();
        }
        Ok(())
    });
    def!("seek", |sh, id: u32, seconds: f64| -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.seek(seconds.max(0.0));
        }
        Ok(())
    });
    def!("volume", |sh,
                    id: u32,
                    volume: f64,
                    muted: bool|
     -> Result<()> {
        let mut media = sh.media.borrow_mut();
        let silent = media.muted;
        if let Some(slot) = media.players.get_mut(&id) {
            (slot.volume, slot.muted) = (volume.clamp(0.0, 1.0), muted);
            slot.player.set_volume(slot.volume, muted || silent);
        }
        Ok(())
    });
    def!("sink", |sh, id: u32, device: String| -> bool {
        let Some(sink) = crate::mstream::audio_sink(&sh, Some(device)) else {
            return false;
        };
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.set_sink(sink);
        }
        true
    });
    def!("rate", |sh, id: u32, rate: f64| -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.set_rate(rate);
        }
        Ok(())
    });
    def!("time", |sh, id: u32| -> f64 {
        sh.media
            .borrow()
            .players
            .get(&id)
            .map_or(0.0, |s| s.player.current_time())
    });
    def!("state", |sh,
                   ctx: Ctx<'js>,
                   id: u32|
     -> Result<Array<'js>> {
        let a = Array::new(ctx.clone())?;
        match sh.media.borrow().players.get(&id) {
            Some(slot) => {
                let st = slot.player.state();
                a.set(0, st.current_time)?;
                a.set(1, st.video_size.map_or(0.0, |(w, _)| f64::from(w)))?;
                a.set(2, st.video_size.map_or(0.0, |(_, h)| f64::from(h)))?;
                a.set(3, st.has_audio)?;
                a.set(4, st.frames_decoded)?;
                a.set(5, st.frames_dropped)?;
                a.set(6, st.frames_presented)?;
                a.set(7, st.audio_bytes_decoded as f64)?;
                a.set(8, st.video_bytes_decoded as f64)?;
            }
            None => {
                a.set(0, 0.0)?;
                a.set(3, false)?;
            }
        }
        Ok(a)
    });
    def!("buffered", |sh, id: u32| -> Vec<f64> {
        sh.media
            .borrow()
            .players
            .get(&id)
            .map_or_else(Vec::new, |s| flat(&s.player.state().buffered))
    });

    // --- MSE ------------------------------------------------------------------
    def!("addSb", |sh, id: u32, mime: String| -> Nullable<u32> {
        let sb = sh
            .media
            .borrow_mut()
            .players
            .get_mut(&id)
            .and_then(|s| s.player.add_source_buffer(&mime));
        Nullable(sb)
    });
    def!("removeSb", |sh, id: u32, sb: u32| -> () {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.remove_source_buffer(sb);
        }
    });
    def!("append", |sh,
                    ctx: Ctx<'js>,
                    id: u32,
                    sb: u32,
                    value: Value<'js>|
     -> Result<Object<'js>> {
        let bytes = js_bytes(value).ok_or_else(|| {
            rquickjs::Exception::throw_type(&ctx, "appendBuffer requires a BufferSource")
        })?;
        let result = {
            let mut media = sh.media.borrow_mut();
            let Some(slot) = media.players.get_mut(&id) else {
                return empty_append(&ctx);
            };
            slot.player.append(sb, &bytes)
        };
        let out = Object::new(ctx)?;
        match result {
            Ok(r) => {
                out.set("init", r.init_segment)?;
                out.set("duration", r.duration)?;
                out.set("offset", r.timestamp_offset)?;
                out.set("inside", r.in_segment)?;
                out.set("buffered", flat(&r.buffered))?;
            }
            Err(AppendError::QuotaExceeded) => {
                out.set("error", 1)?;
            }
            Err(AppendError::Decode(message)) => {
                out.set("error", 2)?;
                out.set("message", message)?;
            }
        }
        Ok(out)
    });
    def!("remove", |sh,
                    id: u32,
                    sb: u32,
                    start: f64,
                    end: f64|
     -> Vec<f64> {
        let ranges = sh
            .media
            .borrow_mut()
            .players
            .get_mut(&id)
            .map_or_else(Vec::new, |s| s.player.remove(sb, start, end));
        flat(&ranges)
    });
    def!("abortSb", |sh, id: u32, sb: u32| -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.reset_parser(sb);
        }
        Ok(())
    });
    def!("tsOffset", |sh,
                      id: u32,
                      sb: u32,
                      offset: f64|
     -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.set_timestamp_offset(sb, offset);
        }
        Ok(())
    });
    def!("sequence", |sh, id: u32, sb: u32, on: bool| -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.set_sequence(sb, on);
        }
        Ok(())
    });
    def!("window", |sh,
                    id: u32,
                    sb: u32,
                    start: f64,
                    end: f64|
     -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.set_append_window(sb, start, end);
        }
        Ok(())
    });
    def!("changeType", |sh, id: u32, sb: u32, mime: String| -> bool {
        sh.media
            .borrow_mut()
            .players
            .get_mut(&id)
            .is_some_and(|s| s.player.change_type(sb, &mime))
    });
    def!("sbBuffered", |sh, id: u32, sb: u32| -> Vec<f64> {
        sh.media
            .borrow()
            .players
            .get(&id)
            .map_or_else(Vec::new, |s| flat(&s.player.buffered(sb)))
    });
    def!("duration", |sh, id: u32, seconds: f64| -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.set_duration(seconds);
        }
        Ok(())
    });
    def!("eos", |sh, id: u32| -> Result<()> {
        if let Some(slot) = sh.media.borrow_mut().players.get_mut(&id) {
            slot.player.end_of_stream();
        }
        Ok(())
    });

    Ok(m)
}

fn empty_append<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
    out.set("init", false)?;
    out.set("offset", 0)?;
    out.set("buffered", Vec::<f64>::new())?;
    Ok(out)
}

/// Drain every player's events, in player creation order.
pub(crate) fn take_player_events(shared: &Shared) -> Vec<(u32, Vec<PlayerEvent>)> {
    let mut media = shared.media.borrow_mut();
    let mut ids: Vec<u32> = media.players.keys().copied().collect();
    ids.sort_unstable();
    let mut out = Vec::new();
    for id in ids {
        if let Some(slot) = media.players.get_mut(&id) {
            let events = slot.player.take_events();
            if !events.is_empty() {
                out.push((id, events));
            }
        }
    }
    out
}

/// Encode events as `[[tag, args…], …]` for `I.mediaEvents`.
pub(crate) fn events_to_js<'js>(ctx: &Ctx<'js>, events: &[PlayerEvent]) -> Result<Array<'js>> {
    let all = Array::new(ctx.clone())?;
    for (i, event) in events.iter().enumerate() {
        let e = Array::new(ctx.clone())?;
        match event {
            PlayerEvent::ReadyState(r) => {
                e.set(0, "ready")?;
                e.set(1, ready_index(*r))?;
            }
            PlayerEvent::Duration(d) => {
                e.set(0, "duration")?;
                e.set(1, *d)?;
            }
            PlayerEvent::VideoSize(w, h) => {
                e.set(0, "size")?;
                e.set(1, *w)?;
                e.set(2, *h)?;
            }
            PlayerEvent::Progress => e.set(0, "progress")?,
            PlayerEvent::Loaded => e.set(0, "loaded")?,
            PlayerEvent::Seeked => e.set(0, "seeked")?,
            PlayerEvent::Ended => e.set(0, "ended")?,
            PlayerEvent::Encrypted(kind, data) => {
                e.set(0, "encrypted")?;
                e.set(1, *kind)?;
                e.set(2, ArrayBuffer::new(ctx.clone(), data.clone())?)?;
            }
            PlayerEvent::WaitingForKey => e.set(0, "locked")?,
            PlayerEvent::Error(code, message) => {
                e.set(0, "error")?;
                e.set(1, error_index(*code))?;
                e.set(2, message.as_str())?;
            }
        }
        all.set(i, e)?;
    }
    Ok(all)
}

fn error_index(code: MediaErrorCode) -> u8 {
    match code {
        MediaErrorCode::Aborted => 1,
        MediaErrorCode::Network => 2,
        MediaErrorCode::Decode => 3,
        MediaErrorCode::SrcNotSupported => 4,
    }
}

/// The user muted the page, or lets it be heard again.
pub(crate) fn set_muted(shared: &Shared, muted: bool) {
    let mut media = shared.media.borrow_mut();
    media.muted = muted;
    for slot in media.players.values_mut() {
        slot.player.set_volume(slot.volume, slot.muted || muted);
    }
}

pub(crate) fn audible_now(shared: &Shared) -> bool {
    shared
        .media
        .borrow()
        .players
        .values()
        .any(|s| s.player.audible())
        || shared.audio.borrow().as_ref().is_some_and(|a| a.audible())
}

/// Record `audible`; returns `Some(new)` when it flipped.
pub(crate) fn audible_changed(shared: &Shared, audible: bool) -> Option<bool> {
    let mut media = shared.media.borrow_mut();
    let previous = std::mem::replace(&mut media.audible, audible);
    (previous != audible).then_some(audible)
}
