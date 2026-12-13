//! The raw log can wrap several times during a dense ten-second sweep.
use super::{BTreeMap, Delivery, Msg};
use crate::{
    midi::router::{Outcome, Revision},
    model::routing::RouteId,
};

const WINDOW: u64 = 10_000_000_000;
const BIN: u64 = 100_000_000;

#[derive(Default, Debug, PartialEq)]
pub(crate) struct Counts {
    pub bars: Vec<(usize, usize)>,
    pub notes: usize,
    pub controllers: usize,
    pub other: usize,
    pub drops: BTreeMap<usize, usize>,
    pub suppressed: usize,
    pub not_sent: usize,
}

type Route = (u64, bool, RouteId);

#[derive(Default)]
pub(super) struct Traffic(BTreeMap<u64, BTreeMap<Route, (Revision, Counts)>>);

impl Traffic {
    pub(super) fn record(&mut self, at: u64, branches: &[Delivery]) {
        let bin = at / BIN;
        while self
            .0
            .first_key_value()
            .is_some_and(|(first, _)| bin.saturating_sub(*first) >= WINDOW / BIN)
        {
            self.0.pop_first();
        }
        for d in branches {
            let Some((studio, id)) = d.path.route else {
                continue;
            };
            let (revision, stats) = self
                .0
                .entry(bin)
                .or_default()
                .entry((d.epoch, studio, id))
                .or_insert_with(|| (d.revision.clone(), Counts::default()));
            if *revision != d.revision {
                *revision = d.revision.clone();
                *stats = Counts::default();
            }
            match d.outcome {
                Outcome::Passed(Msg::NoteOn { .. }) => stats.notes += 1,
                Outcome::Passed(Msg::NoteOff { .. }) => (),
                Outcome::Passed(Msg::Control { .. }) => stats.controllers += 1,
                Outcome::Passed(_) => stats.other += 1,
                Outcome::DroppedBy(rule) => *stats.drops.entry(rule).or_default() += 1,
                Outcome::Suppressed => stats.suppressed += 1,
                Outcome::NotSent => stats.not_sent += 1,
            }
        }
    }

    pub(super) fn counts(&self, now: u64, epoch: u64, revision: Revision, id: RouteId) -> Counts {
        let studio = matches!(revision, Revision::Studio(_));
        let bin = now / BIN;
        let mut total = Counts::default();
        let since = bin.saturating_sub(WINDOW / BIN - 1);
        for (at, stats) in self.0.range(since..=bin).filter_map(|(&at, routes)| {
            let (rev, stats) = routes.get(&(epoch, studio, id))?;
            (*rev == revision).then_some((at, stats))
        }) {
            total.bars.resize(50, (0, 0));
            let bar = &mut total.bars[49 - ((bin - at) / 2) as usize];
            bar.0 += stats.notes + stats.controllers + stats.other;
            bar.1 += stats.drops.values().sum::<usize>() + stats.suppressed + stats.not_sent;
            total.notes += stats.notes;
            total.controllers += stats.controllers;
            total.other += stats.other;
            total.suppressed += stats.suppressed;
            total.not_sent += stats.not_sent;
            for (&rule, &count) in &stats.drops {
                *total.drops.entry(rule).or_default() += count;
            }
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::router::{End, Path};
    use std::sync::Arc;

    #[test]
    fn count_only_the_selected_route_and_let_silence_expire_it() {
        let id = RouteId(8);
        let key = End::Virtual("Keys".into());
        let path = Arc::new(Path {
            route: Some((false, id)),
            from: key,
            to: End::Virtual("Bass".into()),
        });
        let branch = |epoch, outcome| Delivery {
            epoch,
            revision: Revision::Project(9),
            path: path.clone(),
            destination: "Bass".into(),
            outcome,
        };
        let mut traffic = Traffic::default();
        let press = Msg::NoteOn {
            channel: 0,
            key: 48,
            velocity: 90,
        };
        traffic.record(
            0,
            &[
                branch(3, Outcome::Passed(press)),
                branch(4, Outcome::NotSent),
            ],
        );
        traffic.record(
            BIN,
            &[
                branch(3, Outcome::DroppedBy(2)),
                branch(3, Outcome::Suppressed),
            ],
        );
        assert_eq!(
            traffic.counts(BIN, 3, Revision::Studio(Default::default()), id),
            Counts::default()
        );
        assert_eq!(
            traffic.counts(BIN, 3, Revision::Project(10), id),
            Counts::default()
        );
        assert_eq!(traffic.counts(BIN, 3, Revision::Project(9), id).notes, 1);
        assert_eq!(
            traffic.counts(WINDOW, 3, Revision::Project(9), id),
            Counts {
                bars: {
                    let mut bars = vec![(0, 0); 50];
                    bars[0] = (0, 2);
                    bars
                },
                drops: BTreeMap::from([(2, 1)]),
                suppressed: 1,
                ..Default::default()
            }
        );
        assert_eq!(
            traffic.counts(WINDOW + BIN, 3, Revision::Project(9), id),
            Counts::default()
        );
    }
}
