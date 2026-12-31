//! Picture-in-picture: the small window with one video that stays on top.
//!
//! It takes the pictures from the video itself, so it goes on when the page
//! is out of sight. Its controls show while the pointer is over it: play or
//! pause, close, and back to the page.

use std::rc::Rc;
use std::time::{Duration, Instant};

use lumen_common::display::Rasterizer;
use lumen_common::display::{
    CornerRadii, DisplayItem, DisplayList, FrameBufferMut, Icon, RasterParams,
};
use lumen_common::geom::{Point, Rect};
use lumen_common::msg::{PictureInPicture, PictureInPictureNews, TabId, WindowPlace};
use lumen_common::style::{Color, LengthPercentage, ObjectFit};
use lumen_common::text::TextSystem;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::window::{ResizeDirection, Window, WindowId, WindowLevel};

use crate::sys;

/// Smallest width, CSS px.
const LEAST: f32 = 208.0;
/// Its first width: this part of the screen's, within these CSS px.
const PART: f32 = 0.25;
const FIRST: (f32, f32) = (240.0, 640.0);
/// To the edges of the screen.
const MARGIN: f32 = 16.0;
/// Where a press resizes the window instead of moving it.
const EDGE: f32 = 8.0;
const BUTTON: f32 = 32.0;
const PLAY: f32 = 48.0;
const GAP: f32 = 8.0;
/// Between two looks for a new picture while the video plays, and while not.
const LOOK: (Duration, Duration) = (Duration::from_millis(12), Duration::from_millis(250));

/// What there is to press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Play,
    Close,
    /// Back to the page.
    Return,
}

/// What the user wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wish {
    TogglePlay,
    Close,
    Return,
    /// It has another size now.
    Resized,
}

fn place(part: Part, (width, height): (f32, f32)) -> Rect {
    match part {
        Part::Play => Rect::new((width - PLAY) / 2.0, (height - PLAY) / 2.0, PLAY, PLAY),
        Part::Close => Rect::new(width - GAP - BUTTON, GAP, BUTTON, BUTTON),
        Part::Return => Rect::new(GAP, GAP, BUTTON, BUTTON),
    }
}

fn part_at(at: Point, size: (f32, f32)) -> Option<Part> {
    [Part::Close, Part::Return, Part::Play]
        .into_iter()
        .find(|&part| place(part, size).contains(at))
}

fn edge_at(at: Point, (width, height): (f32, f32)) -> Option<ResizeDirection> {
    let (left, right) = (at.x < EDGE, at.x >= width - EDGE);
    let (top, bottom) = (at.y < EDGE, at.y >= height - EDGE);
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (_, true, true, _) => ResizeDirection::NorthEast,
        (true, _, _, true) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::West,
        (_, true, ..) => ResizeDirection::East,
        (_, _, true, _) => ResizeDirection::North,
        (_, _, _, true) => ResizeDirection::South,
        _ => return None,
    })
}

/// Its first size (CSS px) for a video of `video` on a screen as wide as
/// `screen`.
fn first_size(video: (u32, u32), screen: f32) -> (f32, f32) {
    let ratio = video.1.max(1) as f32 / video.0.max(1) as f32;
    let width = (screen * PART).clamp(FIRST.0, FIRST.1);
    // (An upright video is as high as another is wide.)
    let width = width.min(width / ratio).max(LEAST);
    (width.round(), (width * ratio).round().max(1.0))
}

/// What it shows, over a black ground.
fn list(
    video: &PictureInPicture,
    size: (f32, f32),
    scale: f32,
    controls: Option<Option<Part>>,
) -> DisplayList {
    let all = Rect::new(0.0, 0.0, size.0, size.1);
    let mut items = Vec::new();
    let device = |v: f32| (v * scale).ceil() as u32;
    video.surface.shown_at(device(size.0), device(size.1));
    if let Some(image) = video.surface.current_frame() {
        let middle = LengthPercentage::Percent(0.5);
        items.push(DisplayItem::Image {
            rect: all,
            image,
            fit: ObjectFit::Contain,
            position: (middle, middle),
            opacity: 1.0,
        });
    }
    if let Some(hot) = controls {
        let fill = |rect, color, radius| DisplayItem::Rect {
            rect,
            color,
            radii: CornerRadii::uniform(radius),
        };
        items.push(fill(all, Color::rgba(0, 0, 0, 96), 0.0));
        let paused = video.surface.controls().paused;
        for part in [Part::Play, Part::Close, Part::Return] {
            let rect = place(part, size);
            if hot == Some(part) {
                let light = Color::rgba(255, 255, 255, 40);
                items.push(fill(rect, light, rect.width / 2.0));
            }
            let (icon, side) = match part {
                Part::Play if paused => (Icon::Play, 24.0),
                Part::Play => (Icon::Pause, 24.0),
                Part::Close => (Icon::Close, 12.0),
                Part::Return => (Icon::Return, 16.0),
            };
            let inset = (rect.width - side) / 2.0;
            items.push(DisplayItem::Icon {
                rect: Rect::new(rect.x + inset, rect.y + inset, side, side),
                icon,
                color: Color::rgba(255, 255, 255, 235),
            });
        }
    }
    DisplayList {
        items,
        background: Color::BLACK,
        ..DisplayList::default()
    }
}

