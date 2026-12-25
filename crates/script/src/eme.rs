//! Encrypted Media Extensions natives (`M.eme()`, built when the `eme` chunk
//! first loads): the keys of the page's `MediaKeys` objects, by id. The API
//! and the Clear Key messages are in `eme.js`; players decrypt with the keys.

use std::rc::Rc;
use std::sync::Arc;

use lumen_common::media::ContentKeys;
use rquickjs::{Ctx, Function, Object, Result, Value};

use crate::natives::js_bytes;
use crate::shared::Shared;

pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let e = crate::natives::private_object(ctx)?;
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            e.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
    }

    // Whether the permissions policy lets the document play encrypted media.
    def!("allowed", |sh| -> bool {
        let policy = sh.with_doc(|d| {
            let policy = d.security.as_ref().map(|s| &s.policy);
            policy.and_then(|p| p.allows_feature("encrypted-media"))
        });
        policy.unwrap_or(true)
    });
    def!("create", |sh| -> u32 {
        let mut media = sh.media.borrow_mut();
        media.last_keys += 1;
        let id = media.last_keys;
        media.keys.insert(id, Arc::default());
        id
    });
    // (A player that uses them keeps them.)
    def!("drop", |sh, id: u32| -> () {
        sh.media.borrow_mut().keys.remove(&id);
    });
    def!("insert", |sh,
                    id: u32,
                    session: u32,
                    key_id: Value<'js>,
                    key: Value<'js>|
     -> () {
        let (key_id, key) = (js_bytes(key_id), js_bytes(key));
        if let (Some(keys), Some(key_id), Some(Ok(key))) = (
            sh.media.borrow().keys.get(&id),
            key_id,
            key.map(<[u8; 16]>::try_from),
        ) {
            keys.insert(session, &key_id, key);
        }
    });
    def!("close", |sh, id: u32, session: u32| -> () {
        if let Some(keys) = sh.media.borrow().keys.get(&id) {
            keys.close(session);
        }
    });
    // The player decrypts with these keys (0: with none).
    def!("attach", |sh, player: u32, id: u32| -> () {
        let mut media = sh.media.borrow_mut();
        let keys: Option<Arc<ContentKeys>> = media.keys.get(&id).cloned();
        if let Some(slot) = media.players.get_mut(&player) {
            slot.player.set_keys(keys);
        }
    });
    Ok(e)
}
