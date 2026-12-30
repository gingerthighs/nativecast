# nativecast

[![build](https://github.com/gingerthighs/nativecast/actions/workflows/build.yml/badge.svg?branch=main)](https://github.com/gingerthighs/nativecast/actions/workflows/build.yml)

**Bildschirm mit Freunden teilen: native Auflösung, bis 240 fps, mit Ton. Für Windows und Linux.**

*Lightweight peer-to-peer desktop streaming for Windows and Linux, written in Rust. The app and this page are in German.*

<p align="center">
  <img src="docs/start.png" width="240" alt="Startfenster: Bild, Ton, Bildrate und Qualität wählen, darunter die Freunde mit eigenem Code und eigenen Rechten">
  <img src="docs/stream.png" width="560" alt="Laufender Stream mit zwei Bildern nebeneinander und Bedienleiste: Lautstärke, Auswahl des Bildes, Bitrate und Verbindung">
</p>

- **Direkt von PC zu PC**: Ende-zu-Ende verschlüsselt, ohne Account, Port-Forwarding oder eigenen Server.
- **Mehrere Bildschirme gleichzeitig**: bis zu vier Monitore und Fenster, zum Beispiel das Spiel auf dem einen und die Serie auf dem anderen.
- **Eigener Code für jeden Freund**: Du legst einzeln fest, wer zuschauen und steuern darf, und kannst jeden Code jederzeit erneuern.
- **Sparsam**: Aufnahme und H.264-Encoding laufen auf der Grafikkarte, und nur solange jemand zuschaut oder die Vorschau offen ist. Beim Testen brauchte der Host für 1080p60 rund 12 % eines CPU-Kerns und 85 MB RAM (Windows, AMD-Grafikkarte).
- **Ton nach Wahl**: für jedes Bild der passende Ton, alles außer Discord, nur bestimmte Programme oder alles außer bestimmten Programmen, unter Linux auch einzelne Kanäle virtueller Mischpulte.
- **Profile**: Bild, Ton, Bildrate und Qualität unter einem eigenen Namen speichern.
- **Beides gleichzeitig**: selbst streamen und einen oder mehrere Streams anschauen.
- **Kurz übernehmen**: Zuschauer können um Maus und Tastatur bitten. Kopierter Text wandert dabei automatisch mit.

## Benutzen

1. **Freunde anlegen**: Unter **Freunde** einen Namen eintragen, **Code kopieren** und verschicken.
2. **Streamen**: Bild und Ton auswählen, **Stream starten**.
3. **Zuschauen**: Code einfügen, **Verbinden**. Danach steht der Host unter „Zuletzt“.

F11 oder Doppelklick schaltet auf Vollbild.

Ohne Installation geht es im Browser, siehe [Zuschauen im Browser](#zuschauen-im-browser).

| Qualität | Passt für |
| --- | --- |
| 8 Mbit/s | Filme und Serien |
| 15 Mbit/s | 1080p mit 60 fps |

Der Host braucht so viel Upload wie Qualität × Bilder × Zuschauer. Wird die Leitung knapp, senkt die App die Bitrate selbst.

**Gut zu wissen**

- Wer zugleich streamt und zuschaut, überträgt den Ton von nativecast selbst nicht mit. Sonst hört sich derjenige, dem man zuschaut. Wer das möchte, schaltet es beim [Ton](#ton-auswählen) ein.
- Läuft unter Windows dabei ein ausgelassenes Programm wie Discord, überträgt nativecast die übrigen Programme einzeln. Systemklänge fehlen dann im Stream.
- nativecast läuft nur einmal: Ein zweiter Start holt das offene Fenster nach vorne, `nativecast CODE` öffnet den Stream dort. Versionen bis 0.2.0 werden dabei nicht erkannt, also vorher schließen. Mit zwei offenen Fenstern sehen Zuschauer sonst womöglich „Stream ist gerade offline“.
- Mehr als 60 Bilder/s brauchen mehr Qualität (Mbit/s) und bei allen Zuschauern genug Rechenleistung.
- Kopiergeschützte Dienste wie Netflix liefern beim Aufnehmen meist nur ein schwarzes Bild.

### Freunde

Jeder Freund hat seinen eigenen Code und eigene Rechte. Änderungen gelten sofort, auch mitten im Stream.

- **Darf zuschauen**: Ist das aus, wartet sein Programm, bis er wieder darf.
- **Bei neuen Geräten fragen**: Benutzt jemand den Code zum ersten Mal auf einem Gerät, wirst du gefragt und er sieht so lange nichts. **Einmal** gilt bis zum Ende des Streams, **Immer** merkt sich das Gerät, **Ablehnen** gilt bis zum Ende des Streams. So nützt ein weitergegebener Code niemandem etwas. Browser haben bei jedem Besuch eine neue Kennung, dort wirst du also jedes Mal gefragt. Ohne Fenster (`nativecast share`) kommen nur Geräte herein, die du dir schon gemerkt hast.
- **Steuern**: **nie**, **mit Rückfrage** oder **ohne Rückfrage**, siehe [Fernsteuern](#fernsteuern).
- **Sieht**: alle Bilder oder nur das erste. Einstellbar, sobald mehrere Bilder ausgewählt sind.

**Mehr → Neuer Code…** ersetzt den Code. Der alte gilt dann sofort nicht mehr, auch wenn gerade jemand damit zuschaut. Die Rechte bleiben. **Alle Codes erneuern…** macht das für alle auf einmal, **Mehr → Entfernen…** löscht einen Freund samt Code.

**Code bis zum Neustart kopieren** ist für mehrere Leute auf einmal, zum Beispiel in einem Call: Alle bekommen denselben Code. Er steht als „Gäste“ in der Liste und verschwindet, sobald du nativecast beendest, auch bei einem Update.

Bis Version 0.3 hatten alle denselben Code. Er gilt nicht mehr und verschwindet beim Update aus der Liste. Wer ihn noch benutzt, braucht einen eigenen.

### Kurze und lange Codes

**Code kopieren** ergibt einen kurzen Code wie `k3vq-7mfa-x2ne`. Er lässt sich auch vorlesen und abtippen, Bindestriche und Großschreibung sind egal. Auch die Links enthalten ihn.

- Der kurze Code führt nur zum langen, der mit `nc1` beginnt. Den legt nativecast verschlüsselt im öffentlichen Verzeichnis von iroh ab, über das sich beide Seiten ohnehin finden. Lesen kann ihn dort nur, wer den kurzen Code hat.
- Beim ersten Mal muss nativecast beim Streamer laufen oder kurz vorher gelaufen sein. Danach merkt sich das Programm des Zuschauers den langen Code.
- Freunde mit Version 0.6 oder älter brauchen den langen: **Mehr → Langen Code kopieren**. Codes und Links, die du schon verschickt hast, gelten weiter.
- Eine eigene Webseite versteht kurze Links erst nach einer [Aktualisierung](#webseite-selbst-hosten).

### Links, die nativecast öffnen

Statt den Code einzufügen, reicht auch ein Klick auf einen Link. nativecast öffnet sich dann und zeigt den Stream, auch wenn es schon läuft.

- **Für Discord und andere Chats**: **Mehr → Link für den Browser kopieren**, nötig ist eine [eigene Webseite](#zuschauen-im-browser). Dort führt **In der App öffnen** zu nativecast. Mit dem Haken bei **Links immer in der App öffnen** geschieht das beim nächsten Mal von selbst.
- **Direkt**: **Mehr → Link für die App kopieren** ergibt `nativecast://watch/k3vq-7mfa-x2ne`. Discord macht solche Links nicht anklickbar, die Adresszeile des Browsers und manche anderen Programme schon.

nativecast muss dafür installiert sein: unter Windows [als App](#windows-10-2004-oder-neuer), unter Linux mit [`nativecast install`](#startmenü-und-icon-unter-linux).

### Mehrere Bilder

Unter **Bild** lassen sich bis zu vier Monitore und Fenster anhaken, auch während des Streams. Unter Linux wählt man sie zusammen im Systemdialog, sofern der Desktop das anbietet.

Zuschauer sehen die Bilder neben- oder untereinander, je nachdem, wie sie größer werden. Ein Klick vergrößert eines davon, ein weiterer zeigt wieder alle. In der Leiste unten lässt sich auch gezielt eines auswählen.

- Die Qualität gilt für jedes Bild. Zwei Bilder mit 15 Mbit/s brauchen also 30 Mbit/s Upload je Zuschauer.
- Ein Bild, das gerade niemand ansieht, wird nicht übertragen und ohne Vorschau auch nicht encodiert.
- Jedes Bild hat [seinen eigenen Ton](#ton-für-jedes-bild).
- Zuschauer mit Version 0.3 oder älter sehen nur das erste Bild.

### Sehen, was übertragen wird

Läuft der Stream, stehen unter **Du überträgst** alle Bilder mit Namen, und ob sie gerade jemand sieht. **Vorschau zeigen** blendet sie so ein, wie sie bei deinen Freunden ankommen, auch wenn noch niemand zuschaut. Bei mehreren Bildern vergrößert ein Klick eines davon. Solange die Vorschau zu sehen ist, arbeitet dafür auch der Encoder.

Unter Linux heißt ein Monitor nach Modell und Anschluss, zum Beispiel „AOC Q32G1WG4 (DP-1)“. Bei Fenstern verrät nur KDE, zu welchem Programm sie gehören, und auch das nicht immer; sonst steht dort „Fenster“. Zuschauer sehen diese Namen, wenn mehrere Bilder übertragen werden.

### Während des Streams ändern

Ton, Bild, Auflösung, Bildrate und Qualität lassen sich im laufenden Stream ändern. Zuschauer bleiben verbunden, beim Umschalten kann es kurz haken. Unter Linux öffnet **Anderes Bild wählen** den Systemdialog; bis zur Auswahl geht es mit dem bisherigen weiter.

### Auflösung

Der Host legt bei **Auflösung** fest, was höchstens übertragen wird. Jeder Zuschauer meldet außerdem, wie viel er braucht. Mit **Automatisch** ist das die Auflösung seines Bildschirms. Streamt jemand 2560×1440 und der einzige Zuschauer hat einen Bildschirm mit 1920×1080, werden also nur 1920×1080 übertragen.

Bei mehreren Zuschauern bekommen alle dasselbe Bild: so groß, wie es der Zuschauer mit dem größten Bedarf braucht, aber nie größer als das Maximum des Hosts. Kleinere Bildschirme verkleinern es selbst. Zuschauer im Browser oder mit älteren Versionen melden keine Auflösung und zählen als „Original“. Vergrößert wird nie, und das Seitenverhältnis bleibt.

### Ton auswählen

Ein Klick auf die Zeile **Ton** öffnet das Menü mit vier Möglichkeiten:

- **Automatisch**: für jedes Bild der passende Ton, siehe [unten](#ton-für-jedes-bild). Das ist voreingestellt. Was angehakt ist, fehlt im Ton der Monitore.
- **Ganzes System**: alles außer dem, was angehakt ist. Voreingestellt ist Discord.
- **Nur Auswahl**: nur, was angehakt ist.
- **Kein Ton**

Bei den letzten drei gibt es einen gemeinsamen Ton für alle Bilder. Profile aus älteren Versionen behalten ihre Einstellung.

**Auch nativecast selbst übertragen** ist ausgeschaltet. Gemeint ist der Ton der Streams, die du gerade anschaust. Unter Linux ist er trotzdem dabei, wenn ein Kanal oder Ausgabegerät gewählt ist, auf dem er läuft.

Die Liste zeigt Programme, die gerade Ton abspielen. Spiele unter Wine und Proton stehen dort mit ihrem eigenen Namen. Andere Programme lassen sich eintippen, mit dem Namen ihrer Programmdatei (unter Windows ohne `.exe`). „Discord“ steht für alle bekannten Discord-Programme.

Unter Linux stehen darunter auch **Kanäle und Ausgabegeräte**, zum Beispiel die Kanäle von OpenXLR. Ein gewählter Kanal enthält alles, was dort läuft, auch Discord. Mischungen wie „OpenXLR Stream“ enthalten bereits andere Kanäle; wer zusätzlich deren Programme oder Kanäle wählt, überträgt sie doppelt. Beim ganzen System lässt ein angehakter Kanal die Programme aus, die direkt in ihn spielen.

### Ton für jedes Bild

Mit **Automatisch** überträgt ein Monitor das ganze System und ein Fenster nur den Ton seines Programms. Läuft der Stream, lässt sich das unter **Du überträgst** für jedes Bild ändern. Ein Profil merkt sich diese Auswahl nach dem Namen des Bildes.

Zuschauer hören nichts doppelt: Solange der Ton eines Monitors an ist, sind die einzelnen Programme stumm, denn sie sind darin schon enthalten. Schaltet man den Monitor in der Leiste unten bei **Ton** stumm, gehen die Programme von selbst an, jedes mit eigener Lautstärke. Übertragen wird nur, was jemand hört.

- Mehrere Monitore haben zusammen einen Ton, ebenso mehrere Fenster desselben Programms.
- Ein Fenster von Discord bleibt stumm, bis du seinen Ton selbst auswählst.
- Unter Linux verrät nur KDE, zu welchem Programm ein Fenster gehört. Anderswo bleibt es stumm, bis du das Programm auswählst.
- Zuschauer mit Version 0.6 oder älter bekommen alles in einem Ton.

### Zuschauen im Browser

Mit einer eigenen kleinen Webseite reicht zum Zuschauen ein Link wie `https://cast.example.com/t/k3vq-7mfa-x2ne`. Die Seite besteht nur aus Dateien. Der Stream läuft wenn möglich nicht über ihren Server, sondern vom Browser direkt zum Streamer (WebRTC, verschlüsselt).

1. Die Seite auf einen Server bringen, siehe [Webseite selbst hosten](#webseite-selbst-hosten).
2. In der App unter **Eigene Webseite und Relay** ihre Adresse eintragen. Danach gibt es bei jedem Freund auch **Mehr → Link für den Browser kopieren**.

- Browser: aktuelle Versionen von Chrome, Edge und Firefox. Safari ist nicht getestet.
- Niemand muss sich anmelden oder einen Namen eingeben. Zuschauer heißen zuerst zum Beispiel „Gast 123“ und können ihren Namen unten links ändern, auch während des Streams.
- Der Link enthält den Code des Freundes und gilt genauso lange. Der Webserver sieht ihn beim Aufruf. Mit einem `#` vor dem Code, also `/t/#k3vq-7mfa-x2ne`, bleibt er im Browser.
- Mehrere Bilder zeigt die Seite wie die App. Über ein öffentliches Relay und auf Geräten, die nicht alle gleichzeitig schaffen, gibt es eines auf einmal; umschalten lässt es sich unten in der Leiste.
- Nach einem Update von nativecast auch die Seite [aktualisieren](#webseite-selbst-hosten). Ältere Seiten funktionieren weiter, zeigen aber nur das erste Bild.
- Zum Verbindungsaufbau nutzen beide Seiten die öffentlichen Server von [iroh](https://www.iroh.computer) sowie STUN-Server von Cloudflare und Google. Diese sehen IP-Adressen, aber keine Inhalte.
- Gehen unterwegs Pakete verloren, etwa im WLAN, sinkt die Qualität. Im Test blieben bei 0,1 % Verlust noch etwa 5 bis 10 Mbit/s. Das gilt dann für alle, denn es gibt nur eine Bitrate für alle Zuschauer.
- Manche Netze lassen keine direkte Verbindung zu, zum Beispiel in Firmen oder im Mobilfunk. Dann läuft der Stream über das Relay neben der Webseite, weiterhin Ende zu Ende verschlüsselt. Seine Geschwindigkeit hängt vom Server ab. nativecast findet es über die eingetragene Adresse.
- Ohne eigenes Relay bleibt nur ein öffentliches von iroh. Das reicht für etwa 0,3 Mbit/s, das Bild ist dann sehr unscharf.
- Auch Zuschauer in der App nutzen dieses Relay, wenn sie nach ein paar Sekunden keinen direkten Weg gefunden haben. Die Adresse erfahren sie beim Verbinden von nativecast; Codes und Links bleiben gleich.
- Ohne Schlüssel kann jeder, der die Adresse kennt, auch andere iroh-Verbindungen über das Relay leiten. Dagegen hilft ein [Schlüssel](#relay-mit-schlüssel).

### Webseite selbst hosten

Zur Webseite gehört ein kleines Relay. Es hilft Browsern, die den Streamer nicht direkt erreichen, und läuft immer unter derselben Adresse wie die Seite. Beides gibt es als fertige Docker-Images für x86 und ARM.

#### Auf einem Server (VPS)

Nötig sind Docker mit Compose ab Version 2.23.1 und eine Domain, die auf den Server zeigt. Die TCP-Ports 80 und 443 müssen offen und frei sein.

```sh
mkdir nativecast && cd nativecast
curl -fLO https://raw.githubusercontent.com/gingerthighs/nativecast/main/web/compose.server.yml
echo "SITE_ADDRESS=cast.example.com" > .env
docker compose -f compose.server.yml up -d
```

Das HTTPS-Zertifikat holt sich die Seite selbst. Beim ersten Start dauert das einen Moment, danach läuft alles auch nach einem Neustart des Servers weiter.

- Aktualisieren: `docker compose -f compose.server.yml pull` und danach noch einmal `up -d` wie oben.
- Eine bestimmte Version statt der neuesten: `VERSION=0.5.0` in der `.env`.
- Läuft der Stream über das Relay, geht er durch den Server: bei jedem Zuschauer einmal hinein und einmal hinaus. Mit 15 Mbit/s sind das rund 13,5 GB pro Stunde.

#### Relay mit Schlüssel

Mit einem Schlüssel nimmt das Relay nur noch Streamer an, die ihn kennen, und deren Zuschauer. Er kommt auf dem Server in die `.env`:

```sh
echo "RELAY_KEY=$(openssl rand -hex 32)" >> .env
docker compose -f compose.server.yml up -d
```

Jeder, der über dieses Relay streamt, trägt ihn in nativecast unter „Eigene Webseite und Relay“ ein. Zuschauer brauchen nichts einzustellen: nativecast gibt ihnen den Schlüssel verschlüsselt weiter, aber nur, wenn ihr Code gilt.

- Streamer und Zuschauer in der App brauchen dafür eine Version, die Schlüssel kennt. Ältere nehmen weiter den direkten Weg oder ein öffentliches Relay. Auch die `compose.server.yml` und das Image auf dem Server müssen aktuell sein.
- Wer einmal zuschauen durfte, könnte den Schlüssel auslesen. Ein neuer in der `.env` und bei den Streamern sperrt den alten aus.
- Browser können ihn nur in der Adresse `/relay?token=…` mitschicken. Ein Proxy davor sollte diese Aufrufe nicht protokollieren.

#### Übersicht über das Relay

Auf Wunsch zeigt der Server unter `https://cast.example.com/stats/`, wie viel gerade über das Relay läuft, wie viele verbunden sind, die Bitrate der letzten 24 Stunden und die Datenmenge pro Tag und Monat. Dafür kommt ein Passwort in die `.env`:

```sh
echo "STATS_PASSWORD=$(openssl rand -hex 16)" >> .env
docker compose -f compose.server.yml up -d
```

Der Benutzername ist `admin`. Ohne Passwort gibt es die Seite nicht, und nichts wird aufgezeichnet.

- Zu sehen sind nur Summen. Wer wie viel verbraucht, verrät das Relay nicht.
- Auch Streamer, die nativecast nur offen haben, zählen als Verbindung.
- Aufgezeichnet wird, solange das Passwort gesetzt ist. Die Seite selbst muss dafür nicht offen sein. Werte bleiben rund zwei Monate erhalten.

#### Hinter einem vorhandenen Reverse Proxy

Laufen auf dem Server schon Caddy, nginx, Traefik oder ein Tunnel wie Pangolin, kümmern die sich um HTTPS. In die `.env` gehört dann:

```sh
SITE_ADDRESS=:80
HTTP_PORT=127.0.0.1:8080
HTTPS_PORT=127.0.0.1:8443
```

Der Proxy leitet die ganze Domain an `http://127.0.0.1:8080` weiter; `HTTPS_PORT` bleibt dabei ungenutzt. Er muss WebSockets durchlassen, die braucht das Relay unter `/relay`. Bei Caddy genügt das:

```
cast.example.com {
	reverse_proxy 127.0.0.1:8080
}
```

Läuft der Proxy selbst in einem Container, erreicht er `127.0.0.1` nicht. Dann gehören beide in ein gemeinsames Docker-Netz, und das Ziel ist `http://web:80`.

#### Auf dem eigenen Rechner

`make up` baut Seite und Relay aus dem Quelltext und startet sie unter `http://localhost:8080`. Nötig ist Docker mit buildx (unter Arch das Paket `docker-buildx`). Der Port lässt sich in `web/.env` ändern, siehe `web/.env.example`. Für Zuschauer gehört ein Reverse Proxy oder Tunnel mit HTTPS davor, sonst sperren Browser die Wiedergabe. Eigene Dienste dafür passen in `web/compose.override.yml`; `make up` startet sie mit, Git ignoriert die Datei.

Zieht die Seite später auf einen Server um, muss sie auf dem eigenen Rechner beendet werden (`make down`). nativecast nimmt sonst weiter das Relay dort, und Zuschauer finden es nicht.

#### Ohne Docker

`make web` baut die Dateien nach `web/dist`; nötig sind Node 20 oder neuer, clang und einmalig `make setup-web`. Jeder Webserver geht, wenn er für `/t/…` die `index.html` liefert. Für das Relay leitet er `/relay` und `/ping` an [iroh-relay](https://github.com/n0-computer/iroh/tree/main/iroh-relay) mit `web/relay.toml` weiter, siehe `web/Caddyfile`.

### Profile

**Profil → Neues Profil…** speichert die aktuellen Einstellungen unter einem eigenen Namen, zum Beispiel für Filmabende oder ein bestimmtes Spiel. Es gibt beliebig viele Profile, und jedes lässt sich ändern, umbenennen und löschen. Weichen die Einstellungen vom gewählten Profil ab, erscheinen **Profil speichern** und **Verwerfen**, auch während eines Streams.

- **Windows**: Das Profil merkt sich die angehakten Monitore und Fenster. Was davon gerade nicht da ist, wird ausgelassen. Ist nichts davon da, fragt die App nach einem anderen Bild.
- **Linux**: Beim ersten Start mit einem Profil fragt der Systemdialog nach dem Bild. Erlaubt man dort das Merken, startet das Profil danach ohne Rückfrage. **Neu wählen** öffnet den Dialog beim nächsten Start wieder.

### Fernsteuern

1. Der Zuschauer klickt in der Leiste unter dem Bild auf **Steuern**.
2. Der Host sieht oben im Fenster, wer fragt, und klickt auf **Erlauben** oder **Ablehnen**.
3. **Steuerung beenden** oder Strg+Alt+X gibt die Steuerung zurück. Der Host kann sie jederzeit mit **Beenden** wegnehmen.

Es steuert immer nur eine Person. Bei mehreren Bildern wirkt die Maus in dem, auf das sie zeigt. Solange sie steuert, wird kopierter Text in beide Richtungen abgeglichen: hier kopieren, dort einfügen und umgekehrt. Was der Zuschauer zuletzt kopiert hat, geht gleich zu Beginn an den Host. Bilder und Dateien werden nicht übertragen, Texte über 1 MB auch nicht.

Was bei einer Anfrage passiert, stellt der Host unter **Steuern** für jeden Freund einzeln ein: **mit Rückfrage** ist voreingestellt, **nie** lehnt immer ab, **ohne Rückfrage** überspringt die Frage. Dann kann jeder, der diesen Code hat, den PC sofort bedienen. Nimmt der Host die Steuerung weg, wird bis zur nächsten Zusage bei allen wieder gefragt.

- **Windows**: Programme, die als Administrator laufen, nehmen keine Eingaben an, ebenso die Abfrage der Benutzerkontensteuerung. In einem geteilten Fenster gelten Klicks und Tasten nur für dieses Programm. Ein sicherer Schutz ist das nicht, also nur Leuten erlauben, denen man vertraut.
- **Linux**: Steuern lassen sich nur ganze Monitore, keine einzelnen Fenster. Unter niri, Sway und Hyprland geht es direkt. KDE und GNOME fragen den Host zusätzlich mit einem Systemdialog. Unter GNOME wird die Zwischenablage nicht abgeglichen.
- Tasten, die das eigene System abfängt, zum Beispiel die Windows-Taste oder Alt+Tab, wirken nur auf dem eigenen PC.

## Installieren

Fertige Programme gibt es unter [Releases](https://github.com/gingerthighs/nativecast/releases).

### Windows 10 (2004) oder neuer

`nativecast.exe` herunterladen und starten. Das Programm ist nicht signiert, deshalb kann Windows beim ersten Start warnen.

Oben im Fenster bietet es an, sich zu **installieren**. Danach findest du es im Startmenü, über die Windows-Suche und in den Einstellungen unter „Installierte Apps“, wo es sich auch wieder entfernen lässt. Administratorrechte sind nicht nötig, das Programm liegt dann in `%LOCALAPPDATA%\Programs\nativecast`. Die heruntergeladene Datei kannst du löschen. Wer nichts installieren möchte, startet weiter einfach die Datei. In der Eingabeaufforderung geht beides mit `nativecast.exe install` und `nativecast.exe uninstall`.

### Arch Linux und CachyOS

```sh
sudo pacman -S --needed gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-libav gst-plugin-pipewire gst-plugin-va pipewire-alsa xdg-desktop-portal
chmod +x nativecast
./nativecast
```

Dazu gehört das Portal des Desktops, unter KDE zum Beispiel `xdg-desktop-portal-kde`. Andere Distributionen brauchen PipeWire und GStreamer 1.20 oder neuer; dort am besten selbst bauen.

### Startmenü und Icon unter Linux

Oben im Fenster bietet nativecast an, sich zu **installieren**. Weiter unten unter **Programm** lässt es sich wieder aus dem Startmenü entfernen. Dasselbe geht ohne Fenster:

```sh
./nativecast install
```

Das legt für dich einen Eintrag im Startmenü an, ohne Root-Rechte. Damit öffnen sich auch [Links zu Streams](#links-die-nativecast-öffnen). Unter Wayland bekommt auch das Fenster erst damit sein Icon. Das ist freiwillig und klappt genauso nach `cargo install`; von selbst legt nativecast nichts an, es hält nur seinen eigenen Eintrag aktuell.

- Der Eintrag startet das Programm dort, wo es gerade liegt. Nach dem Verschieben noch einmal installieren.
- `nativecast uninstall` entfernt beides wieder. Das Programm selbst bleibt liegen.
- In Version 0.5.0 hießen die Befehle `install-desktop-entry` und `uninstall-desktop-entry`. Das geht weiterhin.
- Einen selbst angelegten Eintrag `nativecast.desktop` lassen beide Befehle unverändert.

### Aktualisieren

Oben im Fenster steht die Version. Gibt es eine neuere, erscheint daneben **Auf … aktualisieren**: Ein Klick lädt sie von GitHub, ersetzt das Programm und startet es neu. Freunde, Codes und Einstellungen bleiben. Läuft gerade ein Stream, fragt nativecast vorher.

- Die neue Datei wird erst verwendet, wenn ihre Prüfsumme stimmt und sie auf deinem System läuft. Sonst bleibt alles beim Alten.
- Unter Linux ersetzt das Update die Datei, die du gestartet hast. Darfst du sie nicht ändern, zum Beispiel in `/usr/bin`, sagt die App das. Selbst gebaute Programme aktualisierst du am besten selbst.
- Bis Version 0.4.1 gibt es den Knopf noch nicht. Einmal musst du also noch selbst herunterladen.

### Getestet

| System | Grafik | Stand |
| --- | --- | --- |
| Windows 11 | AMD | läuft |
| Arch Linux mit niri (Wayland) | AMD | läuft |
| NVIDIA, Intel, KDE, GNOME | | vorgesehen, noch nicht ausprobiert |

Findet die App keinen Encoder auf der Grafikkarte, rechnet der Prozessor. Das kostet deutlich mehr Leistung.

## Verbindung und Privatsphäre

- Die Verbindung läuft über [iroh](https://iroh.computer) (QUIC). Klappt der direkte Weg nicht, geht der Stream über das eigene Relay des Streamers oder, wenn er keines hat, über öffentliche des iroh-Projekts. Die App zeigt dann „über Relay“ an.
- Relays können nicht mitlesen. Die öffentlichen sind aber gedrosselt und werden mit vielen anderen geteilt, der Stream kann dort also langsamer sein.
- Wie bei jeder direkten Verbindung sehen Host und Zuschauer gegenseitig ihre IP-Adresse.
- Beim Start und alle 12 Stunden fragt die App bei GitHub nach, ob es eine neue Version gibt. GitHub sieht dabei deine IP-Adresse. Unter **Programm** lässt sich das ausschalten.
- **Ein Code ist der Schlüssel zu deinem Stream.** Wer ihn hat, darf alles, was du diesem Freund erlaubt hast. Ist er in falsche Hände geraten, gib dem Freund einen neuen. Mit dem alten lässt sich dann höchstens noch feststellen, ob nativecast bei dir läuft und welche IP-Adresse du hast.
- Freunde, Codes, Einstellungen und „Zuletzt“ stehen in dieser Datei. Löschst du sie, während nativecast geschlossen ist, fängst du ganz von vorne an:
  - Windows: `%APPDATA%\nativecast\config`
  - Linux: `~/.config/nativecast/config`

## Selbst bauen

Nötig sind Rust 1.96 oder neuer und CMake, dazu:

- **Windows**: Visual Studio Build Tools mit C++
- **Arch**: `sudo pacman -S --needed base-devel rust clang cmake pipewire alsa-lib gstreamer gst-plugins-base gst-plugins-bad`

```sh
git clone https://github.com/gingerthighs/nativecast
cd nativecast
cargo build --release
```

Unter Linux gibt es für alle Aufgaben auch ein Makefile. `make` zeigt, was es kann.

Das Programm liegt danach in `target/release`. Ohne Fenster lässt es sich auch bedienen, siehe `nativecast --help`.

<details>
<summary>Aufbau des Codes</summary>

| Datei | Aufgabe |
| --- | --- |
| `src/share.rs` | Host: ein Encoder je Bild, Verteilung an alle Zuschauer, Bitrate anpassen |
| `src/friends.rs` | Freunde, ihre Codes und Rechte |
| `src/door.rs` | Rückfrage bei neuen Geräten |
| `src/watch.rs` | Zuschauer: empfangen, decodieren, anzeigen, abspielen |
| `src/remote.rs`, `src/grab.rs` | Fernsteuerung: Regeln und Nachrichten, Eingaben des Zuschauers |
| `src/audio_select.rs`, `src/audio_mix.rs` | Auswahl der Programme, Mischer für Windows |
| `src/profile.rs`, `src/config.rs` | Profile und Einstellungen |
| `src/sync.rs` | Wiedergabeuhr, hält Bild und Ton zusammen |
| `src/instance.rs` | Findet ein schon offenes Fenster |
| `src/update.rs` | Sucht nach neuen Versionen und tauscht das Programm aus |
| `src/short.rs` | Kurze Codes |
| `src/net.rs`, `src/proto.rs` | Verbindung, Code, Paketformat |
| `src/web.rs`, `web/` | Zuschauer im Browser: WebRTC im Host, Webseite aus TypeScript, WebAssembly und WebCodecs |
| `src/platform/windows` | Windows.Graphics.Capture, Media Foundation, WASAPI, SendInput, Installation |
| `src/platform/linux` | Desktop-Portal, GStreamer, PipeWire, virtuelle Eingabegeräte, Eintrag im Startmenü |
| `src/ui.rs`, `src/render.rs` | Fenster (egui) und Videoausgabe (OpenGL) |

Encoder unter Linux, in dieser Reihenfolge: VA-API (AMD, Intel), NVENC (NVIDIA), x264 und OpenH264 (Prozessor).

</details>

## Lizenz

[MIT](LICENSE). Die Lizenzen der enthaltenen Bibliotheken liegen jedem Release als `THIRD-PARTY-LICENSES.txt` bei.
