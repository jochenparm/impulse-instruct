#!/usr/bin/env bash
# Run one command on a private X11 display with a window manager for plugin editors.
set -euo pipefail

usage="Usage: $0 COMMAND [ARG ...]"
case ${1:-} in
  -h|--help) echo "$usage"; exit 0 ;;
  '') echo "$usage" >&2; exit 2 ;;
esac

for tool in Xvfb xauth mcookie openbox xprop; do
  if ! command -v "$tool" >/dev/null; then
    echo "Missing $tool. See the virtual display packages in docs/dev-setup.md." >&2
    exit 127
  fi
done

unset WAYLAND_DISPLAY WAYLAND_SOCKET
export LIBGL_ALWAYS_SOFTWARE=1
XAUTHORITY=$(mktemp -t kapellmeister-xauth.XXXXXXXX)
export XAUTHORITY
server=
wm=
cleanup() {
  if [[ -n "$wm" ]]; then kill "$wm" 2>/dev/null || true; wait "$wm" 2>/dev/null || true; fi
  if [[ -n "$server" ]]; then kill "$server" 2>/dev/null || true; wait "$server" 2>/dev/null || true; fi
  rm -f -- "$XAUTHORITY"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Xvfb reads the cookie before starting, chooses and locks an unused display
# itself, and writes its number only when it is accepting connections.
cookie=$(mcookie)
xauth -f "$XAUTHORITY" add :0 MIT-MAGIC-COOKIE-1 "$cookie"
coproc XVFB { exec Xvfb -displayfd 1 -screen 0 1920x1080x24 -nolisten tcp -auth "$XAUTHORITY"; }
server=$XVFB_PID
if ! read -r -t 10 number <&"${XVFB[0]}" || [[ ! $number =~ ^[0-9]+$ ]]; then
  echo 'Xvfb did not publish its display number' >&2
  exit 1
fi
export DISPLAY=:$number
xauth -f "$XAUTHORITY" add "$DISPLAY" MIT-MAGIC-COOKIE-1 "$cookie"
openbox --sm-disable >&2 &
wm=$!
deadline=$((SECONDS + 10))
until xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id'; do
  if ! kill -0 "$wm" 2>/dev/null || (( SECONDS >= deadline )); then
    echo "Openbox did not become ready on $DISPLAY" >&2
    exit 1
  fi
  sleep 0.1
done
export KM_XVFB=1
"$@"
