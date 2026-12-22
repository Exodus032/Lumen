//! HTML "muted errors": what goes wrong in a script of another origin that
//! CORS does not share stays unknown to the page. The engine marks the
//! errors where they are made (`JS_MuteScript`, see `README-patch.md` of
//! `rquickjs-sys`), out of reach of the page's changes to built-ins.

#![allow(unsafe_code)]

use std::ffi::{CString, c_char};

use rquickjs::{Ctx, Value, qjs};

unsafe extern "C" {
    fn JS_MuteScript(ctx: *mut qjs::JSContext, file: *const c_char) -> bool;
    fn JS_IsMutedError(value: qjs::JSValueConst) -> bool;
    fn JS_GetMutedErrorStack(ctx: *mut qjs::JSContext, value: qjs::JSValueConst) -> qjs::JSValue;
}

/// Mute the errors of the script evaluated as `file`, also later ones.
pub(crate) fn mute(ctx: &Ctx<'_>, file: &str) -> rquickjs::Result<()> {
    let file = CString::new(file)?;
    // SAFETY: a live context and a NUL-terminated string, which is copied.
    if unsafe { JS_MuteScript(ctx.as_raw().as_ptr(), file.as_ptr()) } {
        Ok(())
    } else {
        Err(rquickjs::Error::Exception)
    }
}

/// What the console shows of `value` if the page must not see it: a muted
/// error, or whatever a muted script threw (`thrown`; a primitive carries no
/// mark). Runs no code of the page, whose built-ins would receive it.
pub(crate) fn text(value: &Value<'_>, thrown: bool) -> Option<String> {
    // SAFETY: a live value; the call only reads a flag of it.
    let muted = unsafe { JS_IsMutedError(value.as_raw()) };
    if !muted && !thrown {
        return None;
    }
    let ctx = value.ctx();
    // SAFETY: a live context and value; the result is a reference of ours.
    let stack = unsafe {
        let stack = JS_GetMutedErrorStack(ctx.as_raw().as_ptr(), value.as_raw());
        Value::from_raw(ctx.clone(), stack)
    };
    let shown = stack.as_string().or(value.as_string());
    let shown = shown.and_then(|s| s.to_string().ok());
    // The message and the first frames.
    let shown = shown.map(|s| s.lines().take(7).collect::<Vec<_>>().join("\n"));
    Some(shown.unwrap_or_else(|| "Script error.".to_owned()))
}
