#!/usr/bin/env bash
# Run one command on a private X11 display with a window manager for plugin editors.
set -euo pipefail

usage="Usage: $0 COMMAND [ARG ...]"
case ${1:-} in
  -h|--help) echo "$usage"; exit 0 ;;
  '') echo "$usage" >&2; exit 2 ;;
esac

for tool in Xvfb xauth mcookie openbox xprop xmessage xwininfo; do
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
probe=
# SIGTERM process $1, then SIGKILL it if it still runs after $2 polls of 50 ms.
terminate() {
  local poll
  kill "$1" 2>/dev/null || return 0
  for ((poll = 0; poll < $2; poll++)); do
    kill -0 "$1" 2>/dev/null || return 0
    sleep 0.05
  done
  kill -KILL "$1" 2>/dev/null || true
}
stop_server() {
  if [[ -z "$server" ]]; then return 0; fi
  # Give Xvfb time to remove its socket and lock before forcing a stuck start to end.
  terminate "$server" 20
  server_status=0
  wait "$server" || server_status=$?
  server=
}
stop_probe() {
  if [[ -n "$probe" ]]; then
    terminate "$probe" 20
    wait "$probe" 2>/dev/null || true
    probe=
  fi
}
cleanup() {
  stop_probe
  # A window manager that ignores SIGTERM must not keep the command from ending.
  if [[ -n "$wm" ]]; then terminate "$wm" 60; wait "$wm" 2>/dev/null || true; fi
  stop_server
  rm -f -- "$XAUTHORITY"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Xvfb reads the cookie before starting, chooses and locks an unused display
# itself, and writes its number only when it is accepting connections.
cookie=$(mcookie)
xauth -f "$XAUTHORITY" add :0 MIT-MAGIC-COOKIE-1 "$cookie"
for attempt in 1 2; do
  echo "Starting Xvfb (attempt $attempt/2)" >&2
  # Keep the readiness pipe separate from the server's own diagnostic output.
  exec {ready_fd}< <(exec Xvfb -displayfd 3 -screen 0 1920x1080x24 -nolisten tcp -auth "$XAUTHORITY" 3>&1 >&2)
  server=$!
  read_status=0
  IFS= read -r -t 10 -u "$ready_fd" number || read_status=$?
  exec {ready_fd}<&-
  if (( read_status == 0 )) && [[ $number =~ ^[0-9]+$ ]]; then
    break
  elif (( read_status > 128 )); then
    reason="timed out waiting 10s for a display number"
  elif (( read_status != 0 )); then
    reason="readiness pipe closed before a display number"
  else
    printf -v reason 'invalid display number %q' "$number"
  fi
  stop_server
  echo "Xvfb startup attempt $attempt/2 failed: $reason (process status $server_status after cleanup)" >&2
  if (( attempt == 2 )); then exit 1; fi
done
export DISPLAY=:$number
xauth -f "$XAUTHORITY" add "$DISPLAY" MIT-MAGIC-COOKIE-1 "$cookie"
# The standard supporting-window property is set before Openbox finishes startup.
openbox --sm-disable --startup 'xprop -root -f _KM_OPENBOX_STARTED 32c -set _KM_OPENBOX_STARTED 1' >&2 &
wm=$!
startup_failed() {
  echo "Private display startup failed on $DISPLAY: $1" >&2
  timeout -k 1 2 xprop -root _KM_OPENBOX_STARTED _NET_SUPPORTING_WM_CHECK _NET_CLIENT_LIST _NET_ACTIVE_WINDOW >&2 || true
  timeout -k 1 2 xwininfo -root -tree >&2 || true
  exit 1
}

deadline=$((SECONDS + 10))
until timeout -k 1 2 xprop -root -notype _KM_OPENBOX_STARTED | grep -Fxq '_KM_OPENBOX_STARTED = 1'; do
  if ! kill -0 "$wm" 2>/dev/null || (( SECONDS >= deadline )); then
    startup_failed "Openbox did not finish startup"
  fi
  sleep 0.1
done

# Confirm the first client is both viewable and on the WM's managed list.
probe_title="Kapellmeister display probe $$"
xmessage -title "$probe_title" -geometry 80x30+0+0 'Ready' >&2 &
probe=$!
probe_is_managed() {
  local id
  id=$(LC_ALL=C timeout -k 1 2 xwininfo -name "$probe_title" -stats 2>/dev/null |
    awk '/^xwininfo: Window id:/ {id=$4} /Map State: IsViewable/ {print id}') || return 1
  [[ -n "$id" ]] && timeout -k 1 2 xprop -root _NET_CLIENT_LIST | grep -qw -- "$id"
}
until probe_is_managed; do
  if ! kill -0 "$probe" 2>/dev/null || ! kill -0 "$wm" 2>/dev/null || (( SECONDS >= deadline )); then
    startup_failed "Openbox did not manage and map its first client"
  fi
  sleep 0.05
done
stop_probe
export KM_XVFB=1
"$@"
