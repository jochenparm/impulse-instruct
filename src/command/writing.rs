//! Musical automation transport. Only the owning musician can open a
//! pass or move a control. Unrelated project edits stay independent.
use super::{Author, Command, Performance, Project, Refusal, invalid};
use crate::model::{AutomationArm, AutomationMode, AutomationPass, LaneTarget, TrackId};
use std::sync::Arc;

pub(super) fn control(
    perf: &mut Performance,
    cmd: &Command,
    author: &Author,
    tick: u64,
) -> Result<(), Refusal> {
    if author.automated() {
        return Err(Refusal::UserOnly);
    }
    match cmd {
        Command::ArmAutomation {
            armed,
            punch_in,
            punch_out,
        } => {
            if perf.audition.is_some() {
                return invalid("stop auditioning before arming automation");
            }
            if *armed && perf.writing.is_some() {
                return invalid("finish writing before changing the automation punch");
            }
            perf.automation_arm = armed.then_some(AutomationArm {
                punch_in: *punch_in,
                punch_out: *punch_out,
            });
        }
        Command::TouchAutomation {
            track,
            target,
            value,
        } => {
            let Some(pass) = &mut perf.writing else {
                return invalid("start an armed Timeline pass first");
            };
            Arc::make_mut(pass)
                .touch(*track, *target, tick, *value)
                .map_err(Refusal::Invalid)?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

pub(super) fn follow(
    project: &mut Project,
    perf: &mut Performance,
    cmd: &Command,
    author: &Author,
    tick: u64,
) -> Result<(), Refusal> {
    if let Some(pass) = &perf.writing {
        if !pass.matches(project) {
            return invalid("finish writing before changing a recorded lane or punch range");
        }
        if perf.automation_arm.is_none()
            || !perf.playing
            || perf.audition.is_some()
            || matches!(
                cmd,
                Command::PlaySong
                    | Command::PlayTimeline
                    | Command::LaunchScene { .. }
                    | Command::LaunchClip { .. }
                    | Command::StopClip { .. }
            )
        {
            if author.automated() {
                return Err(Refusal::UserOnly);
            }
            pass.finish(project, tick);
            perf.writing = None;
        }
    }
    if perf.automation_arm.is_some()
        && perf.writing.is_none()
        && perf.playing
        && matches!(
            cmd,
            Command::ArmAutomation { armed: true, .. }
                | Command::PlayTimeline
                | Command::Play
                | Command::RecordTimeline { start: Some(_) }
        )
    {
        if author.automated() {
            return Err(Refusal::UserOnly);
        }
        perf.writing = AutomationPass::begin(project, perf, tick).map(Arc::new);
    }
    if !author.automated() {
        let override_line = |project: &mut Project, track: TrackId, target: LaneTarget| {
            let Some(t) = project.tracks.iter_mut().find(|t| t.id == track) else {
                return;
            };
            if let Some(i) = t
                .automation_lanes
                .iter()
                .position(|l| l.enabled && l.mode == AutomationMode::Read && l.target == target)
            {
                Arc::make_mut(&mut Arc::make_mut(t).automation_lanes[i]).enabled = false;
            }
        };
        match *cmd {
            Command::SetMix {
                track, gain, pan, ..
            } => {
                if gain.is_some() {
                    override_line(project, track, LaneTarget::Volume);
                }
                if pan.is_some() {
                    override_line(project, track, LaneTarget::Pan);
                }
            }
            Command::SetSend {
                track,
                bus,
                level: Some(_),
            }
            | Command::SetSendLevel { track, bus, .. } => {
                override_line(project, track, LaneTarget::Send { bus })
            }
            Command::SetParam { track, id, .. } => {
                override_line(project, track, LaneTarget::Parameter { insert: None, id })
            }
            Command::SetInsertParam { insert, id, .. } => {
                let target = LaneTarget::Parameter {
                    insert: Some(insert),
                    id,
                };
                if let Some(t) = project.tracks.iter().find(|t| target.available(t)) {
                    override_line(project, t.id, target);
                }
            }
            _ => {}
        }
    }
    Ok(())
}
