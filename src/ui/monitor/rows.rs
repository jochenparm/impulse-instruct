//! A compact display of the raw monitor log. An intervening event on
//! another port (including a routed copy) doesn't break a stream.

use std::collections::BTreeMap;

use crate::midi::monitor::{Flow, Observed, Record};
use crate::model::routing::Msg;

pub(super) struct Row<'a> {
    pub first: &'a Record,
    pub last: &'a Record,
    pub port_name: &'a str,
    pub flow: &'a Flow,
    pub count: usize,
}

fn continues(a: &Record, b: &Record) -> bool {
    // Break a run at a pause, a clock reset, or a separately decoded
    // profile message. Never fold discrete switches or bank/program data.
    if b.at < a.at
        || b.at - a.at > 500_000_000
        || a.decoded.is_some()
        || b.decoded.is_some()
        || a.parameter != b.parameter
    {
        return false;
    }
    match (a.msg, b.msg) {
        (Observed::Midi(Msg::Clock), Observed::Midi(Msg::Clock)) => true,
        (
            Observed::Midi(Msg::Control {
                channel,
                controller,
                ..
            }),
            Observed::Midi(Msg::Control {
                channel: next,
                controller: cc,
                ..
            }),
        ) => {
            channel == next
                && controller == cc
                && !matches!(cc, 0 | 6 | 32 | 38 | 64..=69 | 96..=101 | 120..)
        }
        _ => false,
    }
}

pub(super) fn group<'a>(
    records: impl IntoIterator<Item = (&'a Record, &'a str, &'a Flow)>,
) -> Vec<Row<'a>> {
    let mut latest = BTreeMap::new();
    let mut rows = Vec::new();
    for (r, port_name, flow) in records {
        let stream = (r.dir, r.client, r.port);
        if let Some(&index) = latest.get(&stream) {
            let row: &mut Row<'_> = &mut rows[index];
            if row.port_name == port_name
                && continues(row.last, r)
                && super::outcome::same(row.flow, flow)
            {
                row.last = r;
                row.flow = flow;
                row.count += 1;
                continue;
            }
        }
        latest.insert(stream, rows.len());
        rows.push(Row {
            first: r,
            last: r,
            port_name,
            flow,
            count: 1,
        });
    }
    rows.sort_unstable_by_key(|r| r.last.seq);
    rows
}

impl Row<'_> {
    pub fn message(&self) -> String {
        let record = self.last;
        if let Some(decoded) = &record.decoded {
            return decoded.to_string();
        }
        let n = self.count;
        match record.msg {
            Observed::SysEx { sysex_bytes } => format!("SysEx · {sysex_bytes} bytes"),
            Observed::Midi(msg) => match msg {
                Msg::Clock if n == 1 => "Clock tick".into(),
                Msg::Clock if n == 24 => "Clock 24 ticks, 1 beat".into(),
                Msg::Clock if n.is_multiple_of(24) => format!("Clock {n} ticks, {} beats", n / 24),
                Msg::Clock => format!("Clock {n} ticks"),
                Msg::NoteOn { key, velocity, .. } => {
                    format!("Note on {}, velocity {velocity}", super::key_name(key))
                }
                Msg::NoteOff { key, .. } => format!("Note off {}", super::key_name(key)),
                Msg::PolyPressure { key, value, .. } => {
                    format!("Pressure on {}, {value}", super::key_name(key))
                }
                Msg::ChannelPressure { value, .. } => format!("Channel pressure {value}"),
                Msg::Control {
                    controller, value, ..
                } => {
                    let mut label = format!("Controller {controller}");
                    if let Some(name) = &record.parameter {
                        label.push(' ');
                        label.push_str(name);
                    }
                    if n > 1
                        && let Observed::Midi(Msg::Control { value: start, .. }) = self.first.msg
                    {
                        format!("{label}, {start} to {value} in {n} steps")
                    } else {
                        format!("{label}, {value}")
                    }
                }
                Msg::PitchBend { value, .. } => format!("Pitch bend {value:+}"),
                Msg::Program { program, .. } => format!("Program {program}"),
                Msg::Start => "Start".into(),
                Msg::Continue => "Continue".into(),
                Msg::Stop => "Stop".into(),
                Msg::SongPosition { sixteenths } => format!("Position {sixteenths}/16"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::monitor::Dir;

    fn record(seq: u64, msg: Msg) -> Record {
        Record {
            seq,
            at: seq * 20_000_000,
            dir: Dir::In,
            client: 1,
            port: 0,
            msg: Observed::Midi(msg),
            parameter: None,
            decoded: None,
            sysex: vec![],
        }
    }

    fn sweep(seq: u64, channel: u8, controller: u8, value: u8) -> Record {
        record(
            seq,
            Msg::Control {
                channel,
                controller,
                value,
            },
        )
    }

    #[test]
    fn ports_and_directions_fold_separately_and_finish_in_receipt_order() {
        let mut events: Vec<_> = (1..=24).map(|i| record(i, Msg::Clock)).collect();
        events.push(Record {
            port: 1,
            ..record(25, Msg::Clock)
        });
        events.push(sweep(26, 4, 1, 64));
        events.push(Record {
            dir: Dir::Out,
            ..sweep(27, 4, 1, 64)
        });
        events.push(sweep(28, 4, 1, 72));
        events.push(sweep(29, 4, 1, 102));
        let rows = group(events.iter().map(|r| (r, "Keys", &Flow::Direct)));
        assert_eq!(
            rows.iter().map(|r| r.last.seq).collect::<Vec<_>>(),
            [24, 25, 27, 29]
        );
        assert_eq!(rows[0].message(), "Clock 24 ticks, 1 beat");
        assert_eq!(rows[3].message(), "Controller 1, 64 to 102 in 3 steps");
        assert_eq!(events.len(), 29);
    }

    #[test]
    fn a_channel_change_intervening_note_pedal_or_pause_splits_runs() {
        let events = [
            sweep(1, 1, 74, 25),
            sweep(2, 2, 74, 35),
            record(
                3,
                Msg::NoteOn {
                    channel: 2,
                    key: 60,
                    velocity: 113,
                },
            ),
            sweep(4, 2, 74, 45),
            sweep(5, 2, 71, 45),
            sweep(55, 2, 71, 50),
            sweep(56, 2, 64, 127),
            sweep(57, 2, 64, 0),
        ];
        let rows = group(events.iter().map(|r| (r, "Keys", &Flow::Direct)));
        assert_eq!(rows.len(), events.len());
        assert_eq!(rows[2].message(), "Note on C4, velocity 113");
    }
}
