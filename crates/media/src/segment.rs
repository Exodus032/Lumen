//! Container-agnostic MSE segment parser: MP4 boxes or WebM EBML clusters.

use crate::mp4::fragment::{Append, Init};

/// Which demuxer backs a `SourceBuffer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Webm,
}

enum Inner {
    Mp4(crate::mp4::SegmentParser),
    Webm(crate::webm::SegmentParser),
}

/// Incremental segment parser for one `SourceBuffer`.
pub struct SegmentParser {
    inner: Inner,
    /// Added to every sample timestamp (seconds).
    pub timestamp_offset: f64,
    /// `[start, end)` in presentation seconds; samples outside are dropped.
    pub window: Option<(f64, f64)>,
}

impl SegmentParser {
    pub fn new(container: Container) -> SegmentParser {
        let inner = match container {
            Container::Mp4 => Inner::Mp4(crate::mp4::SegmentParser::new()),
            Container::Webm => Inner::Webm(crate::webm::SegmentParser::new()),
        };
        SegmentParser {
            inner,
            timestamp_offset: 0.0,
            window: None,
        }
    }

    pub fn container(&self) -> Container {
        match self.inner {
            Inner::Mp4(_) => Container::Mp4,
            Inner::Webm(_) => Container::Webm,
        }
    }

    /// Replace the parser with one for `container` (a `changeType` that stays
    /// inside the same track kind but switches containers).
    pub fn switch(&mut self, container: Container) {
        if self.container() != container {
            self.inner = match container {
                Container::Mp4 => Inner::Mp4(crate::mp4::SegmentParser::new()),
                Container::Webm => Inner::Webm(crate::webm::SegmentParser::new()),
            };
        }
    }

    pub fn init(&self) -> Option<&Init> {
        match &self.inner {
            Inner::Mp4(parser) => parser.init(),
            Inner::Webm(parser) => parser.init(),
        }
    }

    pub fn reset(&mut self) {
        match &mut self.inner {
            Inner::Mp4(parser) => parser.reset(),
            Inner::Webm(parser) => parser.reset(),
        }
    }

    pub fn clear_init(&mut self) {
        match &mut self.inner {
            Inner::Mp4(parser) => parser.clear_init(),
            Inner::Webm(parser) => parser.clear_init(),
        }
    }

    pub fn append(&mut self, bytes: &[u8]) -> Result<Append, String> {
        match &mut self.inner {
            Inner::Mp4(parser) => {
                parser.timestamp_offset = self.timestamp_offset;
                parser.window = self.window;
                parser.append(bytes)
            }
            Inner::Webm(parser) => {
                parser.timestamp_offset = self.timestamp_offset;
                parser.window = self.window;
                parser.append(bytes)
            }
        }
    }
}
