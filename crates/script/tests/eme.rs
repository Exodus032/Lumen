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
        if f.eval("typeof answer") == "string" {
            return f.eval("answer").split_off(1);
        }
    }
    panic!("no answer: {:?}", f.errors());
}

fn same(script: &str, expected: &str) {
    let media = FakeMedia::new();
    *media.codecs.lock().unwrap() = vec![
        "vp8", "vp9", "vp09.00.10.08", "av01.0.04M.08", "hvc1.1.6.L93.B0", "opus", "vorbis",
        "flac", "mp4a.40.5",
    ];
    let mut f = media_fixture(media);
    let got = answer(&mut f, script);
    let list = |text: &str| text.trim().lines().map(str::to_owned).collect::<Vec<_>>();
    let (got, expected) = (list(&got), list(expected));
    for (i, line) in expected.iter().enumerate() {
        assert_eq!(got.get(i), Some(line), "line {}", i + 1);
    }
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
    assert_eq!(f.eval("log.join(' ')"), "encryptedcenc1,2,3truetrue waitingforkey");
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
    let refused = answer(&mut f, "v.setMediaKeys(null).then(() => 'gone', e => e.name)");
    assert_eq!(refused, "InvalidStateError", "a player keeps its keys");
    answer(&mut f, "(async () => { v.removeAttribute('src'); v.load(); await v.setMediaKeys(null); })()");
    assert_eq!(f.eval("v.mediaKeys"), "null");
}