pub struct PictureWindow {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    _context: softbuffer::Context<Rc<Window>>,
    pub tab: TabId,
    /// The tab's engine that asked.
    pub epoch: u64,
    video: PictureInPicture,
    /// The page has let go of the video.
    away: bool,
    /// The pointer, if it is over the window (CSS px).
    pointer: Option<Point>,
    pressed: Option<Part>,
    /// The serial of the drawn picture.
    drawn: Option<u64>,
    /// Automation wants the next picture in this file.
    capture: Option<String>,
}

impl PictureWindow {
    /// `near`: the window of the page.
    pub fn open(
        event_loop: &ActiveEventLoop,
        (tab, epoch): (TabId, u64),
        video: PictureInPicture,
        near: WindowPlace,
        scale: f64,
        headless: bool,
    ) -> Result<PictureWindow, String> {
        let area = sys::work_area(near).unwrap_or([0, 0, 1280, 720]);
        let (width, height) = first_size(video.size, area[2] as f32 / scale as f32);
        let device = |v: f32| (f64::from(v) * scale).round() as i32;
        let at = PhysicalPosition::new(
            area[0] + area[2] - device(width + MARGIN),
            area[1] + area[3] - device(height + MARGIN),
        );
        #[allow(unused_mut)]
        let mut attributes = Window::default_attributes()
            .with_title("Picture in picture")
            .with_decorations(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_inner_size(LogicalSize::new(width, height))
            .with_min_inner_size(LogicalSize::new(LEAST, LEAST / 2.0))
            .with_position(at)
            .with_active(false)
            .with_visible(false);
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            attributes = attributes.with_skip_taskbar(true);
        }
        let window = event_loop
            .create_window(attributes)
            .map_err(|e| format!("window: {e}"))?;
        let window = Rc::new(window);
        if headless && !sys::cloak(&window) {
            return Err("the window could not be cloaked".to_owned());
        }
        let context =
            softbuffer::Context::new(window.clone()).map_err(|e| format!("softbuffer: {e}"))?;
        let surface = softbuffer::Surface::new(&context, window.clone())
            .map_err(|e| format!("softbuffer: {e}"))?;
        window.set_visible(true);
        window.request_redraw();
        Ok(PictureWindow {
            window,
            surface,
            _context: context,
            tab,
            epoch,
            video,
            away: false,
            pointer: None,
            pressed: None,
            drawn: None,
            capture: None,
        })
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// The same window goes on with another video.
    pub fn show(&mut self, (tab, epoch): (TabId, u64), video: PictureInPicture) {
        (self.tab, self.epoch, self.video) = (tab, epoch, video);
        (self.drawn, self.away) = (None, false);
        let (width, _) = self.size();
        let (first, high) = first_size(self.video.size, width / PART);
        let size = LogicalSize::new(width, width * high / first);
        let _ = self.window.request_inner_size(size);
        self.window.request_redraw();
    }

    /// CSS px.
    fn size(&self) -> (f32, f32) {
        let size: LogicalSize<f32> = self.window.inner_size().to_logical(self.scale());
        (size.width, size.height)
    }

    fn scale(&self) -> f64 {
        self.window.scale_factor()
    }

    pub fn news(&self) -> PictureInPictureNews {
        let (width, height) = self.size();
        PictureInPictureNews::Shown {
            width: width.round() as u32,
            height: height.round() as u32,
        }
    }

    /// Draw if there is another picture. When to look again; `None`: the
    /// video is in its page again.
    pub fn look(&mut self, now: Instant) -> Option<Instant> {
        let away = self.video.surface.is_away();
        if self.away && !away {
            return None;
        }
        self.away = away;
        if self.drawn != Some(self.video.surface.serial()) {
            self.window.request_redraw();
        }
        Some(
            now + if self.video.surface.controls().paused {
                LOOK.1
            } else {
                LOOK.0
            },
        )
    }

    pub fn event(
        &mut self,
        event: WindowEvent,
        rasterizer: &dyn Rasterizer,
        text: &dyn TextSystem,
    ) -> Option<Wish> {
        match event {
            WindowEvent::RedrawRequested => self.draw(rasterizer, text),
            WindowEvent::Resized(_) => {
                self.window.request_redraw();
                return Some(Wish::Resized);
            }
            WindowEvent::CloseRequested => return Some(Wish::Close),
            WindowEvent::CursorMoved { position, .. } => {
                let at = position.to_logical::<f32>(self.scale());
                self.point(Some(Point::new(at.x, at.y)));
            }
            WindowEvent::CursorLeft { .. } => self.point(None),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => return self.press(state == ElementState::Pressed),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match event.logical_key {
                    Key::Named(NamedKey::Space) if !event.repeat => return Some(Wish::TogglePlay),
                    Key::Named(NamedKey::Escape) => return Some(Wish::Close),
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }

    pub fn point(&mut self, at: Option<Point>) {
        let size = self.size();
        let hot = |at: Option<Point>| at.map(|at| part_at(at, size));
        if hot(self.pointer) != hot(at) {
            self.window.request_redraw();
        }
        self.pointer = at;
    }

    /// The left button goes down or up where the pointer is.
    pub fn press(&mut self, down: bool) -> Option<Wish> {
        let at = self.pointer?;
        let size = self.size();
        let part = part_at(at, size);
        if !down {
            let pressed = self.pressed.take()?;
            return (part == Some(pressed)).then_some(match pressed {
                Part::Play => Wish::TogglePlay,
                Part::Close => Wish::Close,
                Part::Return => Wish::Return,
            });
        }
        self.pressed = part;
        if part.is_none() {
            let _ = match edge_at(at, size) {
                Some(edge) => self.window.drag_resize_window(edge),
                None => self.window.drag_window(),
            };
        }
        None
    }

    /// Automation: another size, in CSS px.
    pub fn resize(&self, width: f32, height: f32) {
        let _ = self
            .window
            .request_inner_size(LogicalSize::new(width, height));
    }

    pub fn capture(&mut self, path: String) {
        self.capture = Some(path);
        self.window.request_redraw();
    }

    fn draw(&mut self, rasterizer: &dyn Rasterizer, text: &dyn TextSystem) {
        let PhysicalSize { width, height } = self.window.inner_size();
        let (Some(w), Some(h)) = (
            std::num::NonZeroU32::new(width),
            std::num::NonZeroU32::new(height),
        ) else {
            return;
        };
        self.drawn = Some(self.video.surface.serial());
        let (size, scale) = (self.size(), self.scale() as f32);
        let hot = self.pointer.map(|at| part_at(at, size));
        let list = list(&self.video, size, scale, hot);
        // (softbuffer panics without memory.)
        let room = lumen_memory::room(width as usize * height as usize * 4);
        if !room || self.surface.resize(w, h).is_err() {
            return;
        }
        let Ok(mut buffer) = self.surface.buffer_mut() else {
            return;
        };
        let params = RasterParams {
            dest: Rect::new(0.0, 0.0, width as f32, height as f32),
            scroll: Point::ZERO,
            scale,
            fixed_offset: Point::ZERO,
        };
        let mut target = FrameBufferMut {
            width,
            height,
            pixels: &mut buffer,
        };
        rasterizer.rasterize(&list, text, &mut target, &params);
        if let Some(path) = self.capture.take() {
            crate::app::write_png(&buffer, width, height, &path);
        }
        let _ = buffer.present();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_have_the_shape_of_their_video() {
        assert_eq!(first_size((1920, 1080), 1920.0), (480.0, 270.0));
        assert_eq!(first_size((1080, 1920), 1920.0), (270.0, 480.0));
        // Neither tiny nor huge.
        assert_eq!(first_size((640, 480), 800.0), (240.0, 180.0));
        assert_eq!(first_size((640, 480), 5120.0), (640.0, 480.0));
    }

    #[test]
    fn presses_find_the_buttons_the_edges_and_the_rest() {
        let size = (LEAST, LEAST / 2.0);
        let at = |x, y| {
            (
                part_at(Point::new(x, y), size),
                edge_at(Point::new(x, y), size),
            )
        };
        assert_eq!(at(LEAST / 2.0, LEAST / 4.0), (Some(Part::Play), None));
        assert_eq!(at(LEAST - 20.0, 20.0), (Some(Part::Close), None));
        assert_eq!(at(20.0, 20.0), (Some(Part::Return), None));
        assert_eq!(at(60.0, 90.0), (None, None));
        assert_eq!(at(2.0, 60.0), (None, Some(ResizeDirection::West)));
        assert_eq!(
            at(LEAST - 1.0, LEAST / 2.0 - 1.0),
            (None, Some(ResizeDirection::SouthEast))
        );
    }
}
