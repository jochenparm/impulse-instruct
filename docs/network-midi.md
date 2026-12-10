# Network MIDI on Ubuntu

Kapellmeister uses the ALSA ports that `rtpmidid` creates. The following steps connect two Kapellmeister instances on one Ubuntu 22.04 amd64 machine.

## Install the daemon

Download the upstream package and install it from the download directory. The package starts the system service. [Upstream v21.11 release](https://github.com/davidmoreno/rtpmidid/releases/tag/v21.11)

```bash
wget https://github.com/davidmoreno/rtpmidid/releases/download/v21.11/rtpmidid_21.11.2.g0edef_amd64.deb
sudo apt install ./rtpmidid_21.11.2.g0edef_amd64.deb
systemctl is-active rtpmidid
aconnect -l
```

Look for `active` and an ALSA client with a `Network` port. The system service normally listens on UDP 5004 and 5005.

## Connect a second daemon

Leave the service running. Start the second daemon in a terminal with its own name, two free consecutive UDP ports and a private control socket.

```bash
peer_dir=$(mktemp -d)
rtpmidid --name Loop-peer --port 25324 --host 127.0.0.1 \
  --control "$peer_dir/peer.sock" --connect Studio:127.0.0.1:5004
```

## Route between two apps

Use your running Kapellmeister as the sender. Start a receiver in another terminal. Its temporary home keeps its studio settings and songs separate and its MIDI clock runs without an audio device.

```bash
receiver_home=$(mktemp -d)
KAPELLMEISTER_HOME="$receiver_home" kapellmeister --mock --no-audio --port 57124
```

1. In the receiver's **MIDI routing**, connect the input named `Studio` under `rtpmidi Loop-peer` to a virtual output or a track. The subscription opens the network session.
2. In the sender's **MIDI routing**, find the new port under the system service's client. Its name contains `Loop-peer` and can include the subscribing application's name. Route a local input to it, or select it as a track's MIDI output.
3. Play the input or track. Open the receiver's **MIDI monitor** to see the notes arrive. Both apps expose their port names through `GET /api/midi/routes` and their messages through `GET /api/midi/monitor?since=0`. Use the advertised names when saving routes. ALSA client numbers can change on reconnect.

For a command-line receiver, run `aconnect -l` and give the current address of the second daemon's `Studio` port to `aseqdump -p CLIENT:PORT`. To send a MIDI file, find the resulting `Loop-peer/aseqdump` port on the system service and run `aplaymidi -p CLIENT:PORT example.mid` with that address. Stop the second daemon with Ctrl+C when finished.

This package passes notes, MIDI clock, Continue and Stop. It drops Song Position Pointer on this path. Use a direct ALSA connection when the remote transport needs to seek to a song position.
