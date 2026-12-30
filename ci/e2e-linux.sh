#!/usr/bin/env bash
# Streams a test picture and test tones between two instances on this machine.
# Checks picture, frame rate, sound, and that Discord and other excluded
# applications are left out, even behind the channels of a virtual mixer.
set -uo pipefail
cd "$(dirname "$0")/.."
bin=$PWD/target/release/nativecast
out=$PWD/dist/e2e
mkdir -p "$out"
# Built before HOME changes, because cargo keeps its files there.
tests=$PWD/$(cargo test --release --no-run 2>&1 | sed -n 's/.*Executable.*(\(.*\))$/\1/p')
export XDG_RUNTIME_DIR=$(mktemp -d)
chmod 700 "$XDG_RUNTIME_DIR"
export HOME=$XDG_RUNTIME_DIR LIBGL_ALWAYS_SOFTWARE=1
unset WAYLAND_DISPLAY

fail() {
  echo "FEHLER: $1"
  tail -n 40 "$out"/*.txt
  exit 1
}

# Plays a tone as the given application until killed: tone NAME [DEVICE] [FILE]
tone() {
  pw-play ${2:+--target "$2"} -P "{ application.name = \"$1\" application.process.binary = \"$1\" node.name = \"$1\" }" "$XDG_RUNTIME_DIR/${3:-tone}.wav" &
  tone_pid=$!
}

# Starts a host with the given options and waits for its code.
host() {
  NATIVECAST_CONFIG=$HOME/$1 "$bin" share --test-pattern --seconds 60 "${@:2}" > "$out/$1.txt" 2>&1 &
  host_pid=$!
  code=
  for _ in $(seq 50); do
    code=$(sed -n 's/^Code: //p' "$out/$1.txt")
    [ -n "$code" ] && break
    sleep 0.2
  done
  [ -n "$code" ] || fail "kein Code"
}

peaks() { grep -o 'Pegel [0-9.]*' "$out/$1" | tail -n 4 | cut -d' ' -f2; }

run() {
  gst-launch-1.0 -q audiotestsrc num-buffers=3000 volume=0.5 ! audio/x-raw,rate=48000,channels=2 ! wavenc ! filesink location="$XDG_RUNTIME_DIR/tone.wav"
  pipewire > "$out/pipewire.txt" 2>&1 &
  sleep 1
  wireplumber > "$out/wireplumber.txt" 2>&1 &
  sleep 2
  pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=speaker media.class=Audio/Sink object.linger=true audio.position=[FL FR] }' || true
  sleep 1

  host share

  tone Firefox
  NATIVECAST_CONFIG=$HOME/viewer "$bin" watch "$code" --mute --seconds 14 --snapshot "$out/music.ppm" > "$out/watch-music.txt" 2>&1
  kill $tone_pid
  # Like OpenXLR: a virtual channel that passes its sound on to the speakers.
  pw-loopback -n channel -i '{ node.name=channel node.description=channel media.class=Audio/Sink }' -o '{ node.name=channel-output }' &
  channel_pid=$!
  sleep 1
  tone Discord channel
  (sleep 6; pw-link -l; pw-dump | grep -E '"(node.name|media.class|application.name|application.process.binary)"') > "$out/graph.txt" 2>&1 &
  NATIVECAST_CONFIG=$HOME/viewer "$bin" watch "$code" --mute --seconds 10 > "$out/watch-discord.txt" 2>&1

  # The real window, rendered in software.
  NATIVECAST_CONFIG=$HOME/viewer xvfb-run -a -s "-screen 0 1280x800x24" bash -c "
    '$bin' '$code' > '$out/window.txt' 2>&1 & sleep 9
    import -window root '$out/window.png'; kill %1"
  kill $tone_pid $host_pid

  # Two applications are wanted, a third one is not, neither directly nor through the channel.
  host lists --audio-include Firefox,mpv
  tone mpv channel
  NATIVECAST_CONFIG=$HOME/viewer "$bin" watch "$code" --mute --seconds 12 > "$out/watch-included.txt" 2>&1
  kill $tone_pid
  tone nativecast channel
  own_pid=$tone_pid
  tone ytm-rs channel
  NATIVECAST_CONFIG=$HOME/viewer "$bin" watch "$code" --mute --seconds 8 > "$out/watch-excluded.txt" 2>&1
  kill $tone_pid $host_pid
  # What we play ourselves is only transmitted on request.
  host own --audio-own
  NATIVECAST_CONFIG=$HOME/viewer "$bin" watch "$code" --mute --seconds 12 > "$out/watch-own.txt" 2>&1
  kill $own_pid $host_pid

  # The channel itself, together with an application that plays there.
  host channel --audio-include device:channel,mpv
  tone mpv channel
  NATIVECAST_CONFIG=$HOME/viewer "$bin" watch "$code" --mute --seconds 14 > "$out/watch-channel.txt" 2>&1
  kill $host_pid
  # Everything but what plays into the channel.
  host rest --audio-exclude device:channel
  NATIVECAST_CONFIG=$HOME/viewer "$bin" watch "$code" --mute --seconds 14 > "$out/watch-rest.txt" 2>&1
  kill $host_pid $channel_pid

  # Everything that can be changed while someone watches.
  kill $tone_pid
  tone mpv
  timeout 80 "$tests" settings_change_while --ignored --nocapture > "$out/live.txt" 2>&1
  echo "exit $?" >> "$out/live.txt"
  kill $tone_pid
  timeout 80 "$tests" the_most_demanding --ignored --nocapture > "$out/size.txt" 2>&1
  echo "exit $?" >> "$out/size.txt"
  timeout 80 "$tests" several_pictures_come --ignored --nocapture > "$out/several.txt" 2>&1
  echo "exit $?" >> "$out/several.txt"
  # The same tone twice, at different volumes.
  gst-launch-1.0 -q audiotestsrc num-buffers=3000 volume=0.1 ! audio/x-raw,rate=48000,channels=2 ! wavenc ! filesink location="$XDG_RUNTIME_DIR/quiet.wav"
  tone Firefox
  loud_pid=$tone_pid
  tone mpv "" quiet
  timeout 80 "$tests" every_picture_has_its_own --ignored --nocapture > "$out/sounds.txt" 2>&1
  echo "exit $?" >> "$out/sounds.txt"
  kill $loud_pid $tone_pid
  timeout 80 "$tests" the_host_sees_a_preview --ignored --nocapture > "$out/preview.txt" 2>&1
  echo "exit $?" >> "$out/preview.txt"
}
export -f run tone host fail peaks
export bin out tests
dbus-run-session -- bash -c run || exit 1

magick "$out/music.ppm" "$out/picture.png" && rm "$out/music.ppm"
cat "$out/share.txt" "$out/watch-music.txt" "$out/watch-discord.txt" "$out/watch-excluded.txt" "$out/watch-included.txt" "$out/watch-own.txt" "$out/watch-channel.txt" "$out/watch-rest.txt" "$out/window.txt"

fps=$(grep -o '[0-9.]* fps' "$out/watch-music.txt" | tail -n 1 | cut -d. -f1)
[ "${fps:-0}" -ge 50 ] || fail "nur ${fps:-0} fps"
[ "$(magick "$out/picture.png" -unique-colors -format %w info:)" -ge 7 ] || fail "Testbild fehlt"
loudest() { peaks "$1" | sort -g | tail -n 1; }
between() { awk -v v="$(loudest "$1")" "BEGIN { exit !(v != \"\" && v >= $2 && v <= $3) }"; }
# Silence only counts if sound was transmitted at all.
for f in discord excluded rest; do
  [ "$(grep -o 'Tonpakete [0-9]*' "$out/watch-$f.txt" | tail -n 1 | cut -d' ' -f2)" -ge 100 ] || fail "kein Ton bei $f"
done
between watch-music.txt 0.2 1 || fail "Musik fehlt im Stream"
between watch-discord.txt 0 0.01 || fail "Discord ist im Stream zu hören"
between watch-excluded.txt 0 0.01 || fail "Ein ausgelassenes Programm ist im Stream zu hören"
# The same tone as the music, so it would be twice as loud if the channel was recorded, too.
between watch-included.txt 0.2 0.7 || fail "Ein gewähltes Programm fehlt oder ist doppelt zu hören"
between watch-own.txt 0.2 0.7 || fail "Der eigene Ton fehlt, obwohl er gewünscht ist"
between watch-channel.txt 0.2 0.7 || fail "Ein gewählter Kanal fehlt oder ist doppelt zu hören"
between watch-rest.txt 0 0.01 || fail "Ein ausgelassener Kanal ist im Stream zu hören"
grep -q "1 passed" "$out/live.txt" && grep -q "^exit 0" "$out/live.txt" || fail "Änderungen im laufenden Stream"
grep -q "1 passed" "$out/size.txt" && grep -q "^exit 0" "$out/size.txt" || fail "Auflösung bei mehreren Zuschauern"
grep -q "1 passed" "$out/several.txt" && grep -q "^exit 0" "$out/several.txt" || fail "Mehrere Bilder gleichzeitig"
grep -q "1 passed" "$out/sounds.txt" && grep -q "^exit 0" "$out/sounds.txt" || fail "Eigener Ton für jedes Bild"
grep -q "1 passed" "$out/preview.txt" && grep -q "^exit 0" "$out/preview.txt" || fail "Vorschau"
echo "OK: ${fps} fps, Musik übertragen, Discord und gewählte Programme ausgelassen"
