//! When a WebGL context asks for the graphics card. (A process of its own:
//! the card's helper is the same for all of it.)

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};

use lumen_sandbox::Role;
use lumen_sandbox::broker::{Broker, Fallback};
use support::*;

/// Scripts that only ask what a context can do start no driver; the first
/// that draws does, and goes on in software when there is none.
#[test]
fn the_card_waits_for_the_first_drawing() {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let nothing = "no such program.exe".into();
    let broker = Broker::new(nothing, Role::Webgl, Fallback::Never, |_, _, _| {
        ASKED.fetch_add(1, Ordering::SeqCst);
    });
    lumen_gpu::isolate(broker);
    if !lumen_gpu::allowed() {
        // (A game has the screen.)
        return;
    }
    let mut f = fixture();
    f.run(
        "globalThis.c = document.createElement('canvas'); c.width = c.height = 4; \
         globalThis.gl = c.getContext('webgl'); \
         gl.clearColor(1, 0, 0, 1); gl.createTexture();",
    );
    let asked = f.eval(
        "[gl.getParameter(gl.MAX_TEXTURE_SIZE) > 0, gl.getSupportedExtensions().length > 0, \
          !!gl.getContextAttributes(), gl.drawingBufferWidth, \
          gl.getShaderPrecisionFormat(gl.FRAGMENT_SHADER, gl.HIGH_FLOAT).precision > 0].join()",
    );
    assert_eq!(asked, "true,true,true,4,true");
    assert_eq!(ASKED.load(Ordering::SeqCst), 0, "asked for nothing");
    f.run(
        "gl.clear(gl.COLOR_BUFFER_BIT); globalThis.o = new Uint8Array(4); \
         gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, o);",
    );
    assert_eq!(
        f.eval("o.join()"),
        "255,0,0,255",
        "the software goes on, with the state"
    );
    assert_eq!(ASKED.load(Ordering::SeqCst), 1);
}
