#!/usr/bin/env bash
# Watches a stream over a relay of our own: in the app, and in a real browser that
# is not visible. Runs page and relay with the files for servers, once with a key
# and the page about the relay, and once without. Needs Docker, web/dist, and the
# internet, where the first contact is made.
# Usage: ci/web-linux.sh [key|open], without a word both, in that order: open key
# Hosts that want to be asked are played by a test, because there is no window.
set -uo pipefail
cd "$(dirname "$0")/.."
bin=$PWD/target/release/nativecast
# Without a key first: adding one later has to lock a relay that is already running.
parts=${1:-open key}
out=$PWD/dist/e2e/web${1:+-$1}
rm -rf "$out"
mkdir -p "$out"
[ -f web/dist/index.html ] || { echo "FEHLER: web/dist fehlt, zuerst: make web"; exit 1; }
chrome=${CHROME:-$(command -v chromium || command -v google-chrome-stable || command -v brave)}
# Not a shim, those look for their settings in HOME.
node=$(node -p process.execPath)
project=nativecast-test-$$
# Built before HOME changes, because cargo keeps its files there.
tests=$PWD/$(CARGO_TARGET_DIR=$PWD/target cargo test --release --no-run 2>&1 | sed -n 's/.*Executable.*(\(.*\))$/\1/p' | sed "s|^$PWD/||")
image=ghcr.io/gingerthighs/nativecast-web:$project
tmp=$(mktemp -d)
free_port() { python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'; }
port=$(free_port)
page=http://localhost:$port
export VERSION=$project SITE_ADDRESS=:80 HTTP_PORT=127.0.0.1:$port HTTPS_PORT=127.0.0.1:$(free_port)
export RELAY_KEY= STATS_PASSWORD=
# Before HOME changes. Only ever touches containers of this run.
compose() { DOCKER_CONFIG=$docker_config docker compose --env-file /dev/null -p "$project" -f web/compose.server.yml "$@"; }
docker_config=${DOCKER_CONFIG:-$HOME/.docker}

cleanup() {
  kill $(jobs -p) 2>/dev/null
  compose down -v --remove-orphans > /dev/null 2>&1
  docker image rm "$image" > /dev/null 2>&1
  rm -rf "$tmp"
}
trap cleanup EXIT
failed=0
ok() { echo "ok      $1"; }
bad() { echo "FEHLER: $1"; failed=1; }
check() { if "${@:2}"; then ok "$1"; else bad "$1"; fi; }
equal() { [ "$1" = "$2" ] || { echo "        erwartet: $2, bekommen: $1"; false; }; }
at_least() { awk -v a="${1:-0}" -v b="$2" 'BEGIN { exit !(a >= b) }' || { echo "        mindestens $2, bekommen: ${1:-nichts}"; false; }; }
below() { awk -v a="${1:-x}" -v b="$2" 'BEGIN { exit !(a != "x" && a < b) }' || { echo "        unter $2, bekommen: ${1:-nichts}"; false; }; }
status() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
# What went through our relay so far, in MB. Shows which relay was really used.
relayed() { compose exec -T web wget -qO- http://relay:9090/metrics | awk '$1 == "relayserver_bytes_sent_total" { printf "%.1f", $2 / 1e6 }'; }
since() { awk -v a="$1" -v b="$(relayed)" 'BEGIN { printf "%.1f", b - a }'; }

server() {
  compose up -d --wait > "$out/compose.txt" 2>&1 || { cat "$out/compose.txt"; bad "Server startet nicht"; exit 1; }
  for _ in $(seq 40); do [ "$(status "$page/ping")" = 200 ] && return; sleep 0.25; done
  compose logs; bad "Relay antwortet nicht"; exit 1
}

# host NAME KEY [OPTIONS]: streams color bars and sound, sets $code.
host() {
  code=
  printf 'web_url=%s\nrelay_key=%s\nname=Testhost\n%s' "$page" "$2" "${settings:-}" > "$HOME/$1"
  NATIVECAST_CONFIG=$HOME/$1 "$bin" share --test-pattern --mbit 12 --seconds 90 "${@:3}" > "$out/$1.txt" 2>&1 &
  wait_for_code "$1"
}
# door_host NAME: asks before anybody may watch, and answers after 6 seconds.
door_host() {
  "$tests" one_visit_is --ignored --nocapture > "$out/$1.txt" 2>&1 &
  wait_for_code "$1"
}
# Has to follow the start of a host.
wait_for_code() {
  host_pid=$!
  code=
  for _ in $(seq 60); do
    code=$(sed -n 's/^Code: //p' "$out/$1.txt")
    [ -n "$code" ] && break
    sleep 0.25
  done
  short=$(sed -n 's/^Kurzer Code: //p' "$out/$1.txt")
  [ -n "$code" ] || { cat "$out/$1.txt"; bad "Host $1 startet nicht"; exit 1; }
  sleep 3
}
# Apps are connected directly for the first 4 seconds, only then they change to the relay.
app() { NATIVECAST_CONFIG=$HOME/viewer-$1 NATIVECAST_ONLY_RELAYS=1 timeout 40 "$bin" watch "$code" --mute --seconds "$2" --snapshot "$tmp/$1.ppm" > "$out/$1.txt" 2>&1; }
last() { grep '^Playing' "$out/$1.txt" | tail -n 1; }
fps() { last "$1" | grep -o '[0-9.]* fps' | cut -d' ' -f1; }
colors() { magick "$1" -resize 25% -colors 32 -unique-colors -format %w info: 2>/dev/null; }
# Invisible browsers draw about 30 times a second, visible ones show all 60.
browser() { "$node" ci/browser.mjs "$chrome" "$page/t/$code$2" "$3" "$out/$1.png" ${4:+"$4"} > "$out/$1.txt" 2>&1; tail -n 1 "$out/$1.txt"; }
field() { "$node" -p "const v = JSON.parse(process.argv[1] || '{}')[process.argv[2]]; v ?? ''" "$1" "$2" 2>/dev/null; }

docker build -q -t "$image" -f - web > "$out/image.txt" 2>&1 <<'DOCKERFILE' || { cat "$out/image.txt"; bad "Image lässt sich nicht bauen"; exit 1; }
FROM caddy:2-alpine
COPY Caddyfile /etc/caddy/Caddyfile
COPY server /usr/local/bin/
COPY dist /srv
ENTRYPOINT ["start.sh"]
CMD ["caddy", "run", "--config", "/etc/caddy/Caddyfile", "--adapter", "caddyfile"]
DOCKERFILE

# The graphics card is a matter of gpu-linux.sh. Here its part of GStreamer is left
# out, so that the picture is the same on every computer.
mkdir "$tmp/gst"
for f in "$(gst-inspect-1.0 coreelements | sed -n 's/^ *Filename *//p' | xargs dirname)"/*.so; do
  [ "${f##*/}" = libgstopengl.so ] || ln -s "$f" "$tmp/gst/"
done
export GST_PLUGIN_SYSTEM_PATH=$tmp/gst GST_REGISTRY=$tmp/registry.bin

# Sound of its own, so that nothing from this desktop is recorded or played.
export XDG_RUNTIME_DIR=$tmp/run HOME=$tmp/home NATIVECAST_LOCAL_PAGE=$page LIBGL_ALWAYS_SOFTWARE=1
mkdir -m 700 "$XDG_RUNTIME_DIR" "$HOME"
unset WAYLAND_DISPLAY DISPLAY PULSE_SERVER XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME
eval "$(dbus-launch --sh-syntax)"
trap 'kill "$DBUS_SESSION_BUS_PID"; cleanup' EXIT
gst-launch-1.0 -q audiotestsrc num-buffers=9000 volume=0.5 ! audio/x-raw,rate=48000,channels=2 ! wavenc ! filesink location="$tmp/tone.wav"
pipewire > "$out/pipewire.txt" 2>&1 &
sleep 1
wireplumber > "$out/wireplumber.txt" 2>&1 &
pipewire-pulse > "$out/pulse.txt" 2>&1 &
sleep 2
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=speaker media.class=Audio/Sink object.linger=true audio.position=[FL FR] }' > /dev/null
sleep 1
tone() { pw-play -P '{ application.name = "Firefox" application.process.binary = "Firefox" node.name = "Firefox" }' "$tmp/tone.wav" & tone_pid=$!; }

