//! The virtual display: the app's window, synthetic input through XTest and
//! screenshots. Only ever on the display `scripts/with-xvfb.sh` starts.

use std::path::Path;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    self, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, ImageFormat, ImageOrder,
    MapState, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

pub struct Display {
    conn: RustConnection,
    root: Window,
    /// Keysyms per keycode from `min_keycode` on.
    keymap: Vec<Vec<u32>>,
    min_keycode: u8,
}

const SHIFT: u32 = 0xffe1;

/// A point on the editor background and one on a control, with their RGB colours.
pub type Panel = [((i32, i32), [u8; 3]); 2];

/// X11 pads each RGB pixel to four bytes. Only visible changes count.
fn has_multiple_colours(data: &[u8]) -> bool {
    let pixels = data.as_chunks::<4>().0;
    pixels.windows(2).any(|pair| pair[0][..3] != pair[1][..3])
}

fn check_panel(data: &[u8], width: u16, origin: (i32, i32), panel: Panel) {
    assert!(has_multiple_colours(data), "plugin panel is blank");
    let pixels = data.as_chunks::<4>().0;
    let height = pixels.len() / usize::from(width);
    for ((px, py), expected) in panel {
        let (col, row) = (origin.0 + px, origin.1 + py);
        assert!(
            (0..i32::from(width)).contains(&col) && (0..height as i32).contains(&row),
            "plugin panel is outside the screenshot"
        );
        let index = row as usize * usize::from(width) + col as usize;
        let [b, g, r, _] = pixels[index];
        assert_eq!(
            [r, g, b],
            expected,
            "plugin panel is covered or unpainted at ({px}, {py})"
        );
    }
}

impl Display {
    pub fn open() -> Self {
        let (conn, screen) = x11rb::connect(None).expect("the virtual display answers");
        let root = conn.setup().roots[screen].root;
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let map = conn
            .get_keyboard_mapping(min, max - min + 1)
            .expect("get_keyboard_mapping")
            .reply()
            .expect("keyboard mapping");
        let per = usize::from(map.keysyms_per_keycode).max(1);
        let keymap = map.keysyms.chunks(per).map(<[u32]>::to_vec).collect();
        Self {
            conn,
            root,
            keymap,
            min_keycode: min,
        }
    }

    fn atom(&self, name: &str) -> u32 {
        self.conn
            .intern_atom(false, name.as_bytes())
            .expect("intern_atom")
            .reply()
            .expect("atom")
            .atom
    }

