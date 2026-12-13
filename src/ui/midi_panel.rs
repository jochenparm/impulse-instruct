//! Unambiguous MIDI port choices for Studio and track routing.

use crate::midi::router::PortInfo;

pub(super) fn output_choice(ports: &[PortInfo], port: &PortInfo) -> (String, String) {
    port_choice(ports.iter().filter(|p| p.output), port)
}

pub(super) fn port_choice<'a>(
    ports: impl Iterator<Item = &'a PortInfo> + Clone,
    port: &PortInfo,
) -> (String, String) {
    let duplicate = ports
        .clone()
        .any(|p| p.addr() != port.addr() && p.name.eq_ignore_ascii_case(&port.name));
    if duplicate || crate::midi::router::find(ports, &port.name) != Some(port.addr()) {
        let address = format!("{}:{}", port.client, port.port);
        (format!("{} ({address})", port.name), address)
    } else {
        (port.name.clone(), port.name.clone())
    }
}
