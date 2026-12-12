//! Freeze the visible selection with its relative positions.
use super::*;

/// Visit exactly what a Timeline range would copy, rejecting unrepresentable
/// source offsets instead of wrapping a later pass around to the first pass.
pub(super) fn visit_range(
    p: &Project,
    tracks: &[TrackId],
    start: u64,
    end: u64,
    mut visit: impl FnMut(TrackId, ClipId, Location) -> Option<()>,
) -> Option<()> {
    let (start, end) = (u32::try_from(start).ok()?, u32::try_from(end).ok()?);
    let mut found = false;
    for &track in tracks {
        for x in &p.track(track)?.timeline {
            let left = x.start.max(start);
            let right = x.end().min(end);
            if left < right {
                let offset = x.offset.checked_add(left - x.start)?;
                visit(
                    track,
                    x.clip,
                    Location::Timeline {
                        start: left - start,
                        len: right - left,
                        offset,
                    },
                )?;
                found = true;
            }
        }
    }
    found.then_some(())
}

impl Payload {
    pub(super) fn copy(p: &Project, items: &Items) -> Option<Self> {
        match items {
            Items::Notes { clip, ids } if !ids.is_empty() => {
                let (_, c) = p.clip(*clip)?;
                let mut notes: Vec<_> = c
                    .notes
                    .iter()
                    .filter(|n| ids.contains(&n.id))
                    .map(note_spec)
                    .collect();
                if notes.len() != ids.len() {
                    return None;
                }
                let first = notes.iter().map(|n| n.start).min()?;
                for n in &mut notes {
                    n.start -= first;
                }
                return Some(Self::Notes(notes));
            }
            Items::Points {
                clip,
                target,
                ticks,
            } if !ticks.is_empty() => {
                let (t, c) = p.clip(*clip)?;
                let lane = c.automation.iter().find(|a| a.target == *target)?;
                let mut points: Vec<_> = lane
                    .points
                    .iter()
                    .copied()
                    .filter(|a| ticks.contains(&a.tick))
                    .collect();
                if points.len() != ticks.len() {
                    return None;
                }
                let first = points.first()?.tick;
                for a in &mut points {
                    a.tick -= first;
                }
                return Some(Self::Points {
                    device: Device::capture(t, *target)?,
                    id: target.id,
                    points,
                });
            }
            _ => {}
        }
        let mut entries = Vec::new();
        let mut materials = Vec::new();
        let mut source_ids = BTreeMap::new();
        let mut add = |track, clip, location| -> Option<()> {
            let (t, c) = p.clip(clip)?;
            if t.id != track {
                return None;
            }
            let content = if let Some(index) = source_ids.get(&clip) {
                *index
            } else {
                let idx = materials.len();
                materials.push(Material {
                    track_name: t.name.clone(),
                    role: t.role,
                    instrument: t.instrument.as_ref().map(|i| i.plugin.clone()),
                    inserts: t.inserts.iter().map(|i| i.plugin.clone()).collect(),
                    clip: c.clone(),
                    devices: c
                        .automation
                        .iter()
                        .map(|a| Device::capture(t, a.target))
                        .collect::<Option<_>>()?,
                });
                source_ids.insert(clip, idx);
                idx
            };
            entries.push(Entry {
                track: track_index(p, track)?,
                content,
                location,
            });
            Some(())
        };
        let mut first_track = None;
        match items {
            Items::Clips(cells) => {
                for c in cells {
                    let location = match c.scene {
                        Some(s) => {
                            let row = p.scenes.iter().position(|row| {
                                row.id == s && row.clips.get(&c.track) == Some(&c.clip)
                            })?;
                            Location::Scene(row)
                        }
                        None => Location::Unassigned,
                    };
                    add(c.track, c.clip, location)?;
                }
            }
            Items::Placements(ps) => {
                let first = ps.iter().map(|(_, x)| x.start).min()?;
                for (id, x) in ps {
                    if !p.track(*id)?.timeline.contains(x) {
                        return None;
                    }
                    add(
                        *id,
                        x.clip,
                        Location::Timeline {
                            start: x.start - first,
                            len: x.len,
                            offset: x.offset,
                        },
                    )?;
                }
            }
            Items::Time { tracks, start, end } => {
                first_track = tracks.iter().filter_map(|t| track_index(p, *t)).min();
                visit_range(p, tracks, *start, *end, add)?;
            }
            _ => return None,
        }
        let first = first_track.or_else(|| entries.iter().map(|e| e.track).min())?;
        let first_row = entries
            .iter()
            .filter_map(|e| match e.location {
                Location::Scene(row) => Some(row),
                _ => None,
            })
            .min()
            .unwrap_or(0);
        for e in &mut entries {
            e.track -= first;
            if let Location::Scene(row) = &mut e.location {
                *row -= first_row;
            }
        }
        (!entries.is_empty()).then_some(Self::Clips {
            materials,
            entries: entries.into(),
        })
    }
}