    fn cardinal(&self, win: Window, property: u32, kind: AtomEnum) -> Option<u32> {
        let reply = self
            .conn
            .get_property(false, win, property, kind, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        reply.value32()?.next()
    }

    /// The largest mapped window of process `pid` (`_NET_WM_PID`).
    pub fn window_of(&self, pid: u32) -> Option<Window> {
        let wm_pid = self.atom("_NET_WM_PID");
        let mut stack = vec![self.root];
        let mut best: Option<(u32, Window)> = None;
        while let Some(win) = stack.pop() {
            if let Some(tree) = self.conn.query_tree(win).ok().and_then(|c| c.reply().ok()) {
                stack.extend(tree.children);
            }
            if self.cardinal(win, wm_pid, AtomEnum::CARDINAL) != Some(pid) {
                continue;
            }
            let viewable = self
                .conn
                .get_window_attributes(win)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|a| a.map_state == MapState::VIEWABLE);
            let Some(geometry) = self
                .conn
                .get_geometry(win)
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                continue;
            };
            let area = u32::from(geometry.width) * u32::from(geometry.height);
            if viewable && best.is_none_or(|(a, _)| area > a) {
                best = Some((area, win));
            }
        }
        best.map(|(_, win)| win)
    }

    /// The shown window titled `title` (`_NET_WM_NAME`, else `WM_NAME`),
    /// such as a plugin's editor, `<strip>: <plugin>`.
    pub fn window_titled(&self, title: &str) -> Option<Window> {
        let names = [
            (self.atom("_NET_WM_NAME"), self.atom("UTF8_STRING")),
            (AtomEnum::WM_NAME.into(), AtomEnum::STRING.into()),
        ];
        let mut stack = vec![self.root];
        while let Some(win) = stack.pop() {
            if let Some(tree) = self.conn.query_tree(win).ok().and_then(|c| c.reply().ok()) {
                stack.extend(tree.children);
            }
            let titled = names.iter().any(|&(property, kind)| {
                self.conn
                    .get_property(false, win, property, kind, 0, 1024)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|reply| reply.value == title.as_bytes())
            });
            let viewable = || {
                self.conn
                    .get_window_attributes(win)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|a| a.map_state == MapState::VIEWABLE)
            };
            if titled && viewable() {
                return Some(win);
            }
        }
        None
    }

    /// The window's width and height.
    pub fn size(&self, win: Window) -> (u16, u16) {
        let geometry = self
            .conn
            .get_geometry(win)
            .expect("get_geometry")
            .reply()
            .expect("the window's size");
        (geometry.width, geometry.height)
    }

    /// Whether this part of the screen shows more than a blank canvas.
    pub fn painted(&self, x: i32, y: i32, width: u16, height: u16) -> bool {
        let image = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                x.clamp(0, i16::MAX.into()) as i16,
                y.clamp(0, i16::MAX.into()) as i16,
                width,
                height,
                !0,
            )
            .expect("get_image")
            .reply()
            .expect("the screen's pixels");
        has_multiple_colours(&image.data)
    }

    /// The colour of the screen's pixel at `x`, `y`.
    pub fn pixel(&self, x: i32, y: i32) -> [u8; 3] {
        let image = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                x.clamp(0, i16::MAX.into()) as i16,
                y.clamp(0, i16::MAX.into()) as i16,
                1,
                1,
                !0,
            )
            .expect("get_image")
            .reply()
            .expect("the screen's pixel");
        let [b, g, r, _] = image.data.as_chunks::<4>().0[0];
        [r, g, b]
    }

    /// Where the window's top left corner is on the screen.
    pub fn origin(&self, win: Window) -> (i32, i32) {
        let at = self
            .conn
            .translate_coordinates(win, self.root, 0, 0)
            .expect("translate_coordinates")
            .reply()
            .expect("window position");
        (at.dst_x.into(), at.dst_y.into())
    }

    pub fn minimize(&self, win: Window) {
        // ICCCM WM_CHANGE_STATE with IconicState.
        self.wm_request(win, self.atom("WM_CHANGE_STATE"), [3, 0, 0, 0, 0]);
    }

    pub fn viewable(&self, win: Window) -> bool {
        self.conn
            .get_window_attributes(win)
            .expect("get window attributes")
            .reply()
            .expect("window attributes")
            .map_state
            == MapState::VIEWABLE
    }

    pub fn primary_down(&self) -> bool {
        self.conn
            .query_pointer(self.root)
            .expect("query pointer")
            .reply()
            .expect("pointer state")
            .mask
            .contains(xproto::KeyButMask::BUTTON1)
    }

    /// Asks the window manager to focus `win`; true once it has.
    pub fn activate(&self, win: Window) -> bool {
        let active = self.atom("_NET_ACTIVE_WINDOW");
        if self.cardinal(self.root, active, AtomEnum::WINDOW) == Some(win) {
            return true;
        }
        self.wm_request(win, active, [2, 0, 0, 0, 0]);
        false
    }

    /// A focused editor can still be behind the project after Undo or Redo.
    pub fn raise(&self, win: Window) {
        let above = xproto::ConfigureWindowAux::new().stack_mode(xproto::StackMode::ABOVE);
        self.conn
            .configure_window(win, &above)
            .expect("raise the editor")
            .check()
            .expect("the display accepted the raise");
    }

    /// Waits until the server has handled every request sent so far.
    pub fn sync(&self) {
        self.conn
            .get_input_focus()
            .expect("get_input_focus")
            .reply()
            .expect("the display answers");
    }

    fn fake(&self, kind: u8, detail: u8, x: i32, y: i32) {
        let (x, y) = (
            x.clamp(0, i16::MAX.into()) as i16,
            y.clamp(0, i16::MAX.into()) as i16,
        );
        self.conn
            .xtest_fake_input(kind, detail, 0, self.root, x, y, 0)
            .expect("XTest input");
    }

    pub fn motion(&self, x: i32, y: i32) {
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, x, y);
    }

    pub fn button(&self, button: u8, down: bool) {
        let kind = if down {
            xproto::BUTTON_PRESS_EVENT
        } else {
            xproto::BUTTON_RELEASE_EVENT
        };
        self.fake(kind, button, 0, 0);
    }

    /// The keycode of `keysym` and whether it needs Shift.
    fn keycode(&self, keysym: u32) -> (u8, bool) {
        for (column, shifted) in [(0, false), (1, true)] {
            if let Some(i) = self
                .keymap
                .iter()
                .position(|k| k.get(column) == Some(&keysym))
            {
                return (self.min_keycode + i as u8, shifted);
            }
        }
        panic!("no key on the virtual keyboard gives keysym {keysym:#x}");
    }

    /// Press or release the key of `keysym`, with Shift when it needs it.
    pub fn key(&self, keysym: u32, down: bool) {
        let (code, shifted) = self.keycode(keysym);
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        if shifted && down {
            self.key(SHIFT, true);
        }
        self.fake(kind, code, 0, 0);
        if shifted && !down {
            self.key(SHIFT, false);
        }
    }

    /// The window's pixels as a PNG, as far as it is on the screen (and
    /// with whatever covers it, as a user would see it).
    pub fn screenshot(
        &self,
        win: Window,
        path: &Path,
        panel: Option<Panel>,
        after_capture: impl FnOnce(),
    ) {
        let setup = self.conn.setup();
        assert_eq!(setup.image_byte_order, ImageOrder::LSB_FIRST);
        let screen = &setup.roots[0];
        let bpp = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == screen.root_depth)
            .map(|f| f.bits_per_pixel);
        assert_eq!(bpp, Some(32), "a 24-bit display stores 32 bits per pixel");
        let geometry = self
            .conn
            .get_geometry(win)
            .expect("geometry")
            .reply()
            .expect("geometry");
        let (left, top) = self.origin(win);
        let (x, y) = (left.max(0), top.max(0));
        let w = i32::from(geometry.width).min(i32::from(screen.width_in_pixels) - x);
        let h = i32::from(geometry.height).min(i32::from(screen.height_in_pixels) - y);
        assert!(w > 0 && h > 0, "the window is off the screen");
        let (w, h) = (w as u16, h as u16);
        let image = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                x as i16,
                y as i16,
                w,
                h,
                !0,
            )
            .expect("get_image")
            .reply()
            .expect("the window's pixels");
        // Check the very frame going to disk. An earlier sample can miss
        // another window coming to the front between the wait and capture.
        if let Some(panel) = panel {
            check_panel(&image.data, w, (left - x, top - y), panel);
        }
        after_capture();
        let rgb: Vec<u8> = image
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[b, g, r, _]| [r, g, b])
            .collect();
        let file = std::fs::File::create(path).expect("screenshot file");
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w.into(), h.into());
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        writer.write_image_data(&rgb).expect("PNG data");
    }

    /// Whether all of the window is on the screen.
    pub fn fits(&self, win: Window) -> bool {
        let screen = &self.conn.setup().roots[0];
        let Some(g) = self
            .conn
            .get_geometry(win)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return false;
        };
        let (x, y) = self.origin(win);
        x >= 0
            && y >= 0
            && x + i32::from(g.width) <= i32::from(screen.width_in_pixels)
            && y + i32::from(g.height) <= i32::from(screen.height_in_pixels)
    }

    /// Asks the window manager to maximize `win` (the app asks for that too,
    /// but at a size larger than the virtual screen).
    pub fn maximize(&self, win: Window) {
        let state = self.atom("_NET_WM_STATE");
        let (vert, horz) = (
            self.atom("_NET_WM_STATE_MAXIMIZED_VERT"),
            self.atom("_NET_WM_STATE_MAXIMIZED_HORZ"),
        );
        self.wm_request(win, state, [1, vert, horz, 1, 0]);
    }

    /// Ask the private window manager for a borderless client filling its screen.
    pub fn fullscreen(&self, win: Window) -> (u16, u16) {
        let state = self.atom("_NET_WM_STATE");
        self.wm_request(
            win,
            state,
            [1, self.atom("_NET_WM_STATE_FULLSCREEN"), 0, 1, 0],
        );
        self.size(self.root)
    }

    /// Ask the window manager for a `width` by `height` client at the top
    /// left, out of a maximized or full-screen state.
    pub fn resize(&self, win: Window, width: u32, height: u32) {
        let state = self.atom("_NET_WM_STATE");
        let full = self.atom("_NET_WM_STATE_FULLSCREEN");
        self.wm_request(win, state, [0, full, 0, 2, 0]);
        let vertical = self.atom("_NET_WM_STATE_MAXIMIZED_VERT");
        let horizontal = self.atom("_NET_WM_STATE_MAXIMIZED_HORZ");
        self.wm_request(win, state, [0, vertical, horizontal, 2, 0]);
        // NorthWestGravity, X, Y, width and height supplied, source = pager (EWMH).
        let flags = 1 | (0b1111 << 8) | (2 << 12);
        self.wm_request(
            win,
            self.atom("_NET_MOVERESIZE_WINDOW"),
            [flags, 0, 0, width, height],
        );
    }

    fn half(&self, lower: bool) -> (u32, u32) {
        let height = u32::from(self.conn.setup().roots[0].height_in_pixels) / 2;
        (if lower { height } else { 0 }, height)
    }

    /// Keep both transport bars at full width so both apps repaint on Xvfb.
    pub fn place_in_half(&self, win: Window, lower: bool) {
        let (y, half) = self.half(lower);
        let vertical = self.atom("_NET_WM_STATE_MAXIMIZED_VERT");
        self.wm_request(win, self.atom("_NET_WM_STATE"), [0, vertical, 0, 2, 0]);
        // Openbox changes the title bar and borders as it restores the window.
        // Leave room for them without reading the old, maximized frame extents.
        let client_height = half * 9 / 10;
        // NorthWestGravity, Y and height supplied, source = pager (EWMH).
        let flags = 1 | (1 << 9) | (1 << 11) | (2 << 12);
        self.wm_request(
            win,
            self.atom("_NET_MOVERESIZE_WINDOW"),
            [flags, 0, y, 0, client_height],
        );
    }

    pub fn fits_half(&self, win: Window, lower: bool) -> bool {
        let (y, half) = self.half(lower);
        let geometry = self
            .conn
            .get_geometry(win)
            .expect("get geometry")
            .reply()
            .expect("window geometry");
        let (_, top) = self.origin(win);
        top >= y as i32 && top + i32::from(geometry.height) <= (y + half) as i32
    }

    fn wm_request(&self, win: Window, kind: u32, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, win, kind, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn
            .send_event(false, self.root, mask, event)
            .expect("send window manager request");
        self.sync();
    }
}

