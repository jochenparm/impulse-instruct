//! Signal dependencies are checked before a project can reach the mixer.
//! Bypass, mute, fader position and zero send amounts can all change live.
use super::{Insert, InsertId, Project, StripRef};
use std::collections::BTreeMap;

#[derive(Default)]
struct Node {
    inputs: usize,
    outputs: Vec<StripRef>,
}

impl Project {
    pub(crate) fn strips(&self) -> impl Iterator<Item = (StripRef, &[Insert])> {
        self.tracks
            .iter()
            .map(|t| (StripRef::Track { track: t.id }, t.inserts.as_slice()))
            .chain(
                self.buses
                    .iter()
                    .map(|b| (StripRef::Bus { bus: b.id }, b.inserts.as_slice())),
            )
            .chain([(StripRef::Master, self.master.inserts.as_slice())])
    }

    /// Can this insert take the source after its fader without feedback?
    pub fn can_key(&self, insert: InsertId, source: StripRef) -> bool {
        self.insert(insert).is_some_and(|(target, _, i)| {
            !i.midi_effect
                && source != StripRef::Master
                && self.layers_with(Some((source, target))).is_ok()
        })
    }

    /// Independent strips in each layer may render in parallel.
    pub(crate) fn signal_layers(&self) -> Result<Vec<Vec<StripRef>>, String> {
        self.layers_with(None)
    }

    fn layers_with(
        &self,
        trial: Option<(StripRef, StripRef)>,
    ) -> Result<Vec<Vec<StripRef>>, String> {
        let mut nodes: BTreeMap<_, _> = self
            .strips()
            .map(|(strip, _)| (strip, Node::default()))
            .collect();
        let mut edge = |from: StripRef, to: StripRef| -> Result<(), String> {
            let missing = || "the routing source or destination is missing".to_owned();
            nodes.get_mut(&from).ok_or_else(missing)?.outputs.push(to);
            nodes.get_mut(&to).ok_or_else(missing)?.inputs += 1;
            Ok(())
        };
        for track in &self.tracks {
            let from = StripRef::Track { track: track.id };
            edge(
                from,
                track
                    .parent
                    .map_or(StripRef::Master, |track| StripRef::Track { track }),
            )?;
            for send in &track.sends {
                edge(from, StripRef::Bus { bus: send.bus })?;
            }
        }
        for bus in &self.buses {
            edge(StripRef::Bus { bus: bus.id }, StripRef::Master)?;
        }
        for (target, inserts) in self.strips() {
            for i in inserts {
                let Some(key) = i.sidechain else { continue };
                if i.midi_effect
                    || key.source == StripRef::Master
                    || key.source == target
                    || (!key.enabled && self.inserts(key.source).is_none())
                {
                    return Err(
                        "a sidechain needs a track, group or bus feeding an audio effect".into(),
                    );
                }
                if key.enabled {
                    edge(key.source, target)?;
                }
            }
        }
        if let Some((from, to)) = trial {
            edge(from, to)?;
        }

        let mut ready: Vec<_> = self
            .strips()
            .map(|(s, _)| s)
            .filter(|s| nodes[s].inputs == 0)
            .collect();
        let mut layers = Vec::new();
        while !ready.is_empty() {
            let mut next = Vec::new();
            for strip in &ready {
                for dest in nodes.remove(strip).unwrap().outputs {
                    let count = &mut nodes.get_mut(&dest).unwrap().inputs;
                    *count -= 1;
                    if *count == 0 {
                        next.push(dest);
                    }
                }
            }
            layers.push(ready);
            ready = next;
        }
        if !nodes.is_empty() {
            return Err("routing would create a feedback loop".into());
        }
        Ok(layers)
    }
}
