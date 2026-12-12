//! Recreate the captured material as one conductor transaction.
use super::*;

impl Location {
    fn scene_offset(self) -> usize {
        match self {
            Self::Scene(row) => row,
            _ => 0,
        }
    }
}

fn clip_origin(
    p: &Project,
    selection: &EditSelection,
    entries: &[Entry],
) -> Option<(usize, Option<usize>)> {
    let base = match selection.clip_paste_track() {
        Some(t) => track_index(p, t)?,
        None => 0,
    };
    let scene = match selection.cursor {
        Some(Cursor::Scene(_, id)) => Some(p.scenes.iter().position(|s| s.id == id)?),
        None if matches!(selection.focus, Selection::None)
            && entries
                .iter()
                .any(|e| matches!(e.location, Location::Scene(_))) =>
        {
            Some(0)
        }
        _ => None,
    };
    Some((base, scene))
}

/// Check the actual rows and tracks the paste will replace; missing destinations are created.
fn writable_clip_origin(
    p: &Project,
    selection: &EditSelection,
    materials: &[Material],
    entries: &[Entry],
) -> Option<(usize, Option<usize>)> {
    let (base, scene) = clip_origin(p, selection, entries)?;
    for entry in entries {
        let index = base.checked_add(entry.track)?;
        if let Some(track) = p.tracks.get(index) {
            let replaced = match scene {
                Some(first) => p
                    .scenes
                    .get(first.checked_add(entry.location.scene_offset())?)
                    .and_then(|row| row.clips.get(&track.id))
                    .copied(),
                None => None,
            };
            writable(p, track.id, replaced)?;
            for lane in &materials[entry.content].clip.automation {
                writable_param(p, track.id, lane.target)?;
            }
        }
    }
    Some((base, scene))
}

fn same_slot<T>(pressed: &[Arc<T>], current: &[Arc<T>], offset: usize) -> bool {
    match (pressed.get(offset), current.get(offset)) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        // The plan will append the missing destinations. Keep its relative layout.
        (None, None) => pressed.len() == current.len(),
        _ => false,
    }
}

// A shortened clip keeps later points, but the lane command only accepts
// visible ticks. Cover them during the write and restore the end in the same edit.
fn lane_write_len(visible: u32, last: Option<u32>) -> Option<u32> {
    match last {
        Some(tick) if tick >= visible => tick.checked_add(1),
        _ => Some(visible),
    }
}

impl Payload {
    /// A context click can address several rows and columns relative to the pressed cell.
    pub(super) fn same_destinations(
        &self,
        pressed: &Project,
        current: &Project,
        selection: &EditSelection,
    ) -> bool {
        let Self::Clips { entries, .. } = self else {
            // The context menu has already verified the editor's track and clip.
            return true;
        };
        let Some((old_track, old_scene)) = clip_origin(pressed, selection, entries) else {
            return false;
        };
        let Some((track, scene)) = clip_origin(current, selection, entries) else {
            return false;
        };
        entries.iter().all(|entry| {
            same_slot(
                &pressed.tracks[old_track..],
                &current.tracks[track..],
                entry.track,
            ) && match (old_scene, scene) {
                (Some(a), Some(b)) => same_slot(
                    &pressed.scenes[a..],
                    &current.scenes[b..],
                    entry.location.scene_offset(),
                ),
                (None, None) => true,
                _ => false,
            }
        })
    }

    pub(super) fn can_paste(&self, p: &Project, selection: &EditSelection) -> bool {
        match self {
            Self::Clips { materials, entries } => {
                writable_clip_origin(p, selection, materials, entries).is_some()
            }
            Self::Notes(_) => editor_destination(p, selection).is_some(),
            Self::Points { device, id, .. } => {
                point_destination(p, selection, device, *id).is_some()
            }
        }
    }

