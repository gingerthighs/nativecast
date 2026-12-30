#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(any(windows, test))]
mod audio_mix;
mod audio_select;
mod clock;
mod config;
mod door;
mod friends;
mod grab;
mod instance;
mod media;
mod net;
mod platform;
mod preview;
mod profile;
mod proto;
mod remote;
mod render;
mod share;
mod short;
mod sync;
mod ui;
mod update;
mod watch;
mod web;

use anyhow::{Context, Result, bail, ensure};
use audio_select::{AudioSelection, Mode};
use friends::{Friend, Friends};
use platform::Limit;
use std::time::{Duration, Instant};

const HELP: &str = "\
nativecast – Desktop-Streaming in nativer Auflösung

  nativecast                       Fenster öffnen, oder das schon offene nach vorne holen
  nativecast CODE                  Fenster öffnen und gleich zuschauen, auch mit einem Link
  nativecast sources               Bild- und Tonquellen anzeigen
  nativecast friends               Freunde und ihre Codes anzeigen
  nativecast share [Optionen]      ohne Fenster streamen
      --friend F    nur den Code von F anzeigen, legt F bei Bedarf an
      --profile P   Einstellungen eines gespeicherten Profils verwenden
      --source N    Quelle aus der Liste (Standard: 0), mehrere mit Komma: 0,1
      --fps N       Bilder pro Sekunde, 5 bis 240 (Standard: 60)
      --mbit N      Bitrate (Standard: 15)
      --max-height N  höchste Auflösung, z. B. 1080 (Standard: 0, also Original)
      --audio-include A,B  nur diese Tonquellen übertragen, siehe „sources“
      --audio-exclude A,B  diese Tonquellen auslassen (Standard: Discord)
                    ohne --audio-include: Fenster mit dem Ton ihres Programms, Monitore mit allem
      --audio-own   auch übertragen, was im Fenster von nativecast läuft (nur unter Linux)
      --no-audio    ohne Ton
  nativecast watch CODE [Optionen] ohne Fenster empfangen, zeigt Messwerte
      --mute        ohne Ton
      --snapshot F  letztes Bild als PPM speichern, weitere Bilder als F.2, F.3 …
      --max-height N  höchste Auflösung, die gebraucht wird, z. B. 1080
  Beide:
      --seconds N   nach N Sekunden beenden

Als App einrichten, nur für dich und ohne Administratorrechte:
  nativecast install               ins Startmenü aufnehmen, Links zu Streams öffnen sich dann hier
                                   (unter Windows auch in die Liste der installierten Apps)
  nativecast uninstall [--quiet]   wieder entfernen, Einstellungen bleiben erhalten
      --quiet       ohne Rückfragen und Meldungen
";

pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime")
}

pub fn default_name() -> String {
    std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_else(|_| "Unbekannt".into())
}

struct Args(Vec<String>);

impl Args {
    fn flag(&mut self, name: &str) -> bool {
        let found = self.0.iter().position(|a| a == name);
        found.map(|i| self.0.remove(i)).is_some()
    }

    fn value(&mut self, name: &str) -> Result<Option<String>> {
        let Some(i) = self.0.iter().position(|a| a == name) else { return Ok(None) };
        self.0.remove(i);
        if i >= self.0.len() {
            bail!("{name} braucht einen Wert");
        }
        Ok(Some(self.0.remove(i)))
    }

    fn number(&mut self, name: &str, default: u32) -> Result<u32> {
        match self.value(name)? {
            Some(v) => v.parse().with_context(|| format!("{name}: keine Zahl")),
            None => Ok(default),
        }
    }

    fn finish(self) -> Result<()> {
        match self.0.first() {
            Some(a) => bail!("Unbekannte Option: {a}"),
            None => Ok(()),
        }
    }
}

fn main() -> Result<()> {
    let result = run();
    // NVIDIA's libraries may wait forever in their exit handlers if a stream
    // has just ended, so those are skipped once everything is saved.
    #[cfg(target_os = "linux")]
    {
        use std::io::Write;
        unsafe extern "C" {
            fn _exit(code: i32) -> !;
        }
        if let Err(e) = &result {
            eprintln!("Error: {e:?}");
        }
        let _ = std::io::stdout().flush();
        unsafe { _exit(result.is_err() as i32) }
    }
    #[cfg(not(target_os = "linux"))]
    result
}

