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
    fn JS_GetErrorInfo(ctx: *mut qjs::JSContext, value: qjs::JSValueConst) -> qjs::JSValue;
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

/// What the browser tells of an uncaught `value`, read without running code
/// of the page: `[text, file, line, column, frames, message]`. `text` is what
/// follows "Uncaught", undefined for an object that is no error; the place is
/// where the error was made or the value thrown (empty and 0: unknown).
pub(crate) fn info<'js>(value: &Value<'js>) -> Value<'js> {
    let ctx = value.ctx();
    // SAFETY: a live context and value; the result is a reference of ours.
    unsafe {
        let info = JS_GetErrorInfo(ctx.as_raw().as_ptr(), value.as_raw());
        Value::from_raw(ctx.clone(), info)
    }
}

/// The string at `index` of [`info`], if it is one and not empty.
fn part(value: &Value<'_>, index: usize) -> Option<String> {
    let info = info(value);
    let text = info.as_array()?.get::<Option<String>>(index).ok()??;
    (!text.is_empty()).then_some(text)
}

/// The frames of an error, a line each.
pub(crate) fn frames(value: &Value<'_>) -> Option<String> {
    part(value, 4)
}

/// The text of `value` for a message of the browser's own.
pub(crate) fn describe(value: &Value<'_>) -> String {
    text(value, false)
        .or_else(|| part(value, 0))
        .unwrap_or_else(|| "exception".to_owned())
}

/// The message of an error, or the text of another value.
pub(crate) fn message(value: &Value<'_>) -> String {
    text(value, false)
        .or_else(|| part(value, 5))
        .unwrap_or_else(|| describe(value))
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
