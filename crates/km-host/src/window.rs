//! The floating X11 window a plugin's editor is embedded into.
//!
//! The helper owns a plain top-level window on its own X connection; the
//! plugin creates its editor as a child of it.  On a Wayland desktop this
//! runs through XWayland.

use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::properties::{WmSizeHints, WmSizeHintsSpecification};
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

#[derive(Debug, PartialEq)]
pub enum WindowEvent {
    /// The user clicked the window's close button.
    Close,
    /// The user resized the window.
    Resized(u32, u32),
}

pub struct EditorWindow {
    conn: RustConnection,
    window: Window,
    wm_delete: Atom,
    size: (u32, u32),
    /// Until this moment a size change is the window manager settling, not
    /// the user resizing.
    settling_until: Option<Instant>,
}

/// How long after showing the window a size change counts as the window
/// manager settling rather than the user resizing.
const SETTLE: Duration = Duration::from_millis(500);

fn err(e: impl std::fmt::Display) -> String {
    format!("X11: {e}")
}

impl EditorWindow {
    /// Create the window, not yet visible.
    pub fn open(title: &str, restored: bool) -> Result<EditorWindow, String> {
        let (conn, screen) = x11rb::connect(None).map_err(err)?;
        let root = &conn.setup().roots[screen];
        let window = conn.generate_id().map_err(err)?;
        let aux = CreateWindowAux::new()
            .background_pixel(root.black_pixel)
            .event_mask(EventMask::STRUCTURE_NOTIFY);
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root.root,
            0,
            0,
            640,
            480,
            0,
            WindowClass::INPUT_OUTPUT,
            root.root_visual,
            &aux,
        )
        .map_err(err)?;
        let atom = |name: &[u8]| -> Result<Atom, String> {
            Ok(conn
                .intern_atom(false, name)
                .map_err(err)?
                .reply()
                .map_err(err)?
                .atom)
        };
        let (wm_protocols, wm_delete) = (atom(b"WM_PROTOCOLS")?, atom(b"WM_DELETE_WINDOW")?);
        let (net_wm_name, utf8) = (atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
        let replace = PropMode::REPLACE;
        if restored {
            // EWMH reserves zero for a window that should map without activation.
            conn.change_property32(
                replace,
                window,
                atom(b"_NET_WM_USER_TIME")?,
                AtomEnum::CARDINAL,
                &[0],
            )
            .map_err(err)?;
        }
        conn.change_property8(
            replace,
            window,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title.as_bytes(),
        )
        .map_err(err)?;
        conn.change_property8(replace, window, net_wm_name, utf8, title.as_bytes())
            .map_err(err)?;
        conn.change_property8(
            replace,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"kapellmeister\0Kapellmeister\0",
        )
        .map_err(err)?;
        // Ask the window manager to tell us about the close button instead
        // of killing our X connection.
        conn.change_property32(replace, window, wm_protocols, AtomEnum::ATOM, &[wm_delete])
            .map_err(err)?;
        conn.flush().map_err(err)?;
        Ok(EditorWindow {
            conn,
            window,
            wm_delete,
            size: (640, 480),
            settling_until: None,
        })
    }

    /// The X11 window id the plugin embeds into.
    pub fn id(&self) -> u32 {
        self.window
    }

    /// The X connection's descriptor, for the main loop's poll.
    pub fn fd(&self) -> RawFd {
        self.conn.stream().as_raw_fd()
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        self.size = (width, height);
        let aux = ConfigureWindowAux::new().width(width).height(height);
        self.conn.configure_window(self.window, &aux).map_err(err)?;
        self.conn.flush().map_err(err)
    }

    /// Give the window the editor's size and make it visible.
    pub fn show(&mut self, width: u32, height: u32) -> Result<(), String> {
        // Tell the window manager the size too: it may have looked at the
        // window before the resize below arrived and would map it at the
        // old size.
        let hints = WmSizeHints {
            size: Some((
                WmSizeHintsSpecification::ProgramSpecified,
                width as i32,
                height as i32,
            )),
            ..WmSizeHints::default()
        };
        hints
            .set_normal_hints(&self.conn, self.window)
            .map_err(err)?;
        self.resize(width, height)?;
        self.conn.map_window(self.window).map_err(err)?;
        self.settling_until = Some(Instant::now() + SETTLE);
        self.conn.flush().map_err(err)
    }

    /// What happened to the window since the last call.
    pub fn events(&mut self) -> Vec<WindowEvent> {
        let mut out = Vec::new();
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            match event {
                Event::ClientMessage(m)
                    if m.format == 32 && m.data.as_data32()[0] == self.wm_delete =>
                {
                    out.push(WindowEvent::Close);
                }
                Event::ConfigureNotify(c) if c.window == self.window => {
                    let size = (c.width as u32, c.height as u32);
                    if size == self.size {
                        continue;
                    }
                    if self
                        .settling_until
                        .is_some_and(|until| Instant::now() < until)
                    {
                        // The window manager mapped it at a stale size:
                        // insist once more instead of shrinking the editor.
                        let (w, h) = self.size;
                        let _ = self.resize(w, h);
                        continue;
                    }
                    self.size = size;
                    out.push(WindowEvent::Resized(size.0, size.1));
                }
                _ => {}
            }
        }
        out
    }
}

impl Drop for EditorWindow {
    fn drop(&mut self) {
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.flush();
    }
}
