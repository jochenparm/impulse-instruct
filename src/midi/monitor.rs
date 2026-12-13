//! The MIDI monitor: every message the MIDI thread takes in or sends out,
//! as fixed records in a bounded log, with the same `Match` routes use as
//! its filter, statistics per port (counts, an incoming clock's tempo and
//! jitter, notes left hanging) and an optional capture file.  The MIDI
//! thread hands records over through a lock-free ring; a thread of the
//! monitor's own drains it.

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use super::router::{Delivery, RouterStatus};
use crate::model::Track;
use crate::model::routing::{Kind, Match, Msg};

/// How many bytes of a SysEx packet the monitor keeps: any parameter's whole
/// frame, and the start of a longer dump.
pub(crate) const SYSEX_SHOWN: usize = super::device::SYSEX_FRAME_MAX;

/// The client number records carry for a track's instrument (the port is
/// the track's id): what routes played there.
pub const TRACK_CLIENT: i32 = -1;

/// Records the log keeps; older ones make room.
pub const LOG: usize = 20_000;

mod traffic;
pub(crate) use traffic::Counts;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dir {
    In,
    Out,
}

/// The monitor can describe a variable-length SysEx without keeping its payload.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Observed {
    Midi(Msg),
    SysEx { sysex_bytes: usize },
}

/// What the MIDI thread saw: when, which way, and the other side's port
/// (one of Kapellmeister's own virtual ports for what it sends there).
#[derive(Clone, Debug)]
pub struct Tap {
    pub at: Instant,
    pub dir: Dir,
    pub client: i32,
    pub port: i32,
    pub msg: Observed,
    pub parameter: Option<std::sync::Arc<str>>,
    pub profile: Option<std::sync::Arc<super::device_monitor::PortProfile>>,
    pub sysex: Vec<u8>,
}

/// One message in the log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Its place in the log, from 1.
    pub seq: u64,
    /// Nanoseconds since the monitor started.
    pub at: u64,
    pub dir: Dir,
    pub client: i32,
    pub port: i32,
    pub msg: Observed,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter: Option<std::sync::Arc<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoded: Option<super::device_monitor::Decoded>,
    /// First [`SYSEX_SHOWN`] wire bytes. msg.sysex_bytes gives the full frame size.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sysex: Vec<u8>,
}

/// Which records to show: those `when` matches, one way, from or to one
/// port.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub when: Match,
    pub dir: Option<Dir>,
    /// "client:port" numbers.
    pub client: Option<i32>,
    pub port: Option<i32>,
}

impl Filter {
    pub fn keeps(&self, r: &Record) -> bool {
        self.dir.is_none_or(|d| d == r.dir)
            && self.client.is_none_or(|c| c == r.client)
            && self.port.is_none_or(|p| p == r.port)
            && match r.msg {
                Observed::Midi(msg) => self.when.matches(&msg),
                Observed::SysEx { .. } => self.when == Match::default(),
            }
    }
}

/// An incoming clock: its tempo and how evenly it ticks.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct ClockStats {
    pub ticks: u64,
    pub bpm: f64,
    /// Standard deviation of the tick spacing, in milliseconds.
    pub jitter_ms: f64,
    /// The spacing furthest from the mean, in milliseconds.
    pub worst_ms: f64,
}

/// A note-on whose note-off has not come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Hanging {
    pub channel: u8,
    pub key: u8,
    /// When its note-on came (monitor nanoseconds).
    pub since: u64,
}

/// One port, one way.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PortStats {
    pub dir: Dir,
    pub client: i32,
    pub port: i32,
    pub messages: u64,
    pub kinds: BTreeMap<String, u64>,
    pub clock: Option<ClockStats>,
    /// Notes held longer than the threshold.
    pub hanging: Vec<Hanging>,
}

/// A gap this long between clock ticks ends a run (the clock stopped).
const CLOCK_GAP_NS: u64 = 500_000_000;

