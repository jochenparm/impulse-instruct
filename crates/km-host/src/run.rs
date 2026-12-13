//! The helper's main loop.
//!
//! One thread, which is also the plugin's main thread, waits on everything
//! at once: the control socket from the app, the editor window's X
//! connection, descriptors the plugin registered, and the next timer the
//! plugin asked for.  Nothing here runs on the audio thread.

use std::collections::BTreeMap;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use km_ipc::shm::{Chain, LAYOUT, MAX_EVENTS};
use km_ipc::wire::{Message, Notice, PROTOCOL, Reply, Request, read_frame, recv_fd, write_frame};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Signal, set_parent_process_death_signal};

use crate::audio_thread::AudioThread;
use crate::backend::{self, Backend, EditFlush, Host};
use crate::window::{EditorWindow, WindowEvent};

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;
#[cfg(test)]
mod tests;

/// Longest the loop sleeps while a plugin is loaded, so callbacks the
/// plugin requested from another thread are served promptly.
const IDLE_TICK: Duration = Duration::from_millis(16);

struct Timer {
    id: u32,
    period: Duration,
    due: Instant,
}

struct Helper {
    socket: UnixStream,
    backend: Option<Box<dyn Backend>>,
    audio: Option<AudioThread>,
    window: Option<EditorWindow>,
    timers: Vec<Timer>,
    fds: Vec<RawFd>,
}

pub fn run() -> Result<(), String> {
    // If the app dies, so does the helper: no orphaned plugin windows.
    let _ = set_parent_process_death_signal(Some(Signal::KILL));
    // The app passed its end of a socket pair as our stdin.
    let stdin = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| e.to_string())?;
    let mut helper = Helper {
        socket: UnixStream::from(stdin),
        backend: None,
        audio: None,
        window: None,
        timers: Vec::new(),
        fds: Vec::new(),
    };
    while helper.turn()? {}
    helper.shutdown();
    Ok(())
}

impl Helper {
    /// One turn of the loop.  `false` means quit.
    fn turn(&mut self) -> Result<bool, String> {
        self.serve_plugin();
        self.serve_window();
        self.fire_timers();

        let timeout = self.timeout();
        let timeout = Timespec {
            tv_sec: timeout.as_secs() as i64,
            tv_nsec: timeout.subsec_nanos() as _,
        };
        let window_fd = self.window.as_ref().map(EditorWindow::fd);
        // SAFETY: the window's descriptor lives as long as `self.window`, and
        // a plugin's descriptors stay open until it unregisters them; both
        // outlive this one poll call.
        let borrow = |fd: RawFd| unsafe { BorrowedFd::borrow_raw(fd) };
        let mut polled = vec![PollFd::new(&self.socket, PollFlags::IN)];
        polled.extend(window_fd.map(|fd| PollFd::from_borrowed_fd(borrow(fd), PollFlags::IN)));
        polled.extend(
            self.fds
                .iter()
                .map(|&fd| PollFd::from_borrowed_fd(borrow(fd), PollFlags::IN)),
        );
        match poll(&mut polled, Some(&timeout)) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(format!("poll: {e}")),
        }
        let socket_events = polled[0].revents();
        let first_plugin_fd = 1 + usize::from(window_fd.is_some());
        let ready: Vec<RawFd> = polled[first_plugin_fd..]
            .iter()
            .zip(&self.fds)
            .filter(|(p, _)| !p.revents().is_empty())
            .map(|(_, &fd)| fd)
            .collect();
        drop(polled);

