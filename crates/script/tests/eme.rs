//! Encrypted Media Extensions with `org.w3.clearkey`. The `.txt` files hold
//! Chromium's results of the scripts.

mod support;

use std::time::Duration;

use lumen_common::media::{PlayerEvent, ReadyState};
use support::*;

/// What the async function `script` gives.
fn answer(f: &mut Fixture, script: &str) -> String {
    f.run(&format!(
        "var answer; ({}).then(v => {{ answer = '=' + v; }}, e => {{ answer = '!' + e + e.stack; }});",
        script.trim().trim_end_matches(';')
    ));
    for _ in 0..200 {
        f.pump_until(Duration::from_millis(20), |_| false);
        if f.eval("typeof answer") != "string" {
            continue;
        }
        // (Long values come out shortened.)
        let length: usize = f.eval("answer.length").parse().expect("length");
        let parts = (1..length).step_by(400);
        return parts
            .map(|at| f.eval(&format!("answer.slice({at}, {at} + 400)")))
            .collect();
    }
    panic!("no answer: {:?}", f.errors());
}

fn same(script: &str, expected: &str) {
    let media = FakeMedia::new();
    *media.codecs.lock().unwrap() = vec![
        "vp8",
        "vp9",
        "vp09.00.10.08",
        "av01.0.04M.08",
        "hvc1.1.6.L93.B0",
        "opus",
        "vorbis",
        "flac",
        "mp4a.40.5",
    ];
    let mut f = media_fixture(media);
    // (Session ids are random.)
    let script = script.trim();
    let ids = format!("{script}.then(v => v.replace(/\\b[0-9A-F]{{16}}\\b/g, 'ID'))");
    let got = answer(&mut f, &ids);
    let list = |text: &str| text.trim().lines().map(str::to_owned).collect::<Vec<_>>();
    let (got, expected) = (list(&got), list(expected));
    let lines = expected.iter().enumerate();
    let wrong = lines.filter(|(i, line)| got.get(*i) != Some(line));
    let wrong: Vec<_> = wrong.map(|(i, line)| (i + 1, got.get(i), line)).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(got.len(), expected.len());
}

#[test]
fn configurations_are_selected_as_in_chromium() {
    same(
        include_str!("data/eme_configurations.js"),
        include_str!("data/eme_configurations.txt"),
    );
}

#[test]
fn objects_and_sessions_work_as_in_chromium() {
    same(
        include_str!("data/eme_objects.js"),
        include_str!("data/eme_objects.txt"),
    );
}

const ACCESS: &str = "navigator.requestMediaKeySystemAccess('org.w3.clearkey', [{ initDataTypes: ['cenc'], videoCapabilities: [{ contentType: 'video/mp4; codecs=\"avc1.42E01E\"' }] }])";

/// The player says what it needs and gets the keys of its element, also a
/// later one.
#[test]
fn elements_give_their_keys_to_the_player() {
    let media = FakeMedia::new();
    media.auto(vec![
        PlayerEvent::Encrypted("cenc", vec![1, 2, 3]),
        PlayerEvent::ReadyState(ReadyState::HaveMetadata),
        PlayerEvent::WaitingForKey,
    ]);
    let mut f = media_fixture(media.clone());
    f.run(
        "var log = [], v = document.getElementById('v');
         v.onencrypted = e => log.push(e.type + e.initDataType + new Uint8Array(e.initData) + e.isTrusted + (e instanceof MediaEncryptedEvent));
         v.addEventListener('waitingforkey', e => log.push(e.type)); v.load();",
    );
    f.pump_until(Duration::from_millis(50), |_| false);
    assert_eq!(
        f.eval("log.join(' ')"),
        "encryptedcenc1,2,3truetrue waitingforkey"
    );
    let script = format!(
        "(async () => {{
           const keys = await (await {ACCESS}).createMediaKeys(); await v.setMediaKeys(keys);
           globalThis.s = keys.createSession(); await s.generateRequest('webm', new Uint8Array([97, 98]));
           await s.update(new TextEncoder().encode('{{\"keys\":[{{\"kty\":\"oct\",\"kid\":\"YWI\",\"k\":\"MDEyMzQ1Njc4OWFiY2RlZg\"}}]}}'));
         }})()"
    );
    answer(&mut f, &script);
    let first = media.player(media.count() - 1);
    let keys = first.keys.lock().unwrap().clone().expect("keys");
    assert_eq!(keys.get(b"ab"), Some(*b"0123456789abcdef"));
    f.run("v.src = 'other.mp4'");
    f.pump_until(Duration::from_millis(50), |_| false);
    let next = media.player(media.count() - 1);
    assert!(next.keys.lock().unwrap().is_some(), "the next resource");
    answer(&mut f, "s.close()");
    assert!(!keys.contains(b"ab"));
    let refused = answer(
        &mut f,
        "v.setMediaKeys(null).then(() => 'gone', e => e.name)",
    );
    assert_eq!(refused, "InvalidStateError", "a player keeps its keys");
    answer(
        &mut f,
        "(async () => { v.removeAttribute('src'); v.load(); await v.setMediaKeys(null); })()",
    );
    assert_eq!(f.eval("v.mediaKeys"), "null");
}

/// `Permissions-Policy` takes it away; insecure documents never had it.
#[test]
fn documents_need_the_policy_and_a_secure_origin() {
    use lumen_common::security::{DocSecurity, PermissionsPolicy};
    let page = |url: &str, policy: Option<&str>| {
        let mut doc = media_doc();
        doc.url = lumen_common::Url::parse(url).expect("url");
        let mut security = DocSecurity::of_url(&doc.url);
        security.policy = PermissionsPolicy::top_level(&security.origin, policy);
        doc.security = Some(Box::new(security));
        fixture_with_media(doc, FakeMedia::new())
    };
    let mut f = page("https://example.com/", Some("encrypted-media=()"));
    assert_eq!(
        answer(&mut f, &format!("{ACCESS}.catch(String)")),
        "SecurityError: Failed to execute 'requestMediaKeySystemAccess' on 'Navigator': requestMediaKeySystemAccess is disabled by permissions policy."
    );
    let mut f = page("http://example.com/", None);
    let names = "[navigator.requestMediaKeySystemAccess, window.MediaKeys, HTMLMediaElement.prototype.setMediaKeys, window.MediaEncryptedEvent].map(v => typeof v).join()";
    assert_eq!(f.eval(names), "undefined,undefined,undefined,function");
}
