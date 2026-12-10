//! OSC packets become ordinary conductor transactions. A bundle is one undo step.
use std::net::{IpAddr, SocketAddr, UdpSocket};

use rosc::{OscMessage, OscPacket, OscType};
use serde_json::{Map, Value, json};

use crate::api::guard::{Guard, check_request};
use crate::command::{
    At, Author, Command, Transaction,
    catalog::{COMMAND_TOOLS, from_named},
};
use crate::conductor::Handle;

fn scalar(v: &OscType) -> Result<Value, String> {
    Ok(match v {
        OscType::Int(i) => json!(i),
        OscType::Long(i) => json!(i),
        OscType::Float(f) if f.is_finite() => json!(f),
        OscType::Double(f) if f.is_finite() => json!(f),
        OscType::Bool(b) => json!(b),
        OscType::String(s) => json!(s),
        OscType::Nil => Value::Null,
        _ => return Err("unsupported OSC argument type".into()),
    })
}

fn named(name: &str, values: &[OscType]) -> Result<Command, String> {
    let args = match values {
        [] => Map::new(),
        [OscType::String(s)] if s.trim_start().starts_with('{') => {
            serde_json::from_str(s).map_err(|e| format!("invalid OSC argument object: {e}"))?
        }
        [one] => {
            let Some(tool) = COMMAND_TOOLS.get(name) else {
                return Err(format!("unknown command {name}"));
            };
            let Some([key]) = tool.parameters["required"].as_array().map(Vec::as_slice) else {
                return Err(format!("{name} expects a JSON object of named arguments"));
            };
            Map::from_iter([(key.as_str().unwrap().to_owned(), scalar(one)?)])
        }
        _ => {
            return Err(format!(
                "{name} expects one JSON object or one scalar argument"
            ));
        }
    };
    from_named(name, args)
}

fn message(msg: &OscMessage, at: &mut At) -> Result<Command, String> {
    let address = msg.addr.as_str();
    if let Some(name) = address.strip_prefix("/kapellmeister/next_bar/") {
        *at = At::NextBar;
        return named(name, &msg.args);
    }
    if let Some(name) = address.strip_prefix("/kapellmeister/cmd/") {
        return named(name, &msg.args);
    }
    if let Some(path) = address.strip_prefix("/kapellmeister/track/")
        && let Some((id, param)) = path.split_once('/')
        && matches!(param, "gain" | "pan" | "solo" | "mute")
    {
        let track: u32 = id.parse().map_err(|_| "invalid OSC track id")?;
        let [v] = msg.args.as_slice() else {
            return Err("a mixer control takes one value".into());
        };
        let mut v = scalar(v)?;
        if matches!(param, "solo" | "mute")
            && let Some(n) = v.as_f64()
        {
            v = Value::Bool(n != 0.0);
        }
        return from_named(
            "set_mix",
            Map::from_iter([("track".into(), json!(track)), (param.into(), v)]),
        );
    }
    let name = match address {
        "/kapellmeister/play" | "/impulse/sequencer/play" => "play",
        "/kapellmeister/stop" | "/impulse/sequencer/stop" => "stop",
        "/kapellmeister/tempo" | "/impulse/sequencer/bpm" => "set_tempo",
        _ => return Err("unknown OSC address".into()),
    };
    named(name, &msg.args)
}

fn unpack(packet: &OscPacket, at: &mut At, cmds: &mut Vec<Command>) -> Result<(), String> {
    match packet {
        OscPacket::Message(m) => cmds.push(message(m, at)?),
        OscPacket::Bundle(b) => {
            if b.timetag.seconds != 0 || b.timetag.fractional > 1 {
                return Err("use an immediate bundle or /kapellmeister/next_bar/<command>".into());
            }
            for child in &b.content {
                unpack(child, at, cmds)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn translate(mut packet: OscPacket, guard: &Guard) -> Result<Transaction, String> {
    if guard.token.is_some() {
        let OscPacket::Bundle(bundle) = &mut packet else {
            return Err("OSC authentication required".into());
        };
        let Some(OscPacket::Message(m)) = bundle.content.first() else {
            return Err("OSC authentication required".into());
        };
        let [OscType::String(token)] = m.args.as_slice() else {
            return Err("OSC authentication required".into());
        };
        if m.addr != "/kapellmeister/auth"
            || check_request(guard, None, None, Some(&format!("Bearer {token}"))).is_err()
        {
            return Err("OSC authentication required".into());
        }
        bundle.content.remove(0);
    }
    let mut at = At::Now;
    let mut cmds = Vec::new();
    unpack(&packet, &mut at, &mut cmds)?;
    if cmds.is_empty() {
        return Err("empty OSC bundle".into());
    }
    Ok(Transaction {
        author: Author::Osc,
        label: "OSC".into(),
        at,
        cmds,
    })
}

pub fn start(host: IpAddr, port: u16, guard: Guard, handle: Handle) -> std::io::Result<SocketAddr> {
    let sock = UdpSocket::bind((host, port))?;
    let addr = sock.local_addr()?;
    std::thread::Builder::new()
        .name("osc".into())
        .spawn(move || {
            let mut bytes = [0u8; 65535];
            loop {
                let size = match sock.recv(&mut bytes) {
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        log::error!("OSC receive: {e}");
                        break;
                    }
                };
                let result = rosc::decoder::decode_udp(&bytes[..size])
                    .map_err(|_| "invalid OSC packet".to_owned())
                    .and_then(|(rest, p)| {
                        if rest.is_empty() {
                            translate(p, &guard)
                        } else {
                            Err("trailing data in OSC packet".into())
                        }
                    });
                match result {
                    Ok(mut tx) => {
                        let what = crate::command::digest::describe(
                            &tx.cmds[0],
                            &handle.view().session.project,
                        );
                        tx.label = if tx.cmds.len() == 1 {
                            what
                        } else {
                            format!("{what} (+{} more)", tx.cmds.len() - 1)
                        };
                        handle.submit(tx);
                    }
                    Err(e) => log::debug!("OSC: {e}"),
                }
            }
        })?;
    Ok(addr)
}
