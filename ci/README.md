# Tests

`make test-all` prüft unter Linux alles, was sich automatisch prüfen lässt, und fasst zusammen, was geht. Vor jedem Pull Request und nach jedem Merge einmal laufen lassen.

```bash
bash ci/all-linux.sh                     # alles
bash ci/all-linux.sh --quick             # nur bauen, Clippy und Tests ohne Stream
bash ci/all-linux.sh --only relay,links  # einzelne, die App muss dafür gebaut sein
bash ci/all-linux.sh --no-gpu            # ohne Grafikkarte, zum Beispiel neben einem Spiel
bash ci/all-linux.sh --list              # alle Namen
```

Die ausführlichen Ausgaben liegen danach in `dist/test-logs`, Bilder und Messwerte in `dist/e2e`. Die Ergebnisse:

- **OK**: geprüft und in Ordnung.
- **FEHLER**: kaputt, der Befehl endet dann mit 1.
- **ÜBERSPRUNGEN**: nicht geprüft, weil ein Programm fehlt.
- **BEKANNT**: geht auf diesem Rechner nicht, liegt aber nicht an nativecast.

Die Streams laufen zwischen zwei Instanzen auf diesem Rechner, mit Testbild, Testtönen und eigenen Einstellungen. Ein offenes nativecast, der echte Ton und laufende Container bleiben unberührt. Nur `gpu` benutzt die echte Grafikkarte zum Zeichnen; Encoder und Decoder der Karte werden auch sonst benutzt.

## Was geprüft wird

| Name | Skript | Prüft |
|---|---|---|
| `format`, `lint`, `build`, `unit` | – | Formatierung, Clippy, Bauen, Tests ohne Stream |
| `web` | `web/build.sh` | Webseite bauen, TypeScript, Clippy für den Teil im Browser |
| `windows` | – | Ob der Code für Windows kompiliert. Er läuft dabei nicht |
| `licenses` | `licenses.sh` | Lizenztexte aller Bibliotheken |
| `stream` | `e2e-linux.sh` | Bild und 50 fps oder mehr. Musik kommt an, Discord und ausgelassene Programme nicht, auch hinter virtuellen Kanälen. Eigener Ton nur auf Wunsch. Änderungen im laufenden Stream, mehrere Bilder, eigener Ton für jedes Bild, Auflösung bei mehreren Zuschauern, Vorschau |
| `portal` | `portal-linux.sh` | Bildschirmauswahl mit einem nachgebauten Portal: starten, beenden, zwei Bilder, Namen der Quellen, Größe ohne Pause ändern |
| `links` | `links-linux.sh` | Eintrag im Startmenü, `nativecast://` mit und ohne offenes Fenster, kaputte Links |
| `relay` | `web-linux.sh` | Eigenes Relay mit und ohne Schlüssel und mit falschem. Ein nachträglich eingetragener Schlüssel sperrt es. App und Browser darüber, Browser direkt, jeweils Bild und Weg, im Browser auch Ton, das Umschalten zwischen mehreren und ein kurzer Link. Übersicht: aus, gesperrt, offen, Zahlen. Mit Rückfrage bei neuen Geräten: App und Browser warten und fragen nur einmal, auch beim Wechsel zum Relay |
| `gpu` | `gpu-linux.sh` | Das Testbild mit der echten Grafikkarte |
| `clipboard` | `clipboard-linux.sh` | Einfügen und Kopieren unter Wayland |
| `remote` | `remote-linux.sh` | Fernsteuerung: Maus, Tastatur, Zwischenablage, zweiter Monitor |

## Was dafür nötig ist

Unter Arch, zusätzlich zu dem, was zum Bauen nötig ist (siehe README):

```bash
sudo pacman -S --needed pipewire pipewire-pulse wireplumber xorg-server-xvfb imagemagick python-gobject desktop-file-utils docker docker-buildx docker-compose nodejs npm chromium sway wtype wl-clipboard grim wev mingw-w64-gcc
```

`relay` braucht dazu das Internet, weil sich Streamer und Zuschauer darüber finden. Statt Chromium geht auch ein anderer Browser: `CHROME=/usr/bin/brave`.

## Von Hand prüfen

Das kann kein Skript hier:

- [ ] Den echten Bildschirm und ein einzelnes Fenster teilen. In der Vorschau ist das Bild zu sehen, nicht schwarz.
- [ ] Der Name des Monitors stimmt, unter KDE auch der des Fensters.
- [ ] Ein Freund an einem anderen Anschluss schaut zu, in der App und im Browser.
- [ ] **Bei neuen Geräten fragen**: Die Frage erscheint im Fenster, ist es verdeckt, auch als Benachrichtigung.
- [ ] Ein Link aus Discord öffnet die App.
- [ ] Windows: streamen, zuschauen, Fernsteuerung. Einen Teil davon prüft GitHub.
- [ ] Andere Oberflächen, zum Beispiel GNOME.
- [ ] Der eigene Server mit Domain und Proxy: `/ping` antwortet, `/stats` verlangt das Passwort.

## Einen Test ergänzen

Neue Funktionen bekommen eine Prüfung in einem der Skripte, oder ein eigenes, das `ci/all-linux.sh` mit `step` aufruft. Jede Prüfung einmal absichtlich scheitern lassen, sonst ist nicht sicher, dass sie etwas merkt.
