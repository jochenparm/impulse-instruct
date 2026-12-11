//! The CLAP editor: one X11 window, 256 by 64, that is a slider for gain.
//!
//! A press, a drag and a release are one gesture, which the instrument
//! reports to the host as a real plugin reports a knob: its begin, each
//! value and its end.  The bar is drawn as wide as the gain, so a press at
//! `x` asks for `x / 256`.

use std::os::fd::{AsRawFd, RawFd};

use x11rb::connection::Connection;
use x11rb::errors::{ConnectionError, ReplyOrIdError};
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, Gcontext, Rectangle, Window,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT};

pub const WIDTH: u16 = 256;
pub const HEIGHT: u16 = 64;

/// What the pointer asked for in the window, as gain values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gesture {
    Begin(f64),
    Move(f64),
    End(f64),
}

/// The gain a pointer at `x` in the window stands for.
pub fn gain_at(x: i16) -> f64 {
    (f64::from(x) / f64::from(WIDTH)).clamp(0.0, 1.0)
}

/// The window inside the host's, once it was given one.
struct Embedded {
    window: Window,
    bar: Gcontext,
    rest: Gcontext,
    drawn: Option<f64>,
    dragging: bool,
}

pub struct Editor {
    conn: RustConnection,
    screen: usize,
    embedded: Option<Embedded>,
}

impl Editor {
    /// Connect to the display the host shows its windows on.
    pub fn connect() -> Result<Self, String> {
        let (conn, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
        Ok(Self {
            conn,
            screen,
            embedded: None,
        })
    }

    /// The display connection, for the host to watch.
    pub fn fd(&self) -> RawFd {
        self.conn.stream().as_raw_fd()
    }

    /// Whether a press has not been released yet.
    pub fn dragging(&self) -> bool {
        self.embedded.as_ref().is_some_and(|e| e.dragging)
    }

    /// Create the window inside the host's window `parent`.
    pub fn embed(&mut self, parent: Window) -> Result<(), ReplyOrIdError> {
        let colormap = self.conn.setup().roots[self.screen].default_colormap;
        let grey = |level: u16| -> Result<u32, ReplyOrIdError> {
            let reply = self.conn.alloc_color(colormap, level, level, level)?;
            Ok(reply.reply()?.pixel)
        };
        let (dark, light) = (grey(0x3030)?, grey(0xc8c8)?);
        let window = self.conn.generate_id()?;
        let events = EventMask::EXPOSURE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::BUTTON1_MOTION;
        self.conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            parent,
            0,
            0,
            WIDTH,
            HEIGHT,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new()
                .background_pixel(dark)
                .event_mask(events),
        )?;
        let gc = |pixel: u32| -> Result<Gcontext, ReplyOrIdError> {
            let gc = self.conn.generate_id()?;
            self.conn
                .create_gc(gc, window, &CreateGCAux::new().foreground(pixel))?;
            Ok(gc)
        };
        let (bar, rest) = (gc(light)?, gc(dark)?);
        self.conn.flush()?;
        self.embedded = Some(Embedded {
            window,
            bar,
            rest,
            drawn: None,
            dragging: false,
        });
        Ok(())
    }

    pub fn show(&self, shown: bool) -> Result<(), ConnectionError> {
        if let Some(e) = &self.embedded {
            if shown {
                self.conn.map_window(e.window)?;
            } else {
                self.conn.unmap_window(e.window)?;
            }
            self.conn.flush()?;
        }
        Ok(())
    }

    /// Read what the display sent: the pointer's gestures go to `out`.
    /// Whether the window has to be drawn again.
    pub fn read(&mut self, out: &mut Vec<Gesture>) -> Result<bool, ConnectionError> {
        let mut exposed = false;
        while let Some(event) = self.conn.poll_for_event()? {
            let Some(e) = &mut self.embedded else {
                continue;
            };
            match event {
                Event::Expose(x) if x.count == 0 => exposed = true,
                Event::ButtonPress(b) if b.detail == 1 => {
                    e.dragging = true;
                    out.push(Gesture::Begin(gain_at(b.event_x)));
                }
                Event::MotionNotify(m) if e.dragging => out.push(Gesture::Move(gain_at(m.event_x))),
                Event::ButtonRelease(b) if b.detail == 1 && e.dragging => {
                    e.dragging = false;
                    out.push(Gesture::End(gain_at(b.event_x)));
                }
                _ => {}
            }
        }
        Ok(exposed)
    }

    /// Draw the bar for `gain`, if it moved since or `force` says so.
    pub fn draw(&mut self, gain: f64, force: bool) -> Result<(), ConnectionError> {
        let Some(e) = &mut self.embedded else {
            return Ok(());
        };
        if !force && e.drawn == Some(gain) {
            return Ok(());
        }
        let filled = (gain.clamp(0.0, 1.0) * f64::from(WIDTH)).round() as u16;
        let bar = Rectangle {
            x: 0,
            y: 0,
            width: filled,
            height: HEIGHT,
        };
        let rest = Rectangle {
            x: filled as i16,
            y: 0,
            width: WIDTH - filled,
            height: HEIGHT,
        };
        self.conn.poly_fill_rectangle(e.window, e.bar, &[bar])?;
        self.conn.poly_fill_rectangle(e.window, e.rest, &[rest])?;
        self.conn.flush()?;
        e.drawn = Some(gain);
        Ok(())
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        if let Some(e) = self.embedded.take() {
            let _ = self.conn.destroy_window(e.window);
            let _ = self.conn.flush();
        }
    }
}