        if let Some(backend) = self.backend.as_mut() {
            for fd in ready {
                backend.fd_ready(fd);
            }
        }
        if socket_events.contains(PollFlags::IN) {
            return self.serve_request();
        }
        // The app closed its end: nothing left to serve.
        Ok(!socket_events.intersects(PollFlags::HUP | PollFlags::ERR))
    }

    fn timeout(&self) -> Duration {
        let idle = if self.backend.is_some() {
            IDLE_TICK
        } else {
            Duration::from_secs(1)
        };
        let now = Instant::now();
        self.timers
            .iter()
            .map(|t| t.due.saturating_duration_since(now))
            .fold(idle, Duration::min)
    }

    /// Let the plugin run what it asked for, then act on its requests.
    fn serve_plugin(&mut self) {
        let Some(backend) = self.backend.as_mut() else {
            return;
        };
        let mut host = Host::default();
        backend.idle(&mut host);
        let now = Instant::now();
        self.timers.retain(|t| !host.remove_timers.contains(&t.id));
        for t in host.add_timers {
            self.timers.push(Timer {
                id: t.id,
                period: t.period,
                due: now + t.period,
            });
        }
        self.fds.retain(|fd| !host.remove_fds.contains(fd));
        self.fds.extend(host.add_fds);
        if let (Some((w, h)), Some(window)) = (host.resize, self.window.as_mut()) {
            let _ = window.resize(w, h);
            self.notify(Notice::EditorResized {
                width: w,
                height: h,
            });
        }
        if host.close_editor {
            self.window = None;
        }
        for notice in host.notices {
            self.notify(notice);
        }
    }

    fn serve_window(&mut self) {
        let Some(window) = self.window.as_mut() else {
            return;
        };
        for event in window.events() {
            match event {
                WindowEvent::Close => {
                    self.close_editor();
                    self.notify(Notice::EditorClosed);
                    return;
                }
                WindowEvent::Resized(w, h) => {
                    if let Some(backend) = self.backend.as_mut() {
                        backend.editor_resized(w, h);
                    }
                }
            }
        }
    }

    fn fire_timers(&mut self) {
        let Some(backend) = self.backend.as_mut() else {
            return;
        };
        let now = Instant::now();
        for timer in self.timers.iter_mut().filter(|t| t.due <= now) {
            backend.timer(timer.id);
            // From now, not from the missed due time: a stalled loop must
            // not answer with a burst of catch-up ticks.
            timer.due = now + timer.period;
        }
    }

    fn notify(&mut self, body: Notice) {
        let _ = write_frame(&mut self.socket, &Message::Notice { body }, &[]);
    }

    fn close_editor(&mut self) {
        if self.window.is_some() {
            if let Some(backend) = self.backend.as_mut() {
                backend.close_editor();
            }
            self.window = None;
        }
    }

    /// Deliver the accepted prefix even if the plugin overflowed the edit ring:
    /// on a refused handoff those edits still belong to the source.
    fn finish_editor_edits(&mut self, closing: bool, for_project: bool) -> Result<bool, String> {
        let Some(backend) = &mut self.backend else {
            return Ok(true);
        };
        let finished = backend.finish_editor_edits();
        if closing || !matches!(finished, Ok(EditFlush::Idle)) {
            self.serve_plugin();
        }
        let complete = finished? != EditFlush::Incomplete;
        if !complete && !for_project {
            return Err("CLAP parameter edit queue overflowed; the gesture is incomplete. Restore a known plugin state or replace the plugin before capture.".into());
        }
        Ok(complete)
    }

    fn deactivate(&mut self) {
        // `stop` is `None` if the plugin panicked on the audio thread; then
        // there is no processor to hand back.
        if let Some(audio) = self.audio.take()
            && let (Some(processor), Some(backend)) = (audio.stop(), self.backend.as_mut())
        {
            backend.deactivate(processor);
        }
    }

    fn shutdown(&mut self) {
        self.close_editor();
        self.deactivate();
        self.backend = None;
        // Registrations die with the plugin that made them.
        self.timers.clear();
        self.fds.clear();
    }

    /// Read one request and answer it.  `false` means quit.
    fn serve_request(&mut self) -> Result<bool, String> {
        let (message, blob) = match read_frame(&mut self.socket) {
            Ok(frame) => frame,
            // The app went away mid-frame.
            Err(_) => return Ok(false),
        };
        let Message::Request {
            seq,
            body,
            params_after_load,
        } = message
        else {
            return Ok(true);
        };
        let quit = body == Request::Quit;
        let (body, blob) = match self.answer(body, &blob, params_after_load) {
            Ok(answer) => answer,
            Err(message) => (Reply::Err { message }, Vec::new()),
        };
        write_frame(&mut self.socket, &Message::Reply { seq, body }, &blob)
            .map_err(|e| e.to_string())?;
        Ok(!quit)
    }

    fn loaded(&mut self) -> Result<&mut Box<dyn Backend>, String> {
        self.backend
            .as_mut()
            .ok_or_else(|| "no plugin loaded".to_string())
    }

    fn answer(
        &mut self,
        request: Request,
        blob: &[u8],
        params_after_load: bool,
    ) -> Result<(Reply, Vec<u8>), String> {
        if matches!(request, Request::LoadPreset { .. })
            || request == Request::SetState && !blob.is_empty()
        {
            // A timer or window callback can run after this turn's idle poll.
            // Finish its writes on the old sound and notify the app before the
            // reply. The app discards that prefix only if the load succeeds.
            if self.loaded()?.editor_input_pending()
                && let Some(audio) = &mut self.audio
            {
                audio.apply_parameters(&[])?;
            }
            self.serve_plugin();
        }
        let plain = |reply| Ok((reply, Vec::new()));
        let after_load = |plugin: &mut dyn Backend| {
            plain(if params_after_load {
                Reply::Params {
                    params: plugin.params(),
                }
            } else {
                Reply::Ok
            })
        };
        match request {
            Request::Hello { protocol, layout } => {
                if (protocol, layout) != (PROTOCOL, LAYOUT) {
                    return Err(format!(
                        "helper speaks protocol {PROTOCOL} layout {LAYOUT}, app sent {protocol}/{layout}"
                    ));
                }
                plain(Reply::Ok)
            }
            Request::Load {
                format,
                path,
                plugin_id,
            } => {
                self.shutdown();
                let backend = backend::load(format, &path, &plugin_id)?;
                let desc = backend.desc();
                self.backend = Some(backend);
                plain(Reply::Loaded(desc))
            }
            Request::Activate {
                sample_rate,
                max_frames,
                stage,
                cpu,
            } => {
                // The chain's memory follows the request on the socket; take
                // it even if activation then fails, or the stream desyncs.
                let fd = recv_fd(self.socket.as_fd()).map_err(|e| e.to_string())?;
                let chain = Chain::open(fd).map_err(|e| e.to_string())?;
                let stage = usize::from(stage);
                if stage >= chain.stages.len() {
                    return Err(format!("stage {stage} out of range"));
                }
                self.deactivate();
                let (processor, activated) = self
                    .loaded()?
                    .activate(f64::from(sample_rate), max_frames)?;
                let audio =
                    AudioThread::spawn(chain, stage, processor, sample_rate, max_frames, cpu)
                        .map_err(|e| e.to_string())?;
                let realtime = audio.realtime;
                self.audio = Some(audio);
                plain(Reply::Activated {
                    key_channels: activated.key_channels,
                    latency: activated.latency,
                    tail: activated.tail,
                    realtime,
                })
            }
            Request::Deactivate => {
                self.deactivate();
                plain(Reply::Ok)
            }
            Request::FlushEditorEdits => {
                self.loaded()?.flush_editor_edits()?;
                self.serve_plugin();
                plain(Reply::Ok)
            }
            Request::ApplyEditorParameters { values } => {
                if values.len() > MAX_EVENTS {
                    return Err("too many parameters in one editor control block".into());
                }
                self.audio
                    .as_mut()
                    .ok_or("the plugin is inactive")?
                    .apply_parameters(&values)?;
                // This also updates separate VST3 controllers and pumps LV2 UI notifications.
                let current: BTreeMap<_, _> = self
                    .loaded()?
                    .params()
                    .into_iter()
                    .map(|p| (p.id, p))
                    .collect();
                for (id, value) in values {
                    let p = current
                        .get(&id)
                        .ok_or_else(|| format!("unknown editor parameter {id}"))?;
                    // LV2 control ports use f32. VST3 may round on the trip through normalized units.
                    // A stepped control can report the nearest legal position.
                    let rounding = if p.steps == 0 {
                        0.0
                    } else {
                        (p.max - p.min) / (2.0 * f64::from(p.steps))
                    };
                    let tolerance = rounding
                        + value.abs() * f64::from(f32::EPSILON)
                        + 4.0 * f64::EPSILON * p.min.abs().max(p.max.abs());
                    if p.assumed || !p.value.is_finite() || (p.value - value).abs() > tolerance {
                        return Err(format!(
                            "editor parameter {id} reported {} after applying {value}",
                            p.value
                        ));
                    }
                }
                plain(Reply::Ok)
            }
            Request::GetParams => {
                let params = self.loaded()?.params();
                plain(Reply::Params { params })
            }
            Request::GetState | Request::GetStateForProject => {
                // A window can also close itself, without a CloseEditor request.
                if !self.finish_editor_edits(false, request == Request::GetStateForProject)? {
                    return plain(Reply::StateUnavailable);
                }
                Ok((Reply::State, self.loaded()?.state()?))
            }
            Request::SetState => {
                // An empty state is a plugin's that keeps none: nothing to load.
                let plugin = self.loaded()?;
                if blob.is_empty() {
                    return plain(Reply::Ok);
                }
                let flushed = plugin.set_state(blob)?;
                let reply = after_load(plugin.as_mut());
                for edit in flushed {
                    self.notify(edit);
                }
                reply
            }
            Request::OpenEditor { title, restored } => {
                self.loaded()?;
                self.close_editor();
                let mut window = EditorWindow::open(&title, restored)?;
                let (width, height) = self.loaded()?.open_editor(window.id())?;
                window.show(width, height)?;
                self.window = Some(window);
                plain(Reply::EditorOpened { width, height })
            }
            Request::CloseEditor | Request::CloseEditorForProject => {
                self.close_editor();
                self.finish_editor_edits(true, request == Request::CloseEditorForProject)?;
                plain(Reply::Ok)
            }
            Request::Presets => {
                let presets = self.loaded()?.presets()?;
                plain(Reply::Presets { presets })
            }
            Request::LoadPreset { id } => {
                let plugin = self.loaded()?;
                plugin.load_preset(&id)?;
                after_load(plugin.as_mut())
            }
            Request::Ping => plain(Reply::Pong),
            Request::Quit => plain(Reply::Ok),
        }
    }
}