fn kind_name(kind: Kind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The clock of one port's last run of ticks: tempo from the mean spacing
/// (24 ticks a quarter note), jitter from its spread.
pub fn clock_stats(ticks: &[u64]) -> Option<ClockStats> {
    let gaps: Vec<f64> = ticks
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]) as f64)
        .collect();
    if gaps.is_empty() {
        return None;
    }
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    if mean <= 0.0 {
        return None;
    }
    let variance = gaps.iter().map(|g| (g - mean).powi(2)).sum::<f64>() / gaps.len() as f64;
    let worst = gaps.iter().map(|g| (g - mean).abs()).fold(0.0, f64::max);
    Some(ClockStats {
        ticks: ticks.len() as u64,
        bpm: 60e9 / (24.0 * mean),
        jitter_ms: variance.sqrt() / 1e6,
        worst_ms: worst / 1e6,
    })
}

/// Statistics per port and way over `records`: counts by kind, the clock,
/// and notes held longer than `hanging_after` ns at `now`.
pub fn stats(records: &[Record], now: u64, hanging_after: u64) -> Vec<PortStats> {
    #[derive(Default)]
    struct Acc {
        messages: u64,
        kinds: BTreeMap<String, u64>,
        clock: Vec<u64>,
        held: BTreeMap<(u8, u8), u64>,
    }
    let mut ports: BTreeMap<(Dir, i32, i32), Acc> = BTreeMap::new();
    for r in records {
        let acc = ports.entry((r.dir, r.client, r.port)).or_default();
        acc.messages += 1;
        let Observed::Midi(msg) = r.msg else {
            *acc.kinds.entry("sysex".into()).or_default() += 1;
            continue;
        };
        *acc.kinds.entry(kind_name(msg.kind())).or_default() += 1;
        match msg {
            Msg::Clock => {
                if acc
                    .clock
                    .last()
                    .is_some_and(|&t| r.at.saturating_sub(t) > CLOCK_GAP_NS)
                {
                    acc.clock.clear();
                }
                acc.clock.push(r.at);
            }
            Msg::NoteOn { channel, key, .. } => {
                acc.held.insert((channel, key), r.at);
            }
            Msg::NoteOff { channel, key, .. } => {
                acc.held.remove(&(channel, key));
            }
            _ => {}
        }
    }
    ports
        .into_iter()
        .map(|((dir, client, port), acc)| PortStats {
            dir,
            client,
            port,
            messages: acc.messages,
            kinds: acc.kinds,
            clock: clock_stats(&acc.clock),
            hanging: acc
                .held
                .into_iter()
                .filter(|(_, since)| now.saturating_sub(*since) >= hanging_after)
                .map(|((channel, key), since)| Hanging {
                    channel,
                    key,
                    since,
                })
                .collect(),
        })
        .collect()
}

pub(crate) type PortNames = BTreeMap<(i32, i32), Arc<PortName>>;

pub(crate) struct PortName {
    // The address prefix can appear or disappear between note-on and note-off.
    pub source: Option<Arc<str>>,
    pub label: Arc<str>,
}

/// Use the same names in the port picker and in the event stream. Put the
/// address first when a short label could refer to more than one port.
pub(crate) fn port_names(status: &RouterStatus, tracks: &[Arc<Track>]) -> PortNames {
    let mut names = BTreeMap::new();
    for p in &status.ports {
        names.insert((p.client, p.port), p.name.as_str());
    }
    if let Some(client) = status.client {
        for p in &status.virtual_ports {
            names.insert((client, p.port), p.name.as_str());
        }
    }
    for track in tracks.iter().filter(|t| t.is_midi()) {
        names.insert((TRACK_CLIENT, track.id.0 as i32), track.name.as_str());
    }
    let mut counts = BTreeMap::new();
    for &name in names.values() {
        *counts.entry(name).or_insert(0) += 1;
    }
    names
        .into_iter()
        .map(|(addr @ (client, port), name)| {
            let source: Arc<str> = name.into();
            let label = if counts[name] == 1 {
                source.clone()
            } else if client == TRACK_CLIENT {
                Arc::from(format!("Track {port} · {name}"))
            } else {
                Arc::from(format!("{client}:{port} · {name}"))
            };
            (
                addr,
                Arc::new(PortName {
                    source: Some(source),
                    label,
                }),
            )
        })
        .collect()
}

