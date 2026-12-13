use std::ffi::CString;
use std::time::Duration;

use alsa::Direction;
use alsa::seq::{
    Addr, EvCtrl, EvNote, Event, EventType, PortCap, PortSubscribeIter, PortType, QuerySubsType,
    Seq,
};

pub(crate) struct Keyboard {
    seq: Seq,
    queue: i32,
    pub addr: Addr,
}

impl Keyboard {
    pub fn open() -> Self {
        let seq = Seq::open(None, Some(Direction::Playback), false).expect("open ALSA sequencer");
        let client = seq.client_id().unwrap();
        let name = CString::new(format!("KM acceptance keyboard {client}")).unwrap();
        seq.set_client_name(&name).unwrap();
        let port = seq
            .create_simple_port(
                c"Keys",
                PortCap::READ | PortCap::SUBS_READ,
                PortType::MIDI_GENERIC | PortType::APPLICATION,
            )
            .unwrap();
        let queue = seq.alloc_queue().unwrap();
        seq.control_queue(queue, EventType::Start, 0, None).unwrap();
        seq.drain_output().unwrap();
        Self {
            seq,
            queue,
            addr: Addr { client, port },
        }
    }

    pub fn subscriber(&self, client: i32) -> Option<Addr> {
        PortSubscribeIter::new(&self.seq, self.addr, QuerySubsType::READ)
            .map(|s| s.get_dest())
            .find(|dest| dest.client == client)
    }

    pub fn subscribed_by(&self, client: i32) -> bool {
        self.subscriber(client).is_some()
    }

    pub fn control_to(&self, dest: Addr, channel: u8, controller: u8, value: u8) {
        let control = EvCtrl {
            channel,
            param: controller.into(),
            value: value.into(),
        };
        self.send_to(dest, Event::new(EventType::Controller, &control));
    }

    pub fn bend_to(&self, dest: Addr, value: i16) {
        let bend = EvCtrl {
            channel: 0,
            param: 0,
            value: value.into(),
        };
        self.send_to(dest, Event::new(EventType::Pitchbend, &bend));
    }

    fn send_to(&self, dest: Addr, mut event: Event<'_>) {
        event.set_source(self.addr.port);
        event.set_dest(dest);
        event.set_direct();
        self.seq.event_output_direct(&mut event).unwrap();
    }

    pub fn key_to(&self, dest: Addr, key: u8, down: bool) {
        let kind = if down {
            EventType::Noteon
        } else {
            EventType::Noteoff
        };
        let note = EvNote {
            note: key,
            velocity: if down { 94 } else { 0 },
            ..EvNote::default()
        };
        self.send_to(dest, Event::new(kind, &note));
    }

    pub fn note_to(&self, client: i32, pitch: u8, velocity: u8, duration_ms: u32) {
        // Other applications can subscribe too. Play only to the test app's subscription.
        let dest = self
            .subscriber(client)
            .expect("test app subscribed to the keyboard");
        let note = EvNote {
            note: pitch,
            velocity,
            duration: duration_ms,
            ..EvNote::default()
        };
        let mut event = Event::new(EventType::Note, &note);
        event.set_source(self.addr.port);
        event.set_dest(dest);
        event.schedule_real(self.queue, true, Duration::ZERO);
        self.seq.event_output_direct(&mut event).unwrap();
    }
}
