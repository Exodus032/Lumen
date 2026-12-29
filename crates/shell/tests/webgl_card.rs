//! WebGL on the graphics card, in the helper process of the real program: a
//! page outlives the driver, and sees what a page in Chromium sees then.
//! (Where there is no card, nothing here has anything to do.)
#![cfg(windows)]

mod support;

use std::time::Duration;

use lumen_sandbox::broker::Broker;
use support::Page;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

const PAGE: &str = "<!doctype html><canvas id=c width=8 height=8></canvas><script>
const log = [], g = c.getContext('webgl');
c.addEventListener('webglcontextlost', e => { log.push('lost', g.isContextLost(), g.getError()); if (window.keep) e.preventDefault(); });
c.addEventListener('webglcontextrestored', () => log.push('restored', g.getError()));
function triangle(colour) {
  const made = (type, code) => { const s = g.createShader(type); g.shaderSource(s, code); g.compileShader(s); return s; };
  const p = g.createProgram();
  g.attachShader(p, made(g.VERTEX_SHADER, 'attribute vec2 a; void main() { gl_Position = vec4(a, 0, 1); }'));
  g.attachShader(p, made(g.FRAGMENT_SHADER, 'precision mediump float; void main() { gl_FragColor = vec4(' + colour + ', 1); }'));
  g.linkProgram(p); g.useProgram(p);
  g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer());
  g.bufferData(g.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), g.STATIC_DRAW);
  g.enableVertexAttribArray(0); g.vertexAttribPointer(0, 2, g.FLOAT, false, 0, 0);
  g.drawArrays(g.TRIANGLES, 0, 3);
  const out = new Uint8Array(4); g.readPixels(4, 4, 1, 1, g.RGBA, g.UNSIGNED_BYTE, out);
  return out.join();
}
const until = async done => { for (let i = 0; i < 1000 && !done(); i++) await new Promise(r => setTimeout(r, 5)); };
</script>";

fn webgl() -> &'static Broker {
    &lumen_shell::isolate::start(env!("CARGO_BIN_EXE_lumen").into()).webgl
}

/// As a fault in the driver would; `false`: no driver runs. (Not while it
/// works for the page: that would be the page's fault.)
fn end() -> bool {
    std::thread::sleep(Duration::from_millis(500));
    let Some(id) = webgl().process_id() else {
        return false;
    };
    // SAFETY: a process this test started.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, id);
        assert!(!process.is_null() && TerminateProcess(process, 1) != 0);
        CloseHandle(process);
    }
    while webgl().process_id().is_some() {
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

#[test]
fn a_page_outlives_the_driver() {
    let page = Page::open(PAGE);
    assert_eq!(page.run("return triangle('1, 0, 0')"), "255,0,0,255");
    page.eval("window.keep = 1");
    if !end() {
        return;
    }
    // Who asks for it gets a new context.
    assert_eq!(
        page.run(
            "await until(() => { g.clear(g.COLOR_BUFFER_BIT); g.readPixels(0, 0, 1, 1, g.RGBA, g.UNSIGNED_BYTE, new Uint8Array(4)); return log.length > 4; });
             return log + ';' + g.isContextLost() + ';' + triangle('0, 1, 0')"
        ),
        "lost,true,37442,restored,0;false;0,255,0,255"
    );
    page.eval("window.keep = log.length = 0");
    // Who does not stays without; a new canvas works.
    assert!(end(), "the restored context is on the card again");
    assert_eq!(
        page.run(
            "await until(() => { g.flush(); g.readPixels(0, 0, 1, 1, g.RGBA, g.UNSIGNED_BYTE, new Uint8Array(4)); return log.length > 2; });
             await new Promise(r => setTimeout(r, 200));
             const other = document.createElement('canvas').getContext('webgl');
             other.clearColor(0, 0, 1, 1); other.clear(other.COLOR_BUFFER_BIT);
             const out = new Uint8Array(4); other.readPixels(0, 0, 1, 1, other.RGBA, other.UNSIGNED_BYTE, out);
             return log + ';' + g.isContextLost() + ';' + out"
        ),
        "lost,true,37442;true;0,0,255,255"
    );
    page.close();
    // The driver's memory goes with the last context.
    let ended = (0..300).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        webgl().process_id().is_none()
    });
    assert!(ended, "the helper stays without a context");
}
