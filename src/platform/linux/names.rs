//! Finds out what the user has chosen in the desktop's picker.
//!
//! The portal only tells the place of a monitor, and nothing about a window.
//! KWin adds the application to the name of the PipeWire stream. Elsewhere it
//! stays at "Fenster".

use crate::audio_select::Program;
use anyhow::{Result, anyhow};
use pipewire::{
    self as pw,
    context::ContextRc,
    main_loop::MainLoopRc,
    node::{Node, NodeListener},
    types::ObjectType,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_output::{self, WlOutput},
        wl_registry::WlRegistry,
    },
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};

/// How KWin's streams are called, followed by a connector or an application.
const KWIN: &str = "kwin-screencast-";

/// What the portal says about a picture.
#[derive(Clone, Default)]
pub struct Hint {
    pub node: u32,
    /// Nothing if the portal does not tell.
    pub window: Option<bool>,
    pub position: Option<(i32, i32)>,
    /// The connector on KDE. Other desktops may use it for something else.
    pub mapping_id: Option<String>,
}

#[derive(Clone, Default, Debug)]
struct Monitor {
    connector: String,
    make: String,
    model: String,
    position: (i32, i32),
}

impl Monitor {
    fn label(&self) -> String {
        let known = |s: &&str| !s.is_empty() && !s.eq_ignore_ascii_case("unknown");
        let make = Some(self.make.trim()).filter(known).filter(|make| !self.model.starts_with(make));
        match (Some(self.model.trim()).filter(known), &self.connector[..]) {
            (None, "") => "Monitor".into(),
            (None, connector) => format!("Monitor {connector}"),
            (Some(model), connector) => {
                let model = make.map_or(model.to_owned(), |make| format!("{make} {model}"));
                if connector.is_empty() { model } else { format!("{model} ({connector})") }
            }
        }
    }
}

/// Names for all pictures of a session, each of them different. Nothing where
/// not even the kind is known. For windows also the application, if the desktop
/// tells it. Takes a moment and blocks the calling thread, which has to belong to the
/// runtime.
pub fn find(hints: &[Hint]) -> Vec<(Option<String>, Option<Program>)> {
    let monitors = monitors().unwrap_or_default();
    let nodes: Vec<_> = hints.iter().map(|h| h.node).collect();
    let streams = stream_names(&nodes).unwrap_or_else(|e| {
        eprintln!("Name der Quelle: {e:#}");
        HashMap::new()
    });
    let stream = |h: &Hint| streams.get(&h.node).map(String::as_str);
    let names = distinct(hints.iter().map(|h| name(h, stream(h), &monitors, &application)).collect());
    let ids: Vec<_> = hints.iter().map(|h| stream(h)?.strip_prefix(KWIN).filter(|_| h.window == Some(true))).collect();
    let windows = match ids.iter().any(Option::is_some) {
        true => tokio::runtime::Handle::current().block_on(windows_in_time()).unwrap_or_else(|e| {
            eprintln!("Programme der Fenster: {e:#}");
            Vec::new()
        }),
        false => Vec::new(),
    };
    names.into_iter().zip(ids).map(|(name, id)| (name.clone(), id.and_then(|id| program(id, name, &windows)))).collect()
}

/// A window as KWin describes it.
#[derive(Clone, Default, Debug)]
struct Window {
    /// Its application, by menu entry and by class.
    ids: [String; 2],
    process: u32,
}

/// Names matter more than this, and [`find`] has to be quick.
const ANSWER_TIME: Duration = Duration::from_millis(500);

