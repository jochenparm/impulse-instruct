//! A plugin's state as one blob: `"KMV3"`, then the component's state and
//! the controller's state, each behind its length as `u32` LE.

use vst3::ComPtr;
use vst3::Steinberg::Vst::{IComponent, IComponentTrait, IEditController, IEditControllerTrait};
use vst3::Steinberg::{kNotImplemented, kResultOk};

use super::host::Stream;
use super::{check, raw};

const MAGIC: &[u8; 4] = b"KMV3";

fn frame(component: &[u8], controller: &[u8]) -> Result<Vec<u8>, String> {
    let mut blob = MAGIC.to_vec();
    for part in [component, controller] {
        let len = u32::try_from(part.len()).map_err(|_| "plugin state too large".to_string())?;
        blob.extend_from_slice(&len.to_le_bytes());
        blob.extend_from_slice(part);
    }
    Ok(blob)
}

/// The component's and the controller's state out of `blob`.
fn unframe(blob: &[u8]) -> Result<(&[u8], &[u8]), String> {
    fn part(rest: &[u8]) -> Option<(&[u8], &[u8])> {
        let (len, rest) = rest.split_first_chunk::<4>()?;
        rest.split_at_checked(u32::from_le_bytes(*len) as usize)
    }
    blob.strip_prefix(MAGIC)
        .and_then(part)
        .and_then(|(component, rest)| Some((component, part(rest)?)))
        .and_then(|(component, (controller, rest))| {
            rest.is_empty().then_some((component, controller))
        })
        .ok_or_else(|| "not a Kapellmeister VST3 state".to_string())
}

pub fn save(
    component: &ComPtr<IComponent>,
    controller: &ComPtr<IEditController>,
) -> Result<Vec<u8>, String> {
    let (component_state, controller_state) = (Stream::new(Vec::new()), Stream::new(Vec::new()));
    // SAFETY: both objects are live and used on the main thread; the
    // streams are live host objects for the length of the calls.
    let controller_bytes = unsafe {
        // A component that keeps nothing says so; any other answer is a failure.
        let answer = component.getState(raw(&component_state));
        if answer != kNotImplemented {
            check(answer, "IComponent::getState")?;
        }
        // A controller with no state of its own answers with an error.
        if controller.getState(raw(&controller_state)) == kResultOk {
            controller_state.take()
        } else {
            Vec::new()
        }
    };
    let component_bytes = component_state.take();
    // A plugin that keeps nothing has an empty state.
    if component_bytes.is_empty() && controller_bytes.is_empty() {
        return Ok(Vec::new());
    }
    frame(&component_bytes, &controller_bytes)
}

pub fn restore(
    component: &ComPtr<IComponent>,
    controller: &ComPtr<IEditController>,
    blob: &[u8],
) -> Result<(), String> {
    let (component_bytes, controller_bytes) = unframe(blob)?;
    // SAFETY: as in `save`; each stream lives until its statement ends,
    // past the call it is passed to.
    unsafe {
        check(
            component.setState(raw(&Stream::new(component_bytes.to_vec()))),
            "IComponent::setState",
        )?;
        // The controller only mirrors the component; one that has nothing
        // to mirror answers with an error, which is not a failed restore.
        controller.setComponentState(raw(&Stream::new(component_bytes.to_vec())));
        if !controller_bytes.is_empty() {
            controller.setState(raw(&Stream::new(controller_bytes.to_vec())));
        }
    }
    Ok(())
}

/// Show a freshly loaded controller the component's state.
pub fn sync_controller(component: &ComPtr<IComponent>, controller: &ComPtr<IEditController>) {
    let state = Stream::new(Vec::new());
    // SAFETY: as in `save`.
    unsafe {
        if component.getState(raw(&state)) == kResultOk {
            state.rewind();
            controller.setComponentState(raw(&state));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_states_come_back_out_of_the_blob() {
        let blob = frame(b"component", b"").unwrap();
        assert_eq!(unframe(&blob).unwrap(), (&b"component"[..], &b""[..]));
        let blob = frame(b"", b"controller").unwrap();
        assert_eq!(unframe(&blob).unwrap(), (&b""[..], &b"controller"[..]));
    }

    #[test]
    fn an_unknown_framing_is_an_error() {
        let good = frame(b"abc", b"de").unwrap();
        let mut trailing = good.clone();
        trailing.push(0);
        let mut long = good.clone();
        long[4] = 200;
        for bad in [
            &b""[..],
            b"KMV",
            b"VST3\x03\0\0\0abc\x02\0\0\0de",
            &good[..good.len() - 1],
            &trailing,
            &long,
        ] {
            assert!(unframe(bad).is_err(), "{bad:?}");
        }
    }
}