    pub(super) fn plan(&self, p: &Project, selection: &EditSelection) -> Option<Vec<Command>> {
        let mut cmds = Vec::new();
        match self {
            Self::Notes(notes) => {
                let (_, clip, tick) = editor_destination(p, selection)?;
                let mut notes = notes.clone();
                let mut end = clip.len;
                for n in &mut notes {
                    n.start = tick.checked_add(n.start)?;
                    end = end.max(n.start.checked_add(n.len)?);
                }
                if end != clip.len {
                    cmds.push(Command::SetClipLength {
                        clip: clip.id,
                        len: end,
                    });
                }
                cmds.push(Command::AddNotes {
                    clip: clip.id,
                    notes,
                });
            }
            Self::Points { device, id, points } => {
                let (clip, tick, target) = point_destination(p, selection, device, *id)?;
                let mut merged = clip
                    .automation
                    .iter()
                    .find(|a| a.target == target)
                    .map_or_else(Vec::new, |a| a.points.clone());
                let last = merged.last().map(|p| p.tick);
                let mut end = clip.len;
                for point in points {
                    let tick = tick.checked_add(point.tick)?;
                    end = end.max(tick.checked_add(1)?);
                    merged.push(AutoPoint { tick, ..*point });
                }
                let len = lane_write_len(end, last)?;
                if len != clip.len {
                    cmds.push(Command::SetClipLength { clip: clip.id, len });
                }
                cmds.push(Command::SetAutomation {
                    clip: clip.id,
                    target,
                    points: merged,
                });
                if len != end {
                    cmds.push(Command::SetClipLength {
                        clip: clip.id,
                        len: end,
                    });
                }
            }
            Self::Clips { materials, entries } => {
                let (base, scene) = writable_clip_origin(p, selection, materials, entries)?;
                let tick = match selection.cursor {
                    Some(Cursor::TimelineInsert(_, tick)) => Some(tick),
                    Some(Cursor::Timeline(_, t)) => Some(match &selection.items {
                        Items::Placements(ps) => ps.iter().map(|(_, p)| p.end()).max()?,
                        Items::Time { end, .. } => u32::try_from(*end).ok()?,
                        _ => u32::try_from(t).ok()?,
                    }),
                    _ => None,
                };
                let mut next = p.next_id;
                let mut allocate = || {
                    let id = next;
                    next = next.checked_add(1)?;
                    Some(id)
                };
                let mut tracks: Vec<_> = p.tracks.iter().map(|t| t.id).collect();
                let mut scenes: Vec<_> = p.scenes.iter().map(|s| s.id).collect();
                let mut placed = BTreeMap::new();
                let mut new_strips = BTreeMap::new();
                for entry in entries.iter() {
                    let idx = base.checked_add(entry.track)?;
                    while tracks.len() <= idx {
                        let track = TrackId(allocate()?);
                        let template = entries
                            .iter()
                            .find(|e| base + e.track == tracks.len())
                            .map(|e| &materials[e.content]);
                        tracks.push(track);
                        cmds.push(Command::AddTrack {
                            name: template.map_or_else(
                                || format!("Track {}", tracks.len()),
                                |m| m.track_name.clone(),
                            ),
                            role: template.map(|m| m.role),
                        });
                        if let Some(m) = template {
                            if m.instrument.is_some() {
                                cmds.push(Command::SetInstrument {
                                    track,
                                    plugin: m.instrument.clone(),
                                });
                            }
                            let mut inserts = Vec::new();
                            for effect in &m.inserts {
                                let id = crate::model::InsertId(allocate()?);
                                cmds.push(crate::ui::next::devices::add_effect(
                                    crate::model::StripRef::Track { track },
                                    &effect.key,
                                    effect.midi,
                                    None,
                                )?);
                                inserts.push(id);
                            }
                            new_strips.insert(track, inserts);
                        }
                    }
                    let track = tracks[idx];
                    let material = &materials[entry.content];
                    let id = if let Some(id) = placed.get(&(track, entry.content)) {
                        *id
                    } else {
                        let id = ClipId(allocate()?);
                        cmds.push(Command::AddClip {
                            track,
                            name: Some(material.clip.name.clone()),
                            bars: Some(1),
                            launch: None,
                            notes: None,
                        });
                        let clip = &material.clip;
                        let last = clip
                            .automation
                            .iter()
                            .filter_map(|a| a.points.last().map(|p| p.tick))
                            .max();
                        let len = lane_write_len(clip.len, last)?;
                        cmds.push(Command::SetClipLength { clip: id, len });
                        if !clip.notes.is_empty() {
                            cmds.push(Command::AddNotes {
                                clip: id,
                                notes: clip.notes.iter().map(note_spec).collect(),
                            });
                        }
                        for (lane, points) in material.clip.midi_lanes() {
                            cmds.push(Command::SetMidiLane {
                                clip: id,
                                lane,
                                points,
                                allow_tail: true,
                            });
                        }
                        for (a, device) in clip.automation.iter().zip(&material.devices) {
                            let target = if let Some(inserts) = new_strips.get(&track) {
                                ParamTarget {
                                    id: a.target.id,
                                    insert: match device {
                                        Device::Instrument(_) => None,
                                        Device::Insert(index, _) => Some(*inserts.get(*index)?),
                                    },
                                }
                            } else {
                                device.destination(p.track(track).map(Arc::as_ref), a.target.id)?
                            };
                            writable_param(p, track, target)?;
                            cmds.push(Command::SetAutomation {
                                clip: id,
                                target,
                                points: a.points.clone(),
                            });
                        }
                        if len != clip.len {
                            cmds.push(Command::SetClipLength {
                                clip: id,
                                len: clip.len,
                            });
                        }
                        placed.insert((track, entry.content), id);
                        id
                    };
                    match (scene, tick, entry.location) {
                        (Some(first), _, loc) => {
                            let row = first.checked_add(loc.scene_offset())?;
                            while scenes.len() <= row {
                                scenes.push(crate::model::SceneId(allocate()?));
                                cmds.push(Command::AddScene {
                                    name: format!("Scene {}", scenes.len()),
                                });
                            }
                            let scene = scenes[row];
                            if cmds.iter().any(|c|matches!(c,Command::SetSceneClip{scene:s,track:t,..} if (*s,*t)==(scene,track))){return None;}
                            cmds.push(Command::SetSceneClip {
                                scene,
                                track,
                                clip: Some(id),
                            });
                        }
                        (_, Some(first), loc) => {
                            let (delta, len, offset) = match loc {
                                Location::Timeline { start, len, offset } => (start, len, offset),
                                Location::Scene(row) => {
                                    let meter = p.meter();
                                    let bar = meter.bar_of(u64::from(first));
                                    let to = bar + u64::from(u32::try_from(row).ok()?);
                                    let span = meter.tick_of_bar(to) - meter.tick_of_bar(bar);
                                    (u32::try_from(span).ok()?, material.clip.len, 0)
                                }
                                Location::Unassigned => (0, material.clip.len, 0),
                            };
                            cmds.push(Command::PlaceClip {
                                clip: id,
                                start: first.checked_add(delta)?,
                                len,
                                offset: Some(offset),
                            });
                        }
                        (_, None, Location::Timeline { start, len, offset }) => {
                            cmds.push(Command::PlaceClip {
                                clip: id,
                                start,
                                len,
                                offset: Some(offset),
                            })
                        }
                        _ => {}
                    }
                }
            }
        }
        Some(cmds)
    }
}

