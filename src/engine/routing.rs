//! Compile the signal graph once, off the audio thread. Every edge carries
//! post-fader audio except for explicit pre-fader sends.
use super::automation::Lag;
use super::meter::Meter;
use super::mix::{ChainPlan, GroupSend};
use crate::model::mixer::InsertInstance;
use crate::model::{Insert, InsertId, Project, StripRef};
use km_ipc::shm::MAX_FRAMES;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) enum Node {
    Track(usize),
    Bus(usize),
}

/// Keep samples outside the receiving helper until it has finished its
/// previous block. A late destination must never race a new source block.
pub(super) struct Key {
    pub insert: InsertId,
    source: Option<StripRef>,
    sender: Option<Arc<()>>,
    receiver: InsertInstance,
    pub delay: usize,
    pub meter: Arc<Meter>,
    pub block: [Vec<f32>; 2],
    line: Lag<[f32; 2]>,
}

impl Key {
    pub fn new(project: &Project, insert: &Insert) -> Self {
        let source = insert.sidechain.filter(|k| k.enabled).map(|k| k.source);
        let sender = source.and_then(|id| match id {
            StripRef::Track { track } => Some(project.track(track)?.allocation.clone()),
            StripRef::Bus { bus } => Some(project.bus(bus)?.allocation.clone()),
            StripRef::Master => None,
        });
        Self {
            insert: insert.id,
            source,
            sender,
            receiver: insert.instance(),
            delay: 0,
            meter: Arc::default(),
            block: [vec![0.; MAX_FRAMES], vec![0.; MAX_FRAMES]],
            line: Lag::new(0),
        }
    }

    pub fn feed(
        keys: &mut [Self],
        sends: &[usize],
        post: &[Vec<f32>; 2],
        frames: usize,
        fall: f32,
    ) {
        for &idx in sends {
            let key = &mut keys[idx];
            let [l, r] = &mut key.block;
            for i in 0..frames {
                [l[i], r[i]] = key
                    .line
                    .next(Some([post[0][i], post[1][i]]))
                    .unwrap_or_default();
            }
            key.meter.write(&l[..frames], &r[..frames], fall);
        }
    }

    pub fn adopt(&mut self, old: &mut [Self]) {
        // Undo can reuse either ID while samples are still in flight.
        let Some(sender) = &self.sender else { return };
        if let Some(key) = old.iter_mut().find(|k| {
            k.insert == self.insert
                && k.source == self.source
                && k.receiver == self.receiver
                && k.sender.as_ref().is_some_and(|s| Arc::ptr_eq(s, sender))
        }) {
            self.line.adopt(&mut key.line);
        }
    }
}

#[derive(Default)]
pub(super) struct Path {
    node: Option<Node>,
    pub input: usize,
    pub output: usize,
    pub hold: usize,
    pub sends: Vec<usize>,
}
impl Path {
    pub fn align(&self, chain: &mut Option<ChainPlan>) {
        if let Some(c) = chain {
            let track = matches!(self.node, Some(Node::Track(_)));
            c.align(track.then_some(self.input), self.hold);
        }
    }
}

pub(super) struct Routing {
    pub layers: Vec<Vec<Node>>,
    pub tracks: usize,
    pub master: usize,
    pub paths: BTreeMap<StripRef, Path>,
}

impl Routing {
    pub fn new<'a>(
        project: &Project,
        chains: impl Iterator<Item = (StripRef, Node, Option<&'a ChainPlan>, usize)>,
        master: Option<&ChainPlan>,
        keys: &mut [Key],
    ) -> Self {
        let chains: BTreeMap<_, _> = chains
            .map(|(strip, node, chain, own)| (strip, (node, chain, own)))
            .collect();
        let mut paths: BTreeMap<_, _> = chains
            .iter()
            .map(|(&id, &(node, _, _))| {
                (
                    id,
                    Path {
                        node: Some(node),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let mut tracks = 0;
        let mut mix = 0;
        let mut layers = Vec::new();
        // Keep ordinary returns together after the tracks. Only buses
        // feeding another strip's key must run earlier in the graph.
        let early: BTreeSet<_> = chains
            .values()
            .filter_map(|(_, c, _)| *c)
            .flat_map(|c| c.stages.iter().filter_map(|s| s.key))
            .filter_map(|i| keys[i].source)
            .collect();
        let mut order = project.signal_layers().expect("validated project");
        let mut returns = Vec::new();
        for row in &mut order {
            row.retain(|s| {
                if matches!(s, StripRef::Bus { .. }) && !early.contains(s) {
                    returns.push(*s);
                    false
                } else {
                    *s != StripRef::Master
                }
            });
        }
        let last = order.len();
        order.push(returns);
        for (index, row) in order.into_iter().enumerate() {
            let mut layer = Vec::new();
            for id in row {
                let Some(&(node, chain, own)) = chains.get(&id) else {
                    continue;
                };
                layer.push(node);
                let input = if index == last {
                    tracks
                } else {
                    paths[&id].input
                };
                let start = align(chain, input, &mut paths, keys);
                let output = start + own;
                let path = paths.get_mut(&id).unwrap();
                path.input = input;
                path.hold = start - input;
                path.output = output;
                mix = mix.max(output);
                if let StripRef::Track { track } = id {
                    tracks = tracks.max(output);
                    let t = project.track(track).unwrap();
                    for dest in t
                        .parent
                        .map(|track| StripRef::Track { track })
                        .into_iter()
                        .chain(t.sends.iter().map(|s| StripRef::Bus { bus: s.bus }))
                    {
                        let next = paths.get_mut(&dest).unwrap();
                        next.input = next.input.max(output);
                    }
                }
            }
            if !layer.is_empty() {
                layers.push(layer);
            }
        }
        align(master, mix, &mut paths, keys);
        Self {
            layers,
            tracks,
            master: mix,
            paths,
        }
    }

    pub fn destination(
        &self,
        parent: Option<crate::model::TrackId>,
        at: usize,
    ) -> Option<GroupSend> {
        let target = &self.paths[&StripRef::Track { track: parent? }];
        let Some(Node::Track(group)) = target.node else {
            unreachable!()
        };
        Some(GroupSend {
            group,
            delay: target.input - at,
        })
    }
}

/// A single hold before the audio inserts suffices. Each auxiliary line
/// waits for that hold and every insert preceding its own destination.
fn align(
    chain: Option<&ChainPlan>,
    input: usize,
    paths: &mut BTreeMap<StripRef, Path>,
    keys: &mut [Key],
) -> usize {
    let Some(chain) = chain else { return input };
    let stages = || {
        chain
            .stages
            .iter()
            .filter_map(|s| s.key.map(|i| (i, s.before)))
    };
    let mut start = input;
    for (i, before) in stages() {
        if let Some(source) = keys[i].source.and_then(|id| paths.get(&id)) {
            start = start.max(source.output.saturating_sub(before));
        }
    }
    for (i, before) in stages() {
        let key = &mut keys[i];
        if let Some(source) = key.source.and_then(|id| paths.get_mut(&id)) {
            key.delay = start + before - source.output;
            key.line = Lag::new(key.delay);
            source.sends.push(i);
        }
    }
    start
}
