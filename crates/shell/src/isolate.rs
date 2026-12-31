//! Decoders of untrusted data in processes without rights (lumen-sandbox):
//! which conversation goes where.
//!
//! What a page sends is taken apart by a lot of code: Windows' decoders for
//! H.264, HEVC, VP9, AAC and Opus, its PDF renderer, the AV1 decoder with its
//! assembly. A fault there would otherwise be a fault in the process that has
//! the user's cookies and files. So that code (and the raster picture and web
//! font decoders) runs in helper processes, one each for pictures and fonts,
//! for sound and video, for video on the graphics card, for WebGL there, and for
//! PDF, which start when first needed and end when idle.

use std::path::PathBuf;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::OnceLock;

use lumen_common::image::ImageDecoder;
#[cfg(windows)]
use lumen_sandbox::{
    Role,
    broker::{self, Broker, Fallback},
    channel::Answerer,
    question,
};

/// `0` decodes everything in the browser process, `force` nothing where no
/// helper starts. (Otherwise that is done in the browser process then, and
/// Lumen says so.)
pub const SWITCH: &str = "LUMEN_ISOLATE";

pub fn wanted() -> bool {
    std::env::var_os(SWITCH).is_none_or(|v| v != "0")
}

fn forced() -> bool {
    std::env::var_os(SWITCH).is_some_and(|v| v == "force")
}

/// No helper starts: the shell and the pages' consoles say what follows.
#[cfg(windows)]
fn failed(role: Role, here: bool, why: &std::io::Error) {
    let what = match role {
        // (The others decode video, too.)
        Role::Video => return,
        // (The software draws then.)
        Role::Webgl => return,
        Role::Pictures => "Pictures and compressed fonts",
        Role::Media => "Sound and video",
        Role::Pdf => "PDF files",
        Role::Site => "Pages",
    };
    let follows = if here {
        "are decoded without protection"
    } else {
        "are not decoded"
    };
    lumen_common::trouble::report(format!(
        "{what} {follows}: Lumen's helper process does not start ({why})"
    ));
}

/// The picture decoder for `EngineServices::images`. When [`wanted`], it and
/// all the others are in helpers (`program`: Lumen's executable) from now on.
pub fn images(program: impl Into<PathBuf>) -> Arc<dyn ImageDecoder> {
    #[cfg(windows)]
    if wanted() {
        return start(program.into()).images.clone();
    }
    let _ = program;
    Arc::new(lumen_paint::ImageCodec::new())
}

/// The helper processes of this browser.
#[cfg(windows)]
pub struct Decoders {
    pub images: Arc<dyn ImageDecoder>,
    pub pictures: Arc<Broker>,
    pub media: Arc<Broker>,
    pub video: Arc<Broker>,
    pub webgl: Arc<Broker>,
    pub pdf: Arc<Broker>,
}

#[cfg(windows)]
static DECODERS: OnceLock<Decoders> = OnceLock::new();

/// Those there are, if helpers are used.
#[cfg(windows)]
pub fn running() -> Option<&'static Decoders> {
    DECODERS.get()
}

/// From now on `program` (Lumen itself) decodes, in helpers. No process
/// starts before there is something to do.
#[cfg(windows)]
pub fn start(program: PathBuf) -> &'static Decoders {
    DECODERS.get_or_init(|| {
        let fallback = if forced() {
            Fallback::Never
        } else {
            Fallback::Here
        };
        let [pictures, media, pdf] = [Role::Pictures, Role::Media, Role::Pdf]
            .map(|role| Broker::new(program.clone(), role, fallback, failed));
        lumen_text::webfont::isolate(pictures.clone());
        // (Without it there is no video on the graphics card: `Role::Media`
        // decodes it then, never this process.)
        let video = Broker::new(program.clone(), Role::Video, Fallback::Never, failed);
        lumen_media::remote::isolate(media.clone(), video.clone(), pdf.clone());
        // (Never here: without it the software draws.)
        let webgl = Broker::new(program.clone(), Role::Webgl, Fallback::Never, failed);
        lumen_gpu::isolate(webgl.clone());
        Decoders {
            images: Arc::new(lumen_paint::remote::IsolatedImages::new(pictures.clone())),
            pictures,
            media,
            video,
            webgl,
            pdf,
        }
    })
}

/// The whole life of a helper process; `false` when this is the browser.
#[cfg(windows)]
pub fn run_helper(args: &[String]) -> bool {
    broker::run_helper(args, |role, to| {
        // (A site's process has pages, not a decoder: it starts more.)
        if role != Role::Site {
            lumen_memory::start_helper();
        }
        match role {
            Role::Pictures => pictures(to),
            Role::Webgl => lumen_gpu::serve(to),
            Role::Media | Role::Video | Role::Pdf => lumen_media::remote::serve(to),
            Role::Site => crate::site_processes::serve(to),
        }
    })
}

#[cfg(windows)]
fn pictures(mut to: Answerer) {
    // (Any error is the browser hanging up.)
    while let Ok((tag, data)) = to.question() {
        let answered = match tag {
            question::PICTURE => lumen_paint::remote::answer(&data, &mut to),
            question::PICTURE_SIZE => lumen_paint::remote::answer_size(&data, &mut to),
            question::FONT => lumen_text::webfont::answer(data, &mut to),
            _ => return,
        };
        if answered.is_err() {
            return;
        }
    }
}