fn editor_destination<'a>(p: &'a Project, s: &EditSelection) -> Option<(&'a Track, &'a Clip, u32)> {
    let Selection::Clip(t, id) = s.focus else {
        return None;
    };
    let (track, clip) = p.clip(id)?;
    let tick = match s.cursor {
        Some(Cursor::Editor(c, tick) | Cursor::Lane(c, _, tick)) if c == id => tick,
        _ => 0,
    };
    writable(p, track.id, Some(clip.id))?;
    (track.id == t).then_some((track, clip, tick))
}

fn point_destination<'a>(
    p: &'a Project,
    selection: &EditSelection,
    device: &Device,
    id: u32,
) -> Option<(&'a Clip, u32, ParamTarget)> {
    let (track, clip, tick) = editor_destination(p, selection)?;
    let target = match selection.cursor {
        Some(Cursor::Lane(_, target, _)) => target,
        _ => device.destination(Some(track), id)?,
    };
    writable_param(p, track.id, target)?;
    Some((clip, tick, target))
}

fn writable(p: &Project, t: TrackId, c: Option<ClipId>) -> Option<()> {
    (!p.locks.contains(&LockTarget::Track(t))
        && !c.is_some_and(|id| p.locks.contains(&LockTarget::Clip(id))))
    .then_some(())
}
fn writable_param(p: &Project, track: TrackId, target: ParamTarget) -> Option<()> {
    (!p.locks.contains(&LockTarget::Param {
        track,
        id: target.id,
    }))
    .then_some(())
}
