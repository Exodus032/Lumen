//! Web Audio against Chrome: every case of `fixtures/webaudio/cases.js` is
//! rendered through an `OfflineAudioContext` and compared with the samples
//! Chrome produced (`fixtures/webaudio/chrome.txt`, a subset of the frames).
//!
//! `LUMEN_AUDIO_DUMP_CASES=<file>` writes every rendered sample instead, for
//! a comparison over all frames; `LUMEN_AUDIO_CASES=<file>` then renders the
//! cases of another script.

mod support;

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::EngineServices;
use lumen_common::fakes::MapFetcher;
use lumen_common::script::ScriptService;
use lumen_script::ScriptEngine;
use support::*;

const CASES: &str = include_str!("fixtures/webaudio/cases.js");
const CHROME: &str = include_str!("fixtures/webaudio/chrome.txt");
/// Largest accepted difference per sample.
const TOLERANCE: f32 = 1e-4;
/// Cases Lumen is known to render differently, with the reason.
const KNOWN: &[(&str, &str)] = &[(
    "panner HRTF src1",
    "no head-related impulse responses: HRTF pans with equal power",
)];

/// The frames of a channel that `chrome.txt` keeps: the first ones (onsets,
/// state set-up) and a stride coprime to the 128-frame quantum.
///
/// To record it: load `cases.js` in Chrome from a secure origin and write,
/// per case, `name`, then per channel a tab, the length, a colon and the kept
/// samples separated by spaces.
fn kept(len: usize) -> impl Iterator<Item = usize> {
    (0..len).filter(|&i| i < 8 || i % 37 == 0)
}

fn fixture() -> Fixture {
    let host = Rc::new(RefCell::new(TestHost::new(doc())));
    let style = Arc::new(TestStyle::default());
    let fetcher = Arc::new(Recorder::new(MapFetcher::new()));
    let canvas = Arc::new(TestCanvas::default());
    let services = EngineServices {
        media: Arc::new(lumen_media::MediaEngine::new()),
        canvas: canvas.clone(),
        ..services(style.clone(), fetcher.clone())
    };
    let ctx = ScriptEngine::new().create_context(host.clone(), &services);
    Fixture {
        host,
        ctx,
        style,
        fetcher,
        canvas,
        services,
        pocket: pocket(),
    }
}

type Rendered = Result<Vec<Vec<f32>>, String>;

/// Render every case; each result is a list of channels or an error text.
fn render_all(cases: &str) -> Vec<(String, Rendered)> {
    let mut f = fixture();
    f.run(cases);
    // Results travel through an attribute: console lines are cut and
    // rate-limited.
    f.run(
        r#"globalThis.runCase = async at => {
             const [name, run] = AUDIO_CASES[at];
             let line;
             try {
               const out = await Promise.race([run(), new Promise((_, no) => setTimeout(() => no(new Error('timeout')), 10000))]);
               line = 'ok\t' + out.map(ch => Array.from(ch, v => String(v)).join(' ')).join('\t');
             } catch (e) { line = 'error\t' + e; }
             document.documentElement.setAttribute('data-case', at + '\t' + name + '\t' + line);
           };"#,
    );
    let count: usize = f.eval("AUDIO_CASES.length").parse().expect("case count");
    (0..count)
        .map(|at| {
            f.run(&format!("runCase({at})"));
            let prefix = format!("{at}\t");
            let read = |f: &Fixture| {
                let host = f.host.borrow();
                let root = host.doc.document_element()?;
                let text = host.doc.element(root)?.attr("data-case")?;
                text.strip_prefix(&prefix).map(str::to_owned)
            };
            f.pump_until(Duration::from_secs(20), |f| read(f).is_some());
            let line = read(&f).unwrap_or_else(|| panic!("case {at}: {:?}", f.errors()));
            let mut fields = line.split('\t');
            let name = fields.next().expect("case name").to_owned();
            let result = if fields.next() == Some("ok") {
                Ok(fields
                    .map(|ch| {
                        ch.split(' ')
                            .map(|v| v.parse().expect("sample"))
                            .collect()
                    })
                    .collect())
            } else {
                Err(fields.collect::<Vec<_>>().join(" "))
            };
            (name, result)
        })
        .collect()
}

/// `name \t channel lengths and kept samples` per line of `chrome.txt`.
fn chrome() -> HashMap<&'static str, Vec<(usize, Vec<f32>)>> {
    CHROME
        .lines()
        .map(|line| {
            let mut fields = line.split('\t');
            let name = fields.next().expect("case name");
            let channels = fields
                .map(|ch| {
                    let (len, values) = ch.split_once(':').expect("channel length");
                    let values = values
                        .split(' ')
                        .map(|v| v.parse().expect("sample"))
                        .collect();
                    (len.parse().expect("length"), values)
                })
                .collect();
            (name, channels)
        })
        .collect()
}