/// All windows. Only KDE answers.
async fn windows() -> Result<Vec<Window>> {
    use ashpd::zbus::{Connection, OwnedVariant};
    type Match = (String, String, String, i32, f64, HashMap<String, OwnedVariant>);
    let bus = Connection::session().await?;
    let kwin = async |path: &str, interface: &str, method: &str, text: &str| {
        bus.call_method(Some("org.kde.KWin"), path, Some(interface), method, &(text,)).await
    };
    let reply = kwin("/WindowsRunner", "org.kde.krunner1", "Match", "").await?;
    let mut ids: Vec<String> = Vec::new();
    for (id, ..) in reply.body().deserialize::<Vec<Match>>()? {
        // In front of it is what to do with the window.
        let id = id.split_once('_').map_or(id.clone(), |(_, id)| id.to_owned());
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let describe = |info: HashMap<String, OwnedVariant>| {
        let text = |key: &str| info.get(key).and_then(|v| v.downcast_ref::<String>().ok()).unwrap_or_default();
        let process = info.get("pid")?.downcast_ref::<i32>().ok()?;
        Some(Window { ids: [text("desktopFile"), text("resourceClass")], process: process.try_into().ok()? })
    };
    let mut windows = Vec::new();
    for id in ids {
        // Some may be closed by now.
        let Ok(reply) = kwin("/KWin", "org.kde.KWin", "getWindowInfo", &id).await else { continue };
        windows.extend(reply.body().deserialize().ok().and_then(describe));
    }
    Ok(windows)
}

async fn windows_in_time() -> Result<Vec<Window>> {
    tokio::time::timeout(ANSWER_TIME, windows()).await?
}

/// The application with this id. Several windows of it cannot be told apart.
fn program(id: &str, name: Option<String>, windows: &[Window]) -> Option<Program> {
    let id = id.strip_suffix(".desktop").unwrap_or(id);
    let (own, others): (Vec<_>, Vec<_>) = windows.iter().partition(|w| w.ids.iter().any(|i| i == id));
    let processes: Vec<u32> = own.iter().map(|w| w.process).collect();
    let others = others.iter().map(|w| w.process).filter(|p| !processes.contains(p)).collect();
    let mut names = vec![id.to_owned()];
    names.extend(name.filter(|n| n != id));
    (!id.is_empty()).then_some(Program { names, processes, others })
}

fn name(
    hint: &Hint,
    stream: Option<&str>,
    monitors: &[Monitor],
    application: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let told = stream.and_then(|s| s.strip_prefix(KWIN)).filter(|s| !s.is_empty());
    if hint.window? {
        return Some(told.map_or("Fenster".into(), |id| application(id).unwrap_or_else(|| id.to_owned())));
    }
    let connector = |c: Option<&str>| monitors.iter().find(|m| !m.connector.is_empty() && Some(&m.connector[..]) == c);
    let monitor = connector(hint.mapping_id.as_deref())
        .or_else(|| connector(told))
        .or_else(|| monitors.iter().find(|m| Some(m.position) == hint.position));
    Some(monitor.map_or("Monitor".into(), Monitor::label))
}

/// Two windows of an application must not look the same in a list.
fn distinct(mut names: Vec<Option<String>>) -> Vec<Option<String>> {
    for i in 1..names.len() {
        let (before, rest) = names.split_at_mut(i);
        let Some(name) = &mut rest[0] else { continue };
        let taken = |n: &str| before.iter().flatten().any(|b| b == n);
        if taken(name) {
            *name = (2..).map(|k| format!("{name} {k}")).find(|n| !taken(n)).unwrap();
        }
    }
    names
}

fn monitors() -> Result<Vec<Monitor>> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Outputs>(&connection)?;
    let handle = queue.handle();
    let positions: Option<ZxdgOutputManagerV1> = globals.bind(&handle, 1..=3, ()).ok();
    let mut outputs = Outputs::default();
    for global in globals.contents().clone_list().iter().filter(|g| g.interface == "wl_output") {
        let index = outputs.0.len();
        let output: WlOutput = globals.registry().bind(global.name, global.version.min(4), &handle, index);
        if let Some(positions) = &positions {
            positions.get_xdg_output(&output, &handle, index);
        }
        outputs.0.push(Monitor::default());
    }
    queue.roundtrip(&mut outputs)?;
    Ok(outputs.0)
}

#[derive(Default)]
struct Outputs(Vec<Monitor>);

