#!/usr/bin/env bash
# Opens links like nativecast://watch/CODE: without a window, with one already
# open, and through the entry in the start menu. Everything in folders of its own,
# so an open nativecast and the real start menu are left alone.
set -uo pipefail
cd "$(dirname "$0")/.."
bin=$PWD/target/release/nativecast
out=$PWD/dist/e2e/links
rm -rf "$out"
mkdir -p "$out"
tmp=$(mktemp -d)
export HOME=$tmp XDG_RUNTIME_DIR=$tmp/run XDG_DATA_HOME=$tmp/data XDG_CONFIG_HOME=$tmp/config
export LIBGL_ALWAYS_SOFTWARE=1 out bin
mkdir -m 700 "$XDG_RUNTIME_DIR"
unset WAYLAND_DISPLAY
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$tmp"' EXIT
export failed=0
check() { if "${@:2}"; then echo "ok      $1"; else echo "FEHLER: $1"; failed=1; fi; }
export -f check

"$bin" install > "$out/install.txt" 2>&1
entry=$XDG_DATA_HOME/applications/nativecast.desktop
check "Eintrag im Startmenü" test -f "$entry"
check "Icon" test -s "$XDG_DATA_HOME/icons/hicolor/scalable/apps/nativecast.svg"
handler() { gio mime x-scheme-handler/nativecast 2>&1 | grep -q 'nativecast\.desktop'; }
check "nativecast ist für nativecast:// zuständig" handler

NATIVECAST_CONFIG=$tmp/host "$bin" share --test-pattern --no-audio --seconds 150 > "$out/host.txt" 2>&1 &
for _ in $(seq 60); do
  code=$(sed -n 's/^Code: //p' "$out/host.txt")
  [ -n "$code" ] && break
  sleep 0.25
done
short=$(sed -n 's/^Kurzer Code: //p' "$out/host.txt")
[ -n "$code" ] || { cat "$out/host.txt"; echo "FEHLER: Host startet nicht"; exit 1; }
sleep 3
export code short

window() {
  # The host only encodes, and says so once a second, while somebody watches.
  lines() { grep -c ' fps ' "$out/host.txt"; }
  watched() { local before; before=$(lines); sleep 4; [ $(($(lines) - before)) -ge 2 ]; }
  unwatched() { ! watched; }
  running() { kill -0 "$1" 2>/dev/null; }
  export NATIVECAST_CONFIG=$HOME/viewer
  "$bin" > "$out/window.txt" 2>&1 &
  first=$!
  sleep 5
  check "Fenster ohne Link schaut nichts an" unwatched
  timeout 10 "$bin" "nativecast://watch/kein-code" > "$out/broken.txt" 2>&1
  check "Kaputter Link: Fenster bleibt offen" running $first
  check "Kaputter Link: nichts wird geöffnet" unwatched
  # What the desktop does after a click on a link.
  timeout 10 gio open "nativecast://watch/$code" > "$out/second.txt" 2>&1
  sleep 5
  check "Klick auf einen Link: das offene Fenster schaut zu" watched
  check "Klick auf einen Link: kein zweites Fenster" test "$(pgrep -cf "^$bin nativecast://")" = 0
  import -window root "$out/window.png"
  kill $first
  # Without a goodbye it takes 10 seconds until a connection counts as lost, and
  # the encoder waits a little for the viewer to come back.
  noticed() { for _ in 1 2 3 4 5 6; do unwatched && return; done; false; }
  check "Fenster beendet: der Host merkt es" noticed
  "$bin" "nativecast://watch/$code" > "$out/direct.txt" 2>&1 &
  third=$!
  sleep 7
  check "Link ohne offenes Fenster startet und schaut zu" watched
  kill $third
  check "Link beendet: der Host merkt es" noticed
  "$bin" "nativecast://watch/$short" > "$out/short.txt" 2>&1 &
  fourth=$!
  sleep 8
  check "Kurzer Link startet und schaut zu" watched
  kill $fourth
  exit $failed
}
export -f window
timeout 140 dbus-run-session -- xvfb-run -a -s "-screen 0 1280x800x24" bash -c window || failed=1

"$bin" uninstall > "$out/uninstall.txt" 2>&1
check "Eintrag wieder entfernt" test ! -e "$entry"
[ "$failed" = 0 ] && echo "OK: Links öffnen den Stream"
exit "$failed"