fn difference(got: &[Vec<f32>], want: &[(usize, Vec<f32>)]) -> Option<String> {
    if got.len() != want.len() {
        return Some(format!("{} channels, Chrome {}", got.len(), want.len()));
    }
    let mut worst = (0.0f32, 0, 0, 0.0, 0.0);
    for (c, (got, (len, want))) in got.iter().zip(want).enumerate() {
        if got.len() != *len {
            return Some(format!("channel {c}: {} frames, Chrome {len}", got.len()));
        }
        for (i, want) in kept(*len).zip(want) {
            let diff = (got[i] - want).abs();
            if diff.is_nan() || diff > worst.0 {
                worst = (diff, c, i, got[i], *want);
                if diff.is_nan() {
                    break;
                }
            }
        }
    }
    let (diff, c, i, got, want) = worst;
    (diff.is_nan() || diff > TOLERANCE)
        .then(|| format!("channel {c} frame {i}: {got}, Chrome {want} (off by {diff})"))
}

/// The page's lines (`data-lines`) against Chrome's.
fn compare_lines(f: &Fixture, want: &str) {
    let host = f.host.borrow();
    let root = host.doc.document_element().expect("root");
    let got = host.doc.element(root).and_then(|e| e.attr("data-lines"));
    let got = got.unwrap_or_else(|| panic!("no result: {:?}", f.errors()));
    let differences: Vec<String> = got
        .lines()
        .zip(want.lines())
        .filter(|(got, want)| got != want)
        .map(|(got, want)| format!("lumen  {got}\nchrome {want}"))
        .collect();
    assert!(differences.is_empty(), "\n{}", differences.join("\n"));
    assert_eq!(got.lines().count(), want.lines().count());
}

/// Channel settings and their limits, parameter ranges, errors and filter
/// responses of every node type.
#[test]
fn node_surface_matches_chrome() {
    let mut f = fixture();
    f.run(&format!(
        "document.documentElement.setAttribute('data-lines', {})",
        include_str!("fixtures/webaudio/surface.js").trim_end()
    ));
    compare_lines(&f, include_str!("fixtures/webaudio/surface.txt"));
}

/// Suspending offline renders, and parameter values while they run.
#[test]
fn suspended_renders_match_chrome() {
    let mut f = fixture();
    f.run(&format!(
        "{}.catch(e => 'failed ' + e).then(r => {{ document.documentElement.setAttribute('data-lines', r); console.log('done'); }})",
        include_str!("fixtures/webaudio/timeline.js").trim_end()
    ));
    f.pump_until(Duration::from_secs(20), |f| {
        f.host.borrow().logs().iter().any(|l| l == "done")
    });
    compare_lines(&f, include_str!("fixtures/webaudio/timeline.txt"));
}

#[test]
fn offline_rendering_matches_chrome() {
    if let Some(path) = std::env::var_os("LUMEN_AUDIO_DUMP_CASES") {
        let other = std::env::var_os("LUMEN_AUDIO_CASES")
            .map(|p| std::fs::read_to_string(p).expect("read the cases"));
        let results = render_all(other.as_deref().unwrap_or(CASES));
        let mut out = String::new();
        for (name, result) in &results {
            let _ = match result {
                Ok(channels) => {
                    let _ = write!(out, "{name}");
                    for ch in channels {
                        let values: Vec<String> = ch.iter().map(f32::to_string).collect();
                        let _ = write!(out, "\t{}", values.join(" "));
                    }
                    writeln!(out)
                }
                Err(e) => writeln!(out, "{name}\terror {e}"),
            };
        }
        std::fs::write(path, out).expect("write the dump");
        return;
    }
    let results = render_all(CASES);
    let chrome = chrome();
    assert_eq!(results.len(), chrome.len(), "case list and chrome.txt differ");
    let mut failures = String::new();
    let mut count = 0;
    for (name, result) in &results {
        let want = chrome
            .get(name.as_str())
            .unwrap_or_else(|| panic!("no Chrome samples for '{name}'"));
        let problem = match result {
            Ok(got) => difference(got, want),
            Err(e) => Some(e.clone()),
        };
        let known = KNOWN.iter().find(|(n, _)| n == name);
        match (problem, known) {
            (Some(problem), None) => {
                count += 1;
                let _ = writeln!(failures, "{name}: {problem}");
            }
            (None, Some((_, why))) => {
                count += 1;
                let _ = writeln!(failures, "{name}: matches now; drop it from KNOWN ({why})");
            }
            _ => {}
        }
    }
    assert!(count == 0, "{count} of {} cases:\n{failures}", results.len());
}