impl Dispatch<WlRegistry, GlobalListContents> for Outputs {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, usize> for Outputs {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(monitor) = state.0.get_mut(*index) else { return };
        match event {
            wl_output::Event::Geometry { make, model, .. } => (monitor.make, monitor.model) = (make, model),
            wl_output::Event::Name { name } => monitor.connector = name,
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, usize> for Outputs {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(monitor) = state.0.get_mut(*index) else { return };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => monitor.position = (x, y),
            // Compositors with an older wl_output only tell it here.
            zxdg_output_v1::Event::Name { name } => monitor.connector = name,
            _ => {}
        }
    }
}

delegate_noop!(Outputs: ZxdgOutputManagerV1);

/// What the given PipeWire nodes call themselves.
fn stream_names(nodes: &[u32]) -> Result<HashMap<u32, String>> {
    pw::init();
    let main_loop = MainLoopRc::new(None)?;
    let context = ContextRc::new(&main_loop, None)?;
    let core = context.connect_rc(None).map_err(|_| anyhow!("PipeWire nicht erreichbar"))?;
    let registry = core.get_registry_rc()?;
    let names = Rc::new(RefCell::new(HashMap::new()));
    // The registry does not know this property, but the node itself does.
    let bound: Rc<RefCell<Vec<(Node, NodeListener)>>> = Default::default();
    let _listener = registry
        .add_listener_local()
        .global({
            let (registry, names, bound, nodes) =
                (registry.downgrade(), names.clone(), bound.clone(), nodes.to_owned());
            move |global| {
                if global.type_ != ObjectType::Node || !nodes.contains(&global.id) {
                    return;
                }
                let Some(node) = registry.upgrade().and_then(|r| r.bind::<Node, _>(global).ok()) else { return };
                let (id, names) = (global.id, names.clone());
                let info = move |info: &pw::node::NodeInfoRef| {
                    if let Some(name) = info.props().and_then(|p| p.get("media.name")) {
                        names.borrow_mut().insert(id, name.to_owned());
                    }
                };
                let listener = node.add_listener_local().info(info).register();
                bound.borrow_mut().push((node, listener));
            }
        })
        .register();
    // The first round lists the nodes, the second one delivers their details.
    let rounds = Cell::new(0);
    let _done = core
        .add_listener_local()
        .done({
            let (main_loop, core) = (main_loop.downgrade(), core.downgrade());
            move |_, _| {
                rounds.set(rounds.get() + 1);
                if (rounds.get() == 2 || core.upgrade().is_none_or(|c| c.sync(0).is_err()))
                    && let Some(main_loop) = main_loop.upgrade()
                {
                    main_loop.quit();
                }
            }
        })
        .register();
    core.sync(0)?;
    let quit = main_loop.downgrade();
    let timeout = main_loop.loop_().add_timer(move |_| {
        if let Some(main_loop) = quit.upgrade() {
            main_loop.quit();
        }
    });
    timeout.update_timer(Some(Duration::from_millis(500)), None);
    main_loop.run();
    bound.borrow_mut().clear();
    Ok(names.take())
}

/// What an application is called in the menu of the desktop.
fn application(id: &str) -> Option<String> {
    let id = id.strip_suffix(".desktop").unwrap_or(id);
    if id.starts_with('/') {
        return menu_name(&std::fs::read_to_string(format!("{id}.desktop")).ok()?);
    }
    let var = |key| std::env::var(key).ok().filter(|v| !v.is_empty());
    let own = var("XDG_DATA_HOME").map(PathBuf::from).or_else(|| Some(Path::new(&var("HOME")?).join(".local/share")));
    if let Some(game) = id.strip_prefix("steam_app_").filter(|n| n.parse::<u64>().is_ok()) {
        return steam_game(&own?.join("Steam"), game);
    }
    let all = var("XDG_DATA_DIRS").unwrap_or("/usr/local/share:/usr/share".into());
    let file = format!("applications/{id}.desktop");
    own.into_iter()
        .chain(all.split(':').map(PathBuf::from))
        .find_map(|dir| menu_name(&std::fs::read_to_string(dir.join(&file)).ok()?))
}

/// Games under Proton are only known by their number.
fn steam_game(steam: &Path, id: &str) -> Option<String> {
    let libraries = std::fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
    let others = steam_values(&libraries, "path").map(PathBuf::from);
    std::iter::once(steam.to_owned()).chain(others).find_map(|library| {
        let game = std::fs::read_to_string(library.join(format!("steamapps/appmanifest_{id}.acf"))).ok()?;
        steam_values(&game, "name").next().map(str::to_owned)
    })
}

/// Lines like `"name"  "Portal"`.
fn steam_values<'a>(file: &'a str, key: &str) -> impl Iterator<Item = &'a str> {
    let key = format!("\"{key}\"");
    file.lines().filter_map(move |line| {
        let value = line.trim().strip_prefix(&key)?.trim().strip_prefix('"')?.strip_suffix('"')?;
        Some(value).filter(|v| !v.is_empty())
    })
}

