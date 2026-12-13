//! Signal dependencies are checked before a project can reach the mixer.
//! Bypass, mute, fader position and zero send amounts can all change live.
use super::{Insert, InsertId, Project, StripRef};
use std::collections::{BTreeMap, BTreeSet};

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
        self.key_sources(insert).contains(&source)
    }

    /// Adding an edge into the target makes a cycle exactly when the target
    /// already reaches the source. Propagate that exclusion in render order.
    pub(crate) fn key_sources(&self, insert: InsertId) -> BTreeSet<StripRef> {
        let Some((target, _, effect)) = self.insert(insert) else {
            return BTreeSet::new();
        };
        if effect.midi_effect {
            return BTreeSet::new();
        }
        let mut downstream = BTreeSet::from([target, StripRef::Master]);
        let mut sources = BTreeSet::new();
        self.layers_with(|strip, outputs| {
            if downstream.contains(&strip) {
                downstream.extend(outputs.iter().copied());
            } else {
                sources.insert(strip);
            }
        })
        .map(|_| sources)
        .unwrap_or_default()
    }

    /// Independent strips in each layer may render in parallel.
    pub(crate) fn signal_layers(&self) -> Result<Vec<Vec<StripRef>>, String> {
        self.layers_with(|_, _| {})
    }

    fn layers_with(
        &self,
        mut visit: impl FnMut(StripRef, &[StripRef]),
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

        let mut ready: Vec<_> = self
            .strips()
            .map(|(s, _)| s)
            .filter(|s| nodes[s].inputs == 0)
            .collect();
        let mut layers = Vec::new();
        while !ready.is_empty() {
            let mut next = Vec::new();
            for strip in &ready {
                let outputs = nodes.remove(strip).unwrap().outputs;
                visit(*strip, &outputs);
                for dest in outputs {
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