with_key() {
echo "== Relay mit Schlüssel, Übersicht eingeschaltet"
export RELAY_KEY=test-key STATS_PASSWORD=test-password
server
check "Relay meldet, dass es einen Schlüssel braucht" equal "$(curl -sI "$page/ping" | tr -d '\r' | sed -n 's/^x-relay-locked: //Ip')" yes
check "Übersicht ohne Passwort gesperrt" equal "$(status "$page/stats/")" 401
check "Übersicht mit falschem Passwort gesperrt" equal "$(status -u admin:wrong "$page/stats/")" 401
check "Zahlen ohne Passwort gesperrt" equal "$(status "$page/stats/live")" 401
check "Übersicht mit Passwort" equal "$(status -u admin:$STATS_PASSWORD "$page/stats/")" 200

# Only this program: browser and app play the stream on the same computer.
host key-host "$RELAY_KEY" --audio-include Firefox
before=$(relayed)
app app-key 9 & viewer=$!
sleep 7
live=$(curl -s -u admin:$STATS_PASSWORD "$page/stats/live" | awk '$1 == "relayserver_accepts_total" { a = $2 } $1 == "relayserver_disconnects_total" { d = $2 } END { print a - d }')
check "Übersicht zählt Streamer und Zuschauer" at_least "$live" 2
wait $viewer
check "App über das eigene Relay: 50 fps oder mehr" at_least "$(fps app-key)" 50
check "App über das eigene Relay: Daten gehen hindurch (MB)" at_least "$(since "$before")" 3
check "App über das eigene Relay: Bild stimmt (Farben)" at_least "$(colors "$tmp/app-key.ppm")" 7

tone
result=$(browser browser-direct "" 8)
check "Browser direkt: Weg" equal "$(field "$result" path)" direct
check "Browser direkt: 25 fps oder mehr" at_least "$(field "$result" fps)" 25
check "Browser direkt: Bild stimmt (Farben)" at_least "$(colors "$out/browser-direct.png")" 7
check "Browser direkt: Ton kommt an (Pegel)" at_least "$(field "$result" peak)" 0.1
result=$(code=$short; browser browser-short "" 4)
check "Browser mit kurzem Link: Bild kommt an" at_least "$(field "$result" fps)" 20
before=$(relayed)
result=$(browser browser-relay "?relay" 8)
check "Browser über das eigene Relay: Weg" equal "$(field "$result" path)" own-relay
check "Browser über das eigene Relay: 25 fps oder mehr" at_least "$(field "$result" fps)" 25
# The bitrate falls to about 1 Mbit/s after a while, since the picture hardly changes.
check "Browser über das eigene Relay: Daten gehen hindurch (MB)" at_least "$(since "$before")" 0.7
check "Browser über das eigene Relay: Bild stimmt (Farben)" at_least "$(colors "$out/browser-relay.png")" 7
kill $host_pid

# A monitor with everything and a window with the sound of Firefox.
settings='profile0.name=Sounds
profile0.audio=auto
profile0.sound0.picture=Bild 2
profile0.sound0.audio=only
profile0.sound0.include=Firefox
' host sounds-host "$RELAY_KEY" --test-patterns 360,480 --profile Sounds
result=$(browser browser-sounds "" 10 "Bild 1")
check "Browser mit mehreren Tönen: zuerst nur der Monitor" equal "$(field "$result" before)" "Bild 1"
check "Browser mit mehreren Tönen: ohne ihn das Programm" equal "$(field "$result" after)" "Bild 2"
check "Browser mit mehreren Tönen: es ist zu hören (Pegel)" at_least "$(field "$result" lastPeak)" 0.3
check "Browser mit mehreren Tönen: aber nicht doppelt (Pegel)" below "$(field "$result" lastPeak)" 0.7
kill $tone_pid $host_pid

host wrong-host wrong-key --no-audio
before=$(relayed)
app app-wrong 8
check "Falscher Schlüssel: kein Stream über das eigene Relay (MB)" below "$(since "$before")" 0.3
check "Falscher Schlüssel: Zuschauen geht trotzdem" at_least "$(fps app-wrong)" 5
kill $host_pid

door_host door-app
app app-door 18
check "Mit Rückfrage: App kommt nach der Zusage herein" at_least "$(fps app-door)" 20
check "Mit Rückfrage: App wartet sichtbar auf die Zusage" grep -q '^Asking' "$out/app-door.txt"
check "Mit Rückfrage: eine Frage für die App, auch beim Wechsel zum Relay" wait $host_pid
door_host door-browser
result=$(browser browser-door "?relay" 8)
check "Mit Rückfrage: Browser wechselt nach der Zusage zum eigenen Relay" equal "$(field "$result" path)" own-relay
check "Mit Rückfrage: eine Frage für den Browser, auch beim Wechsel zum Relay" wait $host_pid
}

without_key() {
echo "== Relay ohne Schlüssel, Übersicht ausgeschaltet"
export RELAY_KEY= STATS_PASSWORD=
server
check "Relay braucht keinen Schlüssel" test "$(curl -sI "$page/ping" | tr -d '\r' | sed -n 's/^x-relay-locked: //Ip')" != yes
check "Übersicht gibt es nicht" equal "$(status "$page/stats/")" 404
host open-host "" --no-audio
before=$(relayed)
app app-open 8
check "App über das offene Relay: 50 fps oder mehr" at_least "$(fps app-open)" 50
check "App über das offene Relay: Daten gehen hindurch (MB)" at_least "$(since "$before")" 3
kill $host_pid
# The answer takes longer than the page looks for its relay.
door_host door-open
result=$(browser browser-open "?relay" 8)
check "Mit Rückfrage: Browser wartet auf dem offenen Relay" equal "$(field "$result" path)" own-relay
check "Mit Rückfrage: nur eine Frage" wait $host_pid
}

for part in $parts; do
  case $part in
    key) with_key ;;
    open) without_key ;;
    *) echo "Unbekannt: $part"; exit 2 ;;
  esac
done
[ $failed = 0 ] && echo "OK: App und Browser über das eigene Relay"
exit $failed
