//! Rows for the `performance` implementation: resources, the navigation and
//! what the page engine reports ([`Vital`]).

use lumen_common::Url;
use lumen_common::msg::LoadKind;
use lumen_common::net::FetchTiming;
use lumen_common::script::Vital;
use rquickjs::{Array, Ctx, Result};

use crate::shared::{PerfResource, Shared, VitalRow};

/// Most rows kept for observers that come later (`buffered`).
const MAX_ROWS: usize = 350;
/// What Chrome counts for the headers of a response from the network.
const HEADER_SIZE: u64 = 300;

fn kind(vital: &Vital) -> u8 {
    match vital {
        Vital::LargestPaint { .. } => 1,
        Vital::LayoutShift { .. } => 2,
        Vital::LongTask { .. } => 4,
    }
}

/// Keep `entries`; their kinds (bits of [`kind`]).
pub(crate) fn record(sh: &Shared, entries: Vec<Vital>) -> u8 {
    let at = sh.since_origin(std::time::Instant::now());
    let mut rows = sh.vitals.borrow_mut();
    let mut kinds = 0;
    for vital in entries {
        kinds |= kind(&vital);
        if rows.len() >= MAX_ROWS {
            rows.pop_front();
        }
        let id = rows.back().map_or(1, |r| r.id + 1);
        rows.push_back(VitalRow { id, at, vital });
    }
    kinds
}

pub(crate) fn want(sh: &Shared, kinds: u8) {
    sh.vitals_wanted.set(sh.vitals_wanted.get() | kinds);
    if kinds & 2 != 0 {
        sh.host.borrow_mut().observe_layout_shifts();
    }
}

/// The rows after `after`: `[id, kind, …]`.
pub(crate) fn rows<'js>(ctx: &Ctx<'js>, sh: &Shared, after: f64) -> Result<Array<'js>> {
    let out = Array::new(ctx.clone())?;
    let rows = sh.vitals.borrow();
    for (i, r) in rows.iter().filter(|r| r.id as f64 > after).enumerate() {
        let row = Array::new(ctx.clone())?;
        row.set(0, r.id as f64)?;
        row.set(1, kind(&r.vital))?;
        row.set(2, r.at)?;
        match &r.vital {
            Vital::LargestPaint {
                element,
                size,
                image,
            } => {
                row.set(3, element.index() as u32)?;
                row.set(4, *size)?;
                row.set(5, *image)?;
            }
            Vital::LayoutShift {
                value,
                recent_input,
                sources,
            } => {
                row.set(3, *value)?;
                row.set(4, *recent_input)?;
                let list = Array::new(ctx.clone())?;
                for (k, s) in sources.iter().enumerate() {
                    let item = Array::new(ctx.clone())?;
                    item.set(0, s.node.index() as u32)?;
                    for (n, rect) in [s.before, s.after].into_iter().enumerate() {
                        for (m, v) in [rect.x, rect.y, rect.width, rect.height]
                            .into_iter()
                            .enumerate()
                        {
                            item.set(1 + n * 4 + m, v)?;
                        }
                    }
                    list.set(k, item)?;
                }
                row.set(5, list)?;
            }
            Vital::LongTask { start, duration } => {
                row.set(3, sh.since_origin(*start))?;
                row.set(4, duration.as_secs_f64() * 1000.0)?;
            }
        }
        out.set(i, row)?;
    }
    Ok(out)
}

/// `[protocol, requestStart, responseStart, status, contentType,
/// serverTiming, redirectCount]`.
fn fetch_row<'js>(ctx: &Ctx<'js>, sh: &Shared, f: &FetchTiming) -> Result<Array<'js>> {
    let row = Array::new(ctx.clone())?;
    row.set(0, f.protocol)?;
    row.set(1, sh.since_origin(f.request))?;
    row.set(2, sh.since_origin(f.response))?;
    row.set(3, f.status)?;
    // (The type alone, as in Chrome.)
    let kind = f.content_type.as_deref().unwrap_or("");
    row.set(4, kind.split(';').next().unwrap_or("").trim())?;
    row.set(5, f.server_timing.as_deref())?;
    row.set(6, f.redirects)?;
    Ok(row)
}

/// `[id, url, initiator, start, duration, transferSize, encodedBodySize,
/// decodedBodySize, fetch or null]`. Another origin's resource shows its
/// sizes and steps only when `Timing-Allow-Origin` lets this one see them.
pub(crate) fn resource_row<'js>(
    ctx: &Ctx<'js>,
    sh: &Shared,
    r: &PerfResource,
) -> Result<Array<'js>> {
    let origin = sh.with_doc(|d| d.origin());
    let own = Url::parse(&r.url).is_ok_and(|u| u.scheme() == "data" || u.origin() == origin);
    let allowed = own
        || r.fetch
            .as_ref()
            .and_then(|f| f.allow_origin.as_deref())
            .is_some_and(|list| {
                let origin = origin.ascii_serialization();
                list.split(',')
                    .map(str::trim)
                    .any(|o| o == "*" || o == origin)
            });
    let encoded = r
        .fetch
        .as_ref()
        .and_then(|f| f.encoded)
        .unwrap_or(r.encoded_body_size);
    let sizes = match (allowed, &r.fetch) {
        (true, Some(_)) => [encoded + HEADER_SIZE, encoded, r.decoded_body_size],
        (true, None) => [r.transfer_size, encoded, r.decoded_body_size],
        (false, _) => [0; 3],
    };
    let row = Array::new(ctx.clone())?;
    row.set(0, r.id as f64)?;
    row.set(1, &*r.url)?;
    row.set(2, &*r.initiator)?;
    row.set(3, r.start)?;
    row.set(4, r.duration)?;
    for (i, size) in sizes.into_iter().enumerate() {
        row.set(5 + i, size as f64)?;
    }
    let fetch = r.fetch.as_ref().filter(|_| allowed);
    row.set(8, fetch.map(|f| fetch_row(ctx, sh, f)).transpose()?)?;
    row.set(9, allowed)?;
    Ok(row)
}

/// `[type, responseEnd, status, transferSize, encodedBodySize,
/// decodedBodySize, fetch or null]`; `null` without a page engine.
pub(crate) fn navigation_row<'js>(ctx: &Ctx<'js>, sh: &Shared) -> Result<Option<Array<'js>>> {
    let Some(t) = sh.host.borrow().navigation_timing() else {
        return Ok(None);
    };
    let row = Array::new(ctx.clone())?;
    row.set(
        0,
        match t.kind {
            LoadKind::Reload | LoadKind::ScriptReload => "reload",
            LoadKind::Traverse => "back_forward",
            _ => "navigate",
        },
    )?;
    row.set(1, sh.since_origin(t.end))?;
    row.set(2, t.status)?;
    let encoded = t
        .fetch
        .as_ref()
        .and_then(|f| f.encoded)
        .unwrap_or(t.body_size);
    row.set(3, (encoded + HEADER_SIZE) as f64)?;
    row.set(4, encoded as f64)?;
    row.set(5, t.body_size as f64)?;
    let fetch = t.fetch.as_ref();
    row.set(6, fetch.map(|f| fetch_row(ctx, sh, f)).transpose()?)?;
    Ok(Some(row))
}
