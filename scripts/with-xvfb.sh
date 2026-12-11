#!/usr/bin/env bash
# Run a command on a private X11 display with a window manager for plugin editors.
set -euo pipefail

usage="Usage: $0 COMMAND [ARG ...]"
case ${1:-} in
  -h|--help) echo "$usage"; exit 0 ;;
  '') echo "$usage" >&2; exit 2 ;;
esac

for tool in xvfb-run Xvfb xauth openbox xprop; do
  if ! command -v "$tool" >/dev/null; then
    echo "Missing $tool. See the virtual display packages in docs/dev-setup.md." >&2
    exit 127
  fi
done

unset WAYLAND_DISPLAY WAYLAND_SOCKET
export LIBGL_ALWAYS_SOFTWARE=1

# Jammy's xvfb-run leaves its authority file behind when interrupted.
authority=$(mktemp -t kapellmeister-xauth.XXXXXXXX)
trap '[[ ! -e "$authority" ]] || unlink "$authority"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# xvfb-run merges stderr into stdout. Keep diagnostic output off stdout so a
# wrapped command can stream a screenshot or other data. Newer versions of
# xvfb-run do not hand extra descriptors on, so the command reopens this
# script's stderr by its path.
export WITH_XVFB_STDERR=/proc/$$/fd/2
# shellcheck disable=SC2016 # Bash expands this script on the new display.
xvfb-run -a -f "$authority" -s '-screen 0 1920x1080x24' bash -eu -c '
  if { : >>"$WITH_XVFB_STDERR"; } 2>/dev/null; then
    exec 2>>"$WITH_XVFB_STDERR"
  fi
  unset WITH_XVFB_STDERR
  openbox --sm-disable >&2 &
  wm_pid=$!
  cleanup() {
    kill "$wm_pid" 2>/dev/null || true
    wait "$wm_pid" 2>/dev/null || true
  }
  trap cleanup EXIT

  deadline=$((SECONDS + 10))
  until xprop -root _NET_SUPPORTING_WM_CHECK | grep -q "window id"; do
    if ! kill -0 "$wm_pid" 2>/dev/null || (( SECONDS >= deadline )); then
      echo "Openbox did not become ready on $DISPLAY" >&2
      exit 1
    fi
    sleep 0.1
  done

  # The acceptance suite sends synthetic input only where this is set.
  export KM_XVFB=1
  "$@"
' with-xvfb "$@"
