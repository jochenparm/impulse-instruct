//! Does a plugin's own window work while audio runs?
//!
//! Opens the editor of `--windows` helpers at once and, for `--seconds`,
//! keeps the audio cycle going while it checks from the outside (its own X
//! connection) that each window has content and that the content changes
//! when a parameter is changed from the host.  Then it drags the mouse
//! across the first window with synthetic input until the plugin reports a
//! parameter gesture.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

use km_ipc::handover::{finish_cycle, start_cycle, write_events};
use km_ipc::shm::{EV_PARAM, Event};
use km_ipc::wire::{Edit, Notice, ParamInfo, Reply, Request};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, ImageFormat,
    MOTION_NOTIFY_EVENT, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::Options;
use crate::handover::{DEADLINE, period, prepare};
use crate::hosted::HostedChain;

const FRAMES: u32 = 256;
const OPEN_CLOSE_ROUNDS: usize = 20;

struct Screen {
    conn: RustConnection,
    root: Window,
}

impl Screen {
    fn connect() -> Result<Screen, String> {
        let (conn, screen) = x11rb::connect(None).map_err(|e| format!("X11: {e}"))?;
        let root = conn.setup().roots[screen].root;
        Ok(Screen { conn, root })
    }

    /// The window with this exact title, searched through the whole tree
    /// (a window manager may have wrapped it in a frame).
    fn find(&self, parent: Window, title: &str) -> Option<Window> {
        let name = self
            .conn
            .get_property(false, parent, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
            .ok()?
            .reply()
            .ok();
        if name.is_some_and(|n| n.value == title.as_bytes()) {
            return Some(parent);
        }
        let children = self.conn.query_tree(parent).ok()?.reply().ok()?.children;
        children
            .into_iter()
            .find_map(|child| self.find(child, title))
    }

    fn size(&self, window: Window) -> Option<(u16, u16)> {
        let g = self.conn.get_geometry(window).ok()?.reply().ok()?;
        Some((g.width, g.height))
    }

    /// (hash of the pixels, whether they are more than one colour).
    fn pixels(&self, window: Window) -> Result<(u64, bool), String> {
        let (w, h) = self.size(window).ok_or("window is gone")?;
        let image = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, window, 0, 0, w, h, !0)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| format!("reading the window's pixels: {e}"))?;
        let mut hasher = DefaultHasher::new();
        image.data.hash(&mut hasher);
        let (pixels, _) = image.data.as_chunks::<4>();
        let varied = pixels.iter().any(|px| Some(px) != pixels.first());
        Ok((hasher.finish(), varied))
    }

    fn pointer(&self, kind: u8, button: u8, x: i16, y: i16) -> Result<(), String> {
        self.conn
            .xtest_fake_input(kind, button, 0, self.root, x, y, 0)
            .map_err(|e| e.to_string())?;
        self.conn.flush().map_err(|e| e.to_string())
    }
}

struct Editor {
    host: HostedChain,
    title: String,
    window: Window,
    /// A continuous parameter to move from the host, if the plugin has one.
    param: Option<ParamInfo>,
    hashes: HashSet<u64>,
    varied: bool,
    cycle: u32,
}

