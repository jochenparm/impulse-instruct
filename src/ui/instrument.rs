use km_ipc::wire::ParamInfo;

pub(crate) fn plain_value(p: &ParamInfo, knob: f32) -> f64 {
    let mut at = f64::from(knob.clamp(0.0, 1.0));
    if p.steps > 0 {
        let steps = f64::from(p.steps);
        at = (at * steps).round() / steps;
    }
    (p.min + at * (p.max - p.min)).clamp(p.min, p.max)
}