fn run() -> Result<()> {
    let mut args = Args(std::env::args().skip(1).collect());
    let code = args.0.first().and_then(|a| a.parse::<short::Invite>().ok());
    // Links come from anywhere, so whatever else is in them is never a command.
    let link = args.0.first().is_some_and(|a| a.to_ascii_lowercase().starts_with(web::APP_LINK));
    if args.0.is_empty() || code.is_some() || link {
        return ui::run(code, link && code.is_none()).map_err(|e| anyhow::anyhow!("Fenster: {e}"));
    }
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    match args.0.remove(0).as_str() {
        "sources" => {
            for (i, s) in platform::list_sources().iter().enumerate() {
                println!("{i}: {}", s.label);
            }
            for a in platform::list_audio_sources() {
                println!("Ton: {a}");
            }
            Ok(())
        }
        "friends" => {
            let (secret, friends) = net::load_identity(&mut config::Config::load());
            for f in friends {
                let watch = if f.watch { "darf zuschauen" } else { "darf nicht zuschauen" };
                let code = proto::ShareCode { id: secret.public(), token: f.token };
                println!("{} ({watch}, Steuerung {}): {}", f.name, f.control.label(), short::ShortCode::new(&f.token));
                println!("  Langer Code: {code}");
            }
            Ok(())
        }
        "share" => cli_share(args),
        "watch" => cli_watch(args),
        // The longer names are from version 0.5.0 for Linux.
        "install" | "install-desktop-entry" => {
            args.finish()?;
            println!("Im Startmenü eingetragen: {}", platform::install()?.display());
            #[cfg(target_os = "linux")]
            println!(
                "Liegt das Programm später woanders, den Befehl dort noch einmal ausführen.\n\
                 Ein offenes Fenster zeigt das Icon erst nach einem Neustart von nativecast."
            );
            Ok(())
        }
        "uninstall" | "uninstall-desktop-entry" => {
            let quiet = args.flag("--quiet");
            args.finish()?;
            platform::uninstall(quiet)
        }
        "--version" => {
            println!("nativecast {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            print!("{HELP}");
            Ok(())
        }
    }
}

fn start_node(rt: &tokio::runtime::Runtime) -> Result<std::sync::Arc<net::Node>> {
    let mut cfg = config::Config::load();
    let (secret, friends) = net::load_identity(&mut cfg);
    let name = cfg.get("name").map(str::to_owned).unwrap_or_else(default_name);
    rt.block_on(net::Node::start(secret, Friends::new(friends), name, net::Page::load(&cfg)))
}

/// Finds a friend, or adds somebody new.
fn friend(friends: &Friends, name: &str) -> Result<Friend> {
    let mut list = friends.list();
    if let Some(known) = list.iter().find(|f| f.name.to_lowercase() == name.trim().to_lowercase()) {
        return Ok(known.clone());
    }
    let new = Friend::new(friends::check_name(&list, name, None).map_err(|e| anyhow::anyhow!("--friend: {e}"))?);
    list.push(new.clone());
    friends::save(&mut config::Config::load(), &list);
    friends.set(list);
    Ok(new)
}

fn cli_share(mut args: Args) -> Result<()> {
    let profiles = profile::load(&config::Config::load());
    let used = match args.value("--profile")? {
        Some(name) => Some(profile::find(&profiles, &name).with_context(|| format!("Kein Profil „{name}“"))?),
        None => None,
    };
    let saved = used.map(|i| profiles[i].clone());
    let sources = platform::list_sources();
    let indices = match (args.value("--source")?, &saved) {
        (Some(list), _) => list
            .split(',')
            .map(|n| n.trim().parse())
            .collect::<Result<Vec<usize>, _>>()
            .context("--source: keine Zahl")?,
        // On Linux the portal finds the sources again.
        (None, Some(p)) if cfg!(windows) => {
            let found: Vec<_> = p.sources.iter().filter_map(|key| platform::find_source(&sources, key)).collect();
            ensure!(!found.is_empty(), "Das Bild des Profils ist gerade nicht verfügbar");
            found
        }
        _ => vec![0],
    };
    let sources = indices.iter().map(|i| sources.get(*i).cloned()).collect::<Option<Vec<_>>>();
    let sources = sources.context("Quelle nicht gefunden")?;
    // For tests: heights of synthetic pictures.
    #[cfg(target_os = "linux")]
    let sources = match (args.flag("--test-pattern"), args.value("--test-patterns")?) {
        (false, None) => sources,
        (_, heights) => {
            let pattern = |height: &str| {
                let id = platform::SourceId::TestPattern(height.parse()?);
                anyhow::Ok(platform::Source { id, label: format!("Testbild {height}"), key: String::new() })
            };
            heights.as_deref().unwrap_or("720").split(',').map(pattern).collect::<Result<Vec<_>>>()?
        }
    };
    let (fps, mbit, height) = saved.as_ref().map_or((60, 15, 0), |p| (p.fps, p.mbit, p.height));
    let mut audio = saved.as_ref().map_or_else(AudioSelection::default, |p| p.audio.clone());
    let names = |list: String| list.split(',').map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect();
    if let Some(list) = args.value("--audio-include")? {
        (audio.mode, audio.include) = (Mode::Only, names(list));
    }
    if let Some(list) = args.value("--audio-exclude")? {
        audio.exclude = names(list);
        let excluded = audio.exclude.clone();
        audio.include.retain(|e| !audio_select::contains(&excluded, e));
    }
    audio.own |= args.flag("--audio-own");
    if args.flag("--no-audio") {
        audio.mode = Mode::Off;
    }
    let cfg = share::ShareConfig {
        sources: sources.iter().map(|s| s.id).collect(),
        settings: share::Settings {
            fps: args.number("--fps", fps)?.clamp(*share::FPS.start(), *share::FPS.end()),
            bitrate: args.number("--mbit", mbit)?.clamp(1, 200) * 1_000_000,
            limit: Limit::from_height(share::check_height(args.number("--max-height", height)?)),
            audio,
            sounds: saved.as_ref().map(|p| p.sounds.clone()).unwrap_or_default(),
        },
        remember: saved.map(|p| p.sources.into_iter().next().unwrap_or_default()),
    };
    let seconds = args.number("--seconds", u32::MAX)?;
    let only = args.value("--friend")?;
    args.finish()?;

    let rt = runtime();
    let node = start_node(&rt)?;
    let everybody = node.friends.list();
    let shown = match only {
        Some(name) => vec![friend(&node.friends, &name)?],
        None if everybody.is_empty() => vec![friend(&node.friends, "Freund 1")?],
        None => everybody,
    };
    // There may be a new one.
    node.recheck();
    let share = share::Share::start(rt.handle(), cfg, || {});
    // Nobody is there to answer.
    share.door.unattended();
    node.set_share(Some(share.clone()));
    println!("Quelle: {}", sources.iter().map(|s| s.label.as_str()).collect::<Vec<_>>().join(", "));
    let page = config::Config::load().get("web_url").unwrap_or_default().to_owned();
    for f in &shown {
        let who = if shown.len() > 1 { format!(" für {}", f.name) } else { String::new() };
        let code = node.code(f);
        let short = short::ShortCode::new(&f.token);
        println!("Kurzer Code{who}: {short}");
        println!("Code{who}: {code}");
        if let Some(link) = web::link(&page, &short) {
            println!("Link{who}: {link}");
        }
    }
    let start = Instant::now();
    // A restore token works only once, so the profile needs the new one.
    #[cfg(target_os = "linux")]
    let mut renew = used.filter(|_| sources[0].id == platform::SourceId::Portal).map(|i| profiles[i].name.clone());
    while start.elapsed().as_secs() < seconds as u64 {
        std::thread::sleep(Duration::from_secs(1));
        let s = share.status();
        #[cfg(target_os = "linux")]
        if s.ready
            && let Some(name) = renew.take()
        {
            profile::set_token(&mut config::Config::load(), &name, s.restore_token.clone().unwrap_or_default());
        }
        if share.is_closed() {
            bail!(s.error.unwrap_or_else(|| "Stream beendet".into()));
        }
        let several = s.pictures.len() > 1;
        for p in s.pictures {
            let name = if several { format!("{}: ", p.name) } else { String::new() };
            if let Some((w, h, encoder)) = p.format {
                println!("{name}{w}x{h} {:.1} fps {:.2} Mbit/s [{encoder}]", p.fps, p.mbps);
            } else if let Some(e) = p.error {
                println!("{name}{e}");
            }
        }
        if let Some(e) = s.audio_error {
            println!("Ton: {e}");
        }
    }
    net::close(&rt, &node);
    Ok(())
}

fn cli_watch(mut args: Args) -> Result<()> {
    let mute = args.flag("--mute");
    let snapshot = args.value("--snapshot")?;
    let limit = Limit::from_height(share::check_height(args.number("--max-height", 0)?));
    let seconds = args.number("--seconds", u32::MAX)?;
    if args.0.is_empty() {
        bail!("Code fehlt");
    }
    let code = args.0.remove(0).parse::<short::Invite>()?;
    args.finish()?;

    let rt = runtime();
    let node = start_node(&rt)?;
    let code = rt.block_on(node.find(&code))?;
    let watch = watch::Watch::start(rt.handle(), node.clone(), code, || {});
    watch.set_limit(limit);
    if mute {
        watch.set_volume(0.0);
    }
    let start = Instant::now();
    let mut last = Vec::new();
    while start.elapsed().as_secs() < seconds as u64 {
        std::thread::sleep(Duration::from_secs(1));
        let pictures = watch.pictures();
        let frames: Vec<_> = pictures.iter().filter_map(|p| p.frame()).collect();
        if !frames.is_empty() {
            last = frames;
        }
        let describe = |p: &std::sync::Arc<watch::Picture>| {
            let (w, h) = p.frame().map_or((0, 0), |f| (f.width, f.height));
            (format!("{w}x{h} {:.1} fps", p.fps()), p.skipped())
        };
        let (first, skipped) = pictures.first().map_or(("0x0 0.0 fps".into(), 0), describe);
        let s = watch.stats();
        println!(
            "{:?} {first} {:.2} Mbit/s {} {} ms, Puffer {} ms, ausgelassen {skipped}, Tonpakete {}, Pegel {:.3}",
            watch.status(),
            s.mbps,
            if s.relay { "Relay" } else { "direkt" },
            s.rtt_ms,
            s.delay_ms,
            watch.audio_packets.load(std::sync::atomic::Ordering::Relaxed),
            watch.take_peak(),
        );
        for p in pictures.iter().skip(1) {
            let (picture, skipped) = describe(p);
            println!("  {}: {picture}, ausgelassen {skipped}", p.name());
        }
    }
    watch.stop();
    net::close(&rt, &node);
    ensure!(!last.is_empty(), "Kein Bild empfangen");
    if let Some(path) = snapshot {
        for (i, frame) in last.iter().enumerate() {
            let path = if i == 0 { path.clone() } else { format!("{path}.{}", i + 1) };
            std::fs::write(&path, to_ppm(frame)).with_context(|| format!("{path} nicht schreibbar"))?;
        }
    }
    Ok(())
}

fn to_ppm(f: &media::Frame) -> Vec<u8> {
    let mut out = format!("P6 {} {} 255\n", f.width, f.height).into_bytes();
    for y in 0..f.height as usize {
        for x in 0..f.width as usize {
            let luma = (f.data[y * f.stride + x] as f32 - 16.0) * 255.0 / 219.0;
            let c = f.uv_offset + y / 2 * f.stride + (x & !1);
            let cb = (f.data[c] as f32 - 128.0) * 255.0 / 224.0;
            let cr = (f.data[c + 1] as f32 - 128.0) * 255.0 / 224.0;
            for v in [luma + 1.5748 * cr, luma - 0.1873 * cb - 0.4681 * cr, luma + 1.8556 * cb] {
                out.push(v.clamp(0.0, 255.0) as u8);
            }
        }
    }
    out
}