/// The MIDI thread records what each branch actually did, before a rescan
/// or a project edit can change the route or the name of its endpoints.
#[derive(Clone, Debug)]
pub(crate) enum Flow {
    Direct,
    Profile,
    Unrouted,
    Incoming(Arc<[Delivery]>),
    From(Arc<str>),
}

/// Copy just the label, before an ALSA address can be reused. Unknown
/// addresses stay unknown even if the monitor thread drains after a rescan.
pub(crate) struct NamedTap {
    pub press: Option<std::sync::Weak<super::io::HeldNote>>,
    pub flow: Flow,
    tap: Tap,
    name: Option<Arc<PortName>>,
}

impl Tap {
    pub(crate) fn named(self, names: &PortNames) -> NamedTap {
        NamedTap {
            press: None,
            flow: Flow::Direct,
            name: names.get(&(self.client, self.port)).cloned(),
            tap: self,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Entry {
    pub flow: Flow,
    pub record: Record,
    pub name: Arc<PortName>,
}

struct Log {
    traffic: traffic::Traffic,
    presses: Vec<std::sync::Weak<super::io::HeldNote>>,
    records: VecDeque<Entry>,
    next: u64,
    capture: Option<(PathBuf, std::io::BufWriter<std::fs::File>)>,
}

/// The log the API and the window read.
pub struct Monitor {
    epoch: Instant,
    names: RwLock<Arc<PortNames>>,
    log: Mutex<Log>,
}

impl Default for Monitor {
    fn default() -> Self {
        Monitor {
            epoch: Instant::now(),
            names: RwLock::default(),
            log: Mutex::new(Log {
                traffic: traffic::Traffic::default(),
                presses: Vec::new(),
                records: VecDeque::new(),
                next: 1,
                capture: None,
            }),
        }
    }
}

impl Monitor {
    fn log(&self) -> std::sync::MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Monitor nanoseconds of `at`.
    pub fn ns(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.epoch).as_nanos() as u64
    }

    /// Now, in monitor nanoseconds.
    pub fn now(&self) -> u64 {
        self.ns(Instant::now())
    }

    pub(crate) fn set_names(&self, names: Arc<PortNames>) {
        *self.names.write().unwrap_or_else(|e| e.into_inner()) = names;
    }

    pub(crate) fn names(&self) -> Arc<PortNames> {
        self.names.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Direct writers take the current names once per batch.
    pub fn push(&self, taps: impl IntoIterator<Item = Tap>) {
        let names = self.names();
        self.push_named(taps.into_iter().map(|tap| tap.named(&names)));
    }

    pub(crate) fn push_named(&self, taps: impl IntoIterator<Item = NamedTap>) {
        let mut log = self.log();
        let Log {
            traffic,
            presses,
            records,
            next,
            capture,
        } = &mut *log;
        presses.retain(|press| press.strong_count() > 0);
        for NamedTap {
            press,
            mut tap,
            name,
            flow,
        } in taps
        {
            if let Some(press) = press {
                presses.push(press);
            }
            let decoded = tap
                .profile
                .as_ref()
                .and_then(|p| p.decode(tap.dir, tap.msg, &tap.sysex));
            // Keep large patch dumps out of the ring of 20,000 historical records.
            if tap.sysex.len() > SYSEX_SHOWN {
                tap.sysex.truncate(SYSEX_SHOWN);
                tap.sysex.shrink_to_fit();
            }
            let record = Record {
                seq: *next,
                at: self.ns(tap.at),
                dir: tap.dir,
                client: tap.client,
                port: tap.port,
                msg: tap.msg,
                parameter: tap.parameter,
                decoded,
                sysex: tap.sysex,
            };
            *next += 1;
            if let Flow::Incoming(branches) = &flow {
                traffic.record(record.at, branches);
            }
            if let Some((path, file)) = capture.as_mut() {
                let line = serde_json::to_string(&record).unwrap_or_default();
                if let Err(e) = writeln!(file, "{line}") {
                    log::warn!("MIDI capture to {} stopped: {e}", path.display());
                    *capture = None;
                }
            }
            if records.len() == LOG {
                records.pop_front();
            }
            let name = name.unwrap_or_else(|| {
                Arc::new(PortName {
                    source: None,
                    label: if record.client == TRACK_CLIENT {
                        format!("track {}", record.port).into()
                    } else {
                        format!("{}:{}", record.client, record.port).into()
                    },
                })
            });
            records.push_back(Entry { record, name, flow });
        }
    }

    /// Records after `seq` that `filter` keeps, the oldest first, at most
    /// `limit` of the newest.
    pub fn since(&self, seq: u64, filter: &Filter, limit: usize) -> Vec<Record> {
        self.recent(seq, filter, limit, |entry| entry.record.clone())
    }

    pub(crate) fn entries_since(&self, seq: u64, limit: usize) -> Vec<Entry> {
        self.recent(seq, &Filter::default(), limit, Entry::clone)
    }

    fn recent<T>(
        &self,
        seq: u64,
        filter: &Filter,
        limit: usize,
        read: impl Fn(&Entry) -> T,
    ) -> Vec<T> {
        let mut records: Vec<_> = self
            .log()
            .records
            .iter()
            .rev()
            .take_while(|entry| entry.record.seq > seq)
            .filter(|entry| filter.keeps(&entry.record))
            .take(limit)
            .map(read)
            .collect();
        records.reverse();
        records
    }

    /// A long note can outlive the bounded message log.
    pub(crate) fn held(&self) -> Vec<Arc<super::io::HeldNote>> {
        self.log()
            .presses
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .filter(|note| note.at.elapsed().as_secs() >= 1)
            .collect()
    }

    /// Statistics over the whole log; notes held a second count as hanging.
    pub fn stats(&self) -> Vec<PortStats> {
        let records: Vec<Record> = self
            .log()
            .records
            .iter()
            .map(|e| e.record.clone())
            .collect();
        stats(&records, self.now(), 1_000_000_000)
    }

    /// The API groups by address. Studio labels activity and held notes by
    /// device, so keep messages from previous occupants out of its counts.
    pub(crate) fn named_stats(&self) -> Vec<(Arc<PortName>, PortStats)> {
        let current = self.names();
        let mut sources = BTreeMap::new();
        for Entry { name, record, .. } in self.entries_since(0, LOG) {
            let id = (record.client, record.port);
            let records = sources.entry((id, name.source.clone())).or_insert_with(|| {
                let display = current.get(&id).filter(|p| p.source == name.source);
                (display.cloned().unwrap_or(name), Vec::new())
            });
            records.1.push(record);
        }
        let now = self.now();
        sources
            .into_values()
            .flat_map(|(name, records)| {
                stats(&records, now, 1_000_000_000)
                    .into_iter()
                    .map(move |stat| (name.clone(), stat))
            })
            .collect()
    }

    pub fn clear(&self) {
        let mut log = self.log();
        log.records.clear();
        log.traffic = traffic::Traffic::default();
    }

    pub(crate) fn traffic(
        &self,
        epoch: u64,
        revision: super::router::Revision,
        id: crate::model::routing::RouteId,
    ) -> Counts {
        self.log().traffic.counts(self.now(), epoch, revision, id)
    }

    /// Start writing every record to `file` (JSON lines), or stop.
    pub fn capture(&self, file: Option<PathBuf>) -> Result<(), String> {
        let mut log = self.log();
        if let Some((_, mut old)) = log.capture.take() {
            old.flush().map_err(|e| e.to_string())?;
        }
        if let Some(path) = file {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let file = std::fs::File::create(&path)
                .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
            log.capture = Some((path, std::io::BufWriter::new(file)));
        }
        Ok(())
    }

    /// The file records go to now.
    pub fn capturing(&self) -> Option<PathBuf> {
        self.log().capture.as_ref().map(|(path, _)| path.clone())
    }
}