/// The keysym of a key name: a character, `F1`..`F12`, or a named key.
pub fn keysym(name: &str) -> Option<u32> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return (' '..='~')
            .contains(&c)
            .then_some(u32::from(c.to_ascii_lowercase()));
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=12).contains(&n).then_some(0xffbe + n - 1);
    }
    Some(match name.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => 0xffe3,
        "shift" => SHIFT,
        "alt" => 0xffe9,
        "super" => 0xffeb,
        "return" | "enter" => 0xff0d,
        "escape" | "esc" => 0xff1b,
        "tab" => 0xff09,
        "backspace" => 0xff08,
        "delete" => 0xffff,
        "space" => 0x20,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "home" => 0xff50,
        "end" => 0xff57,
        _ => return None,
    })
}

/// The keysyms of a chord like `ctrl+shift+z`, modifiers first.
pub fn chord(spec: &str) -> Vec<u32> {
    spec.split('+')
        .map(|name| keysym(name).unwrap_or_else(|| panic!("unknown key {name:?} in {spec:?}")))
        .collect()
}

/// The keysym that types `c`.
pub fn char_keysym(c: char) -> u32 {
    match c {
        '\n' => 0xff0d,
        '\t' => 0xff09,
        ' '..='~' => u32::from(c),
        _ => panic!("cannot type {c:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_panel_stays_blank_when_only_the_padding_bytes_differ() {
        let mut pixels = [212, 206, 205, 0, 212, 206, 205, 255, 212, 206, 205, 0];
        assert!(!has_multiple_colours(&pixels));
        pixels[10] += 1;
        assert!(has_multiple_colours(&pixels));
    }

    #[test]
    #[should_panic(expected = "covered or unpainted at (2, 0)")]
    fn a_meter_on_an_otherwise_blank_panel_is_not_the_slider() {
        let grey = [205, 206, 212];
        let pixels = [212, 206, 205, 0, 0, 0, 0, 0, 212, 206, 205, 0];
        check_panel(&pixels, 3, (0, 0), [((0, 0), grey), ((2, 0), [0, 0, 0])]);
    }

    #[test]
    fn chords_name_modifiers_then_the_key() {
        assert_eq!(chord("ctrl+z"), [0xffe3, u32::from('z')]);
        assert_eq!(chord("ctrl+shift+Z"), [0xffe3, SHIFT, u32::from('z')]);
        assert_eq!(chord("F9"), [0xffc6]);
        assert_eq!(keysym("F13"), None);
        assert_eq!(keysym("hyper"), None);
    }

    #[test]
    fn text_types_as_its_own_keysyms() {
        assert_eq!(char_keysym('A'), 0x41);
        assert_eq!(char_keysym('\n'), 0xff0d);
    }
}