fn open(options: &Options, screen: &Screen, index: usize) -> Result<Editor, String> {
    let mut host = HostedChain::start(options, 1, FRAMES, None)?;
    let title = format!("km-probe {} #{index}", std::process::id());
    let helper = &mut host.helpers[0];
    let size = match helper
        .request(
            Request::OpenEditor {
                title: title.clone(),
                restored: false,
            },
            &[],
        )
        .map_err(|e| format!("opening the editor: {e}"))?
    {
        (Reply::EditorOpened { width, height }, _) => (width, height),
        (other, _) => return Err(format!("unexpected reply to open editor: {other:?}")),
    };
    let param = match helper
        .request(Request::GetParams, &[])
        .map_err(|e| e.to_string())?
    {
        (Reply::Params { params }, _) => params
            .into_iter()
            .find(|p| p.automatable && p.steps == 0 && p.max > p.min),
        _ => None,
    };
    // The window manager needs a moment to map the window.
    let started = Instant::now();
    let window = loop {
        if let Some(window) = screen.find(screen.root, &title) {
            break window;
        }
        if started.elapsed() > Duration::from_secs(5) {
            return Err(format!("no window titled {title:?} appeared"));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    println!("window {index}: opened at {}x{}", size.0, size.1);
    Ok(Editor {
        host,
        title,
        window,
        param,
        hashes: HashSet::new(),
        varied: false,
        cycle: 0,
    })
}

impl Editor {
    /// Run one audio cycle, optionally moving the parameter to `position`
    /// (0..1 of its range).  `false` if the helper missed the deadline.
    fn cycle(&mut self, position: Option<f64>) -> bool {
        self.cycle += 1;
        prepare(&self.host, FRAMES, self.cycle);
        if let (Some(position), Some(p)) = (position, &self.param) {
            let event = Event {
                kind: EV_PARAM,
                id: p.id,
                value: p.min + position * (p.max - p.min),
                ..Event::default()
            };
            // SAFETY: the chain finished its last cycle (see below), so it is idle.
            unsafe { write_events(&self.host.chain, 0, &[event]) };
        }
        let started = Instant::now();
        start_cycle(&self.host.chain, self.cycle, 0);
        let deadline = started + period(FRAMES).mul_f64(DEADLINE);
        if finish_cycle(&self.host.chain, self.cycle, Duration::ZERO, Some(deadline)) {
            return true;
        }
        // Late: wait it out so the chain is idle again for the next cycle.
        let patience = Instant::now() + Duration::from_secs(5);
        finish_cycle(&self.host.chain, self.cycle, Duration::ZERO, Some(patience));
        false
    }

    /// Collect what the helper reported since the last call.
    fn notices(&mut self) -> Result<Vec<Notice>, String> {
        let helper = &mut self.host.helpers[0];
        helper
            .request(Request::Ping, &[])
            .map_err(|e| format!("helper stopped answering: {e}"))?;
        Ok(helper.notices.drain(..).collect())
    }
}

pub fn run(options: &Options) -> Result<(), String> {
    let screen = Screen::connect()?;

    // Opening and closing must be repeatable.
    let mut first = open(options, &screen, 0)?;
    for round in 1..=OPEN_CLOSE_ROUNDS {
        let helper = &mut first.host.helpers[0];
        helper
            .request(Request::CloseEditor, &[])
            .map_err(|e| format!("close {round}: {e}"))?;
        let title = first.title.clone();
        helper
            .request(
                Request::OpenEditor {
                    title,
                    restored: false,
                },
                &[],
            )
            .map_err(|e| format!("reopen {round}: {e}"))?;
    }
    println!("open/close: {OPEN_CLOSE_ROUNDS} rounds, helper alive");
    drop(first);

    let mut editors = (0..options.windows.max(1))
        .map(|i| open(options, &screen, i))
        .collect::<Result<Vec<_>, _>>()?;

    // Keep audio running; once a second look at every window, and every ten
    // seconds move a parameter so a working editor has to repaint.
    let started = Instant::now();
    let total = Duration::from_secs(u64::from(options.seconds));
    let (mut next_look, mut next_move, mut high) = (Duration::ZERO, Duration::ZERO, false);
    let (mut cycles, mut late) = (0u64, 0u64);
    while started.elapsed() < total {
        let tick = Instant::now();
        let position = (started.elapsed() >= next_move).then(|| {
            next_move += Duration::from_secs(10);
            high = !high;
            if high { 0.8 } else { 0.2 }
        });
        for editor in &mut editors {
            cycles += 1;
            late += u64::from(!editor.cycle(position));
        }
        if started.elapsed() >= next_look {
            next_look += Duration::from_secs(1);
            for editor in &mut editors {
                editor.notices()?;
                // The plugin's own window sits inside ours; look at whichever
                // exists.
                editor.window = screen
                    .find(screen.root, &editor.title)
                    .ok_or("a window vanished")?;
                let (hash, varied) = screen.pixels(editor.window)?;
                editor.hashes.insert(hash);
                editor.varied |= varied;
            }
        }
        std::thread::sleep(period(FRAMES).saturating_sub(tick.elapsed()));
    }
    for (i, editor) in editors.iter().enumerate() {
        println!(
            "window {i}: content {}, distinct pictures over {} s: {} (parameter moved from the host: {})",
            if editor.varied { "painted" } else { "BLANK" },
            options.seconds,
            editor.hashes.len(),
            editor
                .param
                .as_ref()
                .map_or("none found".to_string(), |p| p.name.clone()),
        );
    }
    println!("audio during the run: {cycles} cycles, {late} late");

    drag(&screen, &mut editors[0])
}

/// Drag upwards at a grid of points until the plugin reports a gesture.
fn drag(screen: &Screen, editor: &mut Editor) -> Result<(), String> {
    let (w, h) = screen.size(editor.window).ok_or("window is gone")?;
    let origin = screen
        .conn
        .translate_coordinates(editor.window, screen.root, 0, 0)
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    editor.notices()?;
    for gy in 1..10i32 {
        for gx in 1..10i32 {
            let x = origin.dst_x + (i32::from(w) * gx / 10) as i16;
            let y = origin.dst_y + (i32::from(h) * gy / 10) as i16;
            screen.pointer(MOTION_NOTIFY_EVENT, 0, x, y)?;
            screen.pointer(BUTTON_PRESS_EVENT, 1, x, y)?;
            for step in 1..=5 {
                screen.pointer(MOTION_NOTIFY_EVENT, 0, x, y - step * 6)?;
                for _ in 0..3 {
                    editor.cycle(None);
                    std::thread::sleep(period(FRAMES));
                }
            }
            screen.pointer(BUTTON_RELEASE_EVENT, 1, x, y - 30)?;
            for _ in 0..12 {
                editor.cycle(None);
                std::thread::sleep(period(FRAMES));
            }
            let edits: Vec<(u32, Edit)> = editor
                .notices()?
                .into_iter()
                .filter_map(|n| match n {
                    Notice::ParamEdit { id, edit, .. } => Some((id, edit)),
                    _ => None,
                })
                .collect();
            let Some(&(id, _)) = edits.first() else {
                continue;
            };
            let of_param = edits.iter().filter(|(i, _)| *i == id);
            let begins = of_param.clone().filter(|(_, e)| *e == Edit::Begin).count();
            let values = of_param
                .clone()
                .filter(|(_, e)| matches!(e, Edit::Value(_)))
                .count();
            let ends = of_param.filter(|(_, e)| *e == Edit::End).count();
            println!(
                "drag at {gx}0%/{gy}0% of the window: parameter {id} reported begin x{begins}, value x{values}, end x{ends}"
            );
            return Ok(());
        }
    }
    println!("drag: no parameter gesture reported at any of 81 points (needs a manual check)");
    Ok(())
}