fn menu_name(file: &str) -> Option<String> {
    let entry = file.lines().skip_while(|l| l.trim() != "[Desktop Entry]").skip(1);
    let values: Vec<_> = entry.take_while(|l| !l.starts_with('[')).filter_map(|l| l.split_once('=')).collect();
    let get = |key: &str| values.iter().find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_owned());
    get("Name[de]").or_else(|| get("Name")).filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(connector: &str, make: &str, model: &str, position: (i32, i32)) -> Monitor {
        Monitor { connector: connector.into(), make: make.into(), model: model.into(), position }
    }

    #[test]
    fn monitors_are_named_like_in_the_settings_of_the_desktop() {
        let all = [monitor("DP-2", "AOC", "Q27G4ZR", (0, 0)), monitor("DP-1", "AOC", "Q32G1WG4", (2134, 143))];
        let screen = Hint { window: Some(false), ..Default::default() };
        let name = |hint: &Hint, stream| name(hint, stream, &all, &|_| None).unwrap();
        let first = Hint { mapping_id: Some("DP-1".into()), ..screen.clone() };
        assert_eq!(name(&first, None), "AOC Q32G1WG4 (DP-1)");
        let placed = Hint { position: Some((0, 0)), mapping_id: Some("0x7f".into()), ..screen.clone() };
        assert_eq!(name(&placed, None), "AOC Q27G4ZR (DP-2)");
        assert_eq!(name(&screen, Some("kwin-screencast-DP-1")), "AOC Q32G1WG4 (DP-1)");
        assert_eq!(name(&screen, Some("something else")), "Monitor");

        assert_eq!(monitor("eDP-1", "Unknown", "", (0, 0)).label(), "Monitor eDP-1");
        assert_eq!(monitor("", "", "", (0, 0)).label(), "Monitor");
        assert_eq!(monitor("DP-3", "LG", "LG ULTRAGEAR", (0, 0)).label(), "LG ULTRAGEAR (DP-3)");
    }

    #[test]
    fn windows_are_named_after_their_application() {
        let window = Hint { window: Some(true), ..Default::default() };
        let menu = |id: &str| (id == "firefox").then(|| "Firefox".to_owned());
        let name = |hint: &Hint, stream| name(hint, stream, &[], &menu);
        assert_eq!(name(&window, Some("kwin-screencast-firefox")).unwrap(), "Firefox");
        assert_eq!(name(&window, Some("kwin-screencast-my.game")).unwrap(), "my.game");
        for unknown in [Some("kwin-screencast-"), Some("gnome"), None] {
            assert_eq!(name(&window, unknown).unwrap(), "Fenster");
        }
        assert_eq!(name(&Hint::default(), Some("kwin-screencast-firefox")), None);

        let file = "[Desktop Entry]\nName=Files\nName[de]=Dateien\n[Desktop Action new]\nName=New\n";
        assert_eq!(menu_name(file).unwrap(), "Dateien");
        let library = "\"0\"\n{\n\t\"path\"\t\t\"/games\"\n\t\"label\"\t\t\"\"\n}\n\"path\"\t\"/more\"";
        assert_eq!(steam_values(library, "path").collect::<Vec<_>>(), ["/games", "/more"]);
        assert_eq!(steam_values("\"name\"\t\t\"Half-Life 2\"", "name").next(), Some("Half-Life 2"));
        assert_eq!(menu_name("[Desktop Entry]\nExec=a\n[Desktop Action new]\nName=New\n"), None);
    }

    #[test]
    fn a_window_leads_to_the_processes_of_its_application() {
        let window = |file: &str, class: &str, process| Window { ids: [file.into(), class.into()], process };
        let windows = [
            window("firefox", "firefox", 10),
            window("steam", "steam", 20),
            window("", "steam_app_236390", 30),
            window("firefox", "firefox", 11),
        ];
        let firefox = program("firefox", Some("Firefox".into()), &windows).unwrap();
        assert_eq!(firefox.names, ["firefox", "Firefox"]);
        assert_eq!((&firefox.processes[..], &firefox.others[..]), (&[10, 11][..], &[20, 30][..]));
        // A game that Steam has started is not Steam.
        let steam = program("steam", None, &windows).unwrap();
        assert!(steam.owns([25, 20, 1]) && !steam.owns([31, 30, 20, 1]) && !steam.owns([5, 1]));
        let game = program("steam_app_236390", None, &windows).unwrap();
        assert!(game.owns([31, 30, 20, 1]) && !game.owns([25, 20, 1]));
        assert!(program("", None, &windows).is_none());
        // By its name at least.
        assert_eq!(program("mpv", None, &[]).unwrap().names, ["mpv"]);
    }

    #[test]
    fn every_name_is_given_only_once() {
        let names = ["A", "A 2", "A", "B"].map(|n| Some(n.to_owned()));
        let names: Vec<_> = distinct(names.into()).into_iter().flatten().collect();
        assert_eq!(names, ["A", "A 2", "A 3", "B"]);
    }

    /// For a look at the real desktop: NODE is the id of a running capture.
    #[test]
    #[ignore = "needs a desktop"]
    fn show_names_of_this_desktop() {
        let rt = crate::runtime();
        let _guard = rt.enter();
        println!("{:#?}", rt.block_on(windows_in_time()));
        let node = std::env::var("NODE").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
        println!("{:#?}", monitors());
        for window in [false, true] {
            println!("{:?}", find(&[Hint { node, window: Some(window), ..Default::default() }]));
        }
    }
}
