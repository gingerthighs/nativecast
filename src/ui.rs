//! The window: share controls, viewer list and video tiles.

use crate::{
    audio_select::{self, AudioSelection, CHAT, Mode, PictureSound},
    config::Config,
    door::{self, Visitor},
    friends::{self, Friend, Friends},
    grab::Grab,
    instance::{self, Call, Claim},
    media::Frame,
    net::{self, Node},
    platform::{self, Limit, Source, SourceId},
    profile::{self, Profile},
    proto::{ShareCode, Token},
    remote::{Phase, Policy},
    render::VideoRenderer,
    share::{FPS, HEIGHTS, MAX_PICTURES, MBIT, PictureStatus, Settings, Share, ShareConfig, check_height},
    short::{Invite, ShortCode},
    update::{self, State, Updater, Version},
    watch::{Picture, Sound, Watch, WatchStatus},
    web,
};
use eframe::{
    egui::{
        self, Align2, Color32, Key, Rect, RichText, Sense, UserAttentionType, Vec2, ViewportCommand,
        containers::menu::{MenuButton, MenuConfig},
    },
    egui_glow, glow,
};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const ACCENT: Color32 = Color32::from_rgb(88, 134, 255);
const WARN: Color32 = Color32::from_rgb(240, 170, 60);
const BAD: Color32 = Color32::from_rgb(240, 96, 96);
const GOOD: Color32 = Color32::from_rgb(90, 200, 130);
const RECENT: usize = 5;
const HOME_SIZE: Vec2 = Vec2::new(460.0, 640.0);
const TITLE: &str = "nativecast";
const BAR_HEIGHT: f32 = 44.0;
/// What the numbers in the bar and the buttons to the right of them need together.
const NUMBERS_WIDTH: f32 = 650.0;
const SEVERAL_HINT: &str = "Bei vielen Desktops kannst du dort auch mehrere Bildschirme auf einmal wählen.";
/// A request may appear right under a click that was meant for something else.
const THINK: Duration = Duration::from_millis(700);
/// The shape of a picture that has not arrived yet.
const WIDE: Vec2 = Vec2::new(16.0, 9.0);

/// One for each picture, by its number.
#[derive(Default)]
struct Renderers(Vec<(u8, Arc<Mutex<VideoRenderer>>)>);

impl Renderers {
    fn get(&mut self, picture: u8) -> Arc<Mutex<VideoRenderer>> {
        if let Some((_, known)) = self.0.iter().find(|(number, _)| *number == picture) {
            return known.clone();
        }
        let new = Arc::<Mutex<VideoRenderer>>::default();
        self.0.push((picture, new.clone()));
        new
    }

    /// Frees the memory of all pictures but these.
    fn keep(&mut self, pictures: &[u8], gl: Option<&Arc<glow::Context>>) {
        self.0.retain(|(number, renderer)| {
            let stays = pictures.contains(number);
            if let Some(gl) = gl.filter(|_| !stays) {
                renderer.lock().unwrap().destroy(gl);
            }
            stays
        });
    }
}

/// One host and all of its pictures.
struct Tile {
    watch: Arc<Watch>,
    renderers: Renderers,
    remembered: bool,
}

impl Tile {
    fn new(watch: Arc<Watch>) -> Self {
        Self { watch, renderers: Default::default(), remembered: false }
    }
}

/// A picture together with what it looks like at the moment.
type Seen = (Arc<Picture>, Option<Arc<Frame>>);

/// What the line below the profile menu is asking for.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    NewName,
    Rename,
    Delete,
}

/// What the lines below a friend are asking about.
#[derive(Clone, Copy, PartialEq)]
enum AskFriend {
    Rename(Token),
    Renew(Token),
    Remove(Token),
    RenewAll,
}

/// Where the restore token of the source that is being opened belongs.
enum Renew {
    Profile(String),
    /// Into the current profile, once the user saves it.
    Unsaved,
}

type SharedNode = Arc<Mutex<Option<Result<Arc<Node>, String>>>>;

pub struct App {
    rt: tokio::runtime::Runtime,
    cfg: Config,
    node: SharedNode,
    /// The public part of our identity, which all of our codes start with.
    id: iroh::PublicKey,
    friends: Arc<Friends>,
    ask_friend: Option<AskFriend>,
    /// The question that has been brought into view.
    seen_question: Option<AskFriend>,
    /// Name of somebody new, and the one that is being changed.
    friend_input: String,
    friend_name: String,
    /// What became of short codes, and how many are still looked up.
    found: Arc<Mutex<Vec<Result<ShareCode, String>>>>,
    finding: usize,
    /// New codes that have not been copied yet.
    unsent: Vec<Token>,
    copied: Option<(Token, Instant)>,
    name: String,
    sources: Vec<Source>,
    /// The ones that are ticked.
    selected: Vec<SourceId>,
    audio_sources: Vec<String>,
    audio: AudioSelection,
    /// Other choices for single pictures, by their names.
    sounds: Vec<(String, AudioSelection)>,
    audio_input: String,
    profiles: Vec<Profile>,
    profile: Option<usize>,
    ask: Option<Ask>,
    name_input: String,
    renew: Option<Renew>,
    /// Restore token of a picture that differs from the one in the profile.
    new_source: Option<String>,
    /// Compared with `ShareStatus::opened`.
    seen_opened: u32,
    fps: u32,
    mbit: u32,
    /// Largest height we transmit, 0 for the original size.
    height: u32,
    /// Largest height we want to receive, 0 for the original size. Without a
    /// choice it is the size of the screen.
    watch_height: Option<u32>,
    /// The screen this window is on, in pixels.
    screen: Limit,
    share: Option<Arc<Share>>,
    share_error: Option<String>,
    /// Whether we want to see what our viewers see.
    preview: bool,
    /// Pictures that are part of the current frame, and what draws them.
    previewed: Vec<u8>,
    preview_renderers: Renderers,
    /// The only picture that the preview shows, if there is one with that number.
    preview_zoomed: Option<u8>,
    /// The latest request for control and when it was first shown.
    request: Option<(u32, Instant)>,
    /// Who wants to watch with a new device, and since when the question is shown.
    knock: Option<(iroh::EndpointId, Instant)>,
    title: String,
    grab: Grab,
    /// Since when we control another computer.
    control: Option<(Arc<Watch>, Instant)>,
    /// Address of the page for viewers without the app.
    page: net::Page,
    code_input: String,
    code_error: Option<String>,
    tiles: Vec<Tile>,
    /// The only host that is shown, and its only picture. If there is none with
    /// that number, all pictures of the host are shown.
    zoomed: Option<(usize, u8)>,
    menu: bool,
    fullscreen: bool,
    last_motion: Instant,
    awake: bool,
    position: Option<egui::Pos2>,
    requests: Arc<Mutex<Requests>>,
    update: Updater,
    /// Asks before an update ends the streams.
    ask_update: bool,
    next: Next,
    installed: platform::Installed,
    /// What came out of installing.
    install_result: Option<Result<(), String>>,
}

/// The program that takes over once this window is closed.
type Next = Arc<Mutex<Option<PathBuf>>>;

/// What this and later starts of the program have asked for.
struct Requests {
    closing: bool,
    /// From the command line, opened once the network is up.
    codes: Vec<Invite>,
}

/// Everything `App::new` needs besides the window.
struct Start {
    rt: tokio::runtime::Runtime,
    cfg: Config,
    secret: iroh::SecretKey,
    listener: Option<platform::Listener>,
    code: Option<Invite>,
    broken_link: bool,
    next: Next,
}

/// `broken_link`: the program was started with a link that contains no code.
pub fn run(code: Option<Invite>, broken_link: bool) -> eframe::Result {
    let mut cfg = Config::load();
    let (secret, _) = net::load_identity(&mut cfg);
    let rt = crate::runtime();
    let call = Call { code, token: std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty()) };
    let listener = match rt.block_on(instance::claim(&instance::name(&secret.public()), &call)) {
        Claim::Ours(listener) => Some(listener),
        Claim::Theirs => {
            println!("nativecast ist schon offen, das Fenster kommt nach vorne.");
            return Ok(());
        }
        Claim::Unclear => None,
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_app_id("nativecast")
        .with_icon(icon())
        .with_inner_size(HOME_SIZE)
        .with_min_inner_size([380.0, 320.0])
        // Lets automated tests open the window without stealing focus.
        .with_active(std::env::var_os("NATIVECAST_INACTIVE").is_none());
    if let Some(pos) = cfg.get("pos").and_then(parse_pos).filter(|p| platform::is_on_screen(p.x as i32, p.y as i32)) {
        viewport = viewport.with_position(pos);
    }
    let next = Next::default();
    let start = Start { rt, cfg, secret, listener, code, broken_link, next: next.clone() };
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let result = eframe::run_native("nativecast", options, Box::new(|cc| Ok(Box::new(App::new(cc, start)))));
    // Not before, since only one window can be open.
    if let Some(program) = next.lock().unwrap().take()
        && let Err(e) = update::start(&program)
    {
        eprintln!("{}: {e}", program.display());
    }
    result
}

fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("icon")
}

fn parse_pos(s: &str) -> Option<egui::Pos2> {
    let (x, y) = s.split_once(',')?;
    Some(egui::pos2(x.parse().ok()?, y.parse().ok()?))
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, start: Start) -> Self {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        cc.egui_ctx.all_styles_mut(|s| {
            s.spacing.item_spacing = Vec2::new(8.0, 8.0);
            s.spacing.button_padding = Vec2::new(12.0, 6.0);
            s.visuals.selection.bg_fill = ACCENT.gamma_multiply(0.6);
        });
        let mut app = Self::offline(start.rt, start.cfg, start.code);
        app.next = start.next;
        app.code_error = start.broken_link.then(|| "Der Link ist unvollständig".into());
        update::clean_up();
        platform::renew_registration();
        app.installed = platform::installed();
        let ctx = cc.egui_ctx.clone();
        app.update.watch(app.rt.handle(), move || ctx.request_repaint());
        if let Some(listener) = start.listener {
            let take = app.later_starts(cc.egui_ctx.clone(), platform::window_raiser(cc));
            app.rt.spawn(instance::serve(listener, take));
        }
        platform::set_parent_window(app.rt.handle(), cc);
        app.sources = platform::list_sources();
        app.selected = app.sources.iter().take(1).map(|s| s.id).collect();
        app.select_profile(app.cfg.get("last_profile").and_then(|name| profile::find(&app.profiles, name)));
        app.audio_sources = platform::list_audio_sources();
        let (node, ctx, name) = (app.node.clone(), cc.egui_ctx.clone(), app.name.clone());
        let (friends, page) = (app.friends.clone(), app.page.clone());
        app.rt.spawn(async move {
            let result = Node::start(start.secret, friends, name, page).await.map_err(|e| format!("{e:#}"));
            *node.lock().unwrap() = Some(result);
            ctx.request_repaint();
        });
        app
    }

    fn offline(rt: tokio::runtime::Runtime, mut cfg: Config, code: Option<Invite>) -> Self {
        let profiles = profile::load(&cfg);
        let (secret, friends) = net::load_identity(&mut cfg);
        Self {
            rt,
            node: Default::default(),
            id: secret.public(),
            friends: Friends::new(friends),
            ask_friend: None,
            seen_question: None,
            friend_input: String::new(),
            friend_name: String::new(),
            unsent: Vec::new(),
            found: Default::default(),
            finding: 0,
            copied: None,
            name: cfg.get("name").map(str::to_owned).unwrap_or_else(crate::default_name),
            sources: Vec::new(),
            selected: Vec::new(),
            audio_sources: Vec::new(),
            audio: AudioSelection::default(),
            sounds: Vec::new(),
            audio_input: String::new(),
            profiles,
            profile: None,
            ask: None,
            name_input: String::new(),
            renew: None,
            page: net::Page::load(&cfg),
            new_source: None,
            seen_opened: 0,
            fps: cfg.get_num("fps").unwrap_or(60).clamp(*FPS.start(), *FPS.end()),
            mbit: cfg.get_num("mbit").unwrap_or(15).clamp(*MBIT.start(), *MBIT.end()),
            height: check_height(cfg.get_num("height").unwrap_or(0)),
            watch_height: cfg.get_num("watch_height").map(check_height),
            screen: Limit::NONE,
            update: Updater::new(cfg.get("update_check") != Some("false")),
            ask_update: false,
            next: Next::default(),
            installed: platform::Installed::This,
            install_result: None,
            preview: cfg.get_num("preview") == Some(1),
            previewed: Vec::new(),
            preview_renderers: Default::default(),
            preview_zoomed: None,
            cfg,
            share: None,
            share_error: None,
            request: None,
            knock: None,
            title: TITLE.into(),
            grab: Grab::default(),
            control: None,
            code_input: String::new(),
            code_error: None,
            tiles: Vec::new(),
            zoomed: None,
            menu: false,
            fullscreen: false,
            last_motion: Instant::now(),
            awake: false,
            position: None,
            requests: Arc::new(Mutex::new(Requests { closing: false, codes: code.into_iter().collect() })),
        }
    }

    /// Takes the calls of later starts. This must not wait for the next frame,
    /// because a hidden window may not get one.
    fn later_starts(&self, ctx: egui::Context, raise: Option<platform::Raiser>) -> impl Fn(Call) -> bool + use<> {
        let requests = self.requests.clone();
        move |call| {
            // Also keeps the window from going away while it is raised.
            let mut requests = requests.lock().unwrap();
            if requests.closing {
                return false;
            }
            requests.codes.extend(call.code);
            match &raise {
                Some(raise) => raise(call.token.as_deref()),
                None => {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
            }
            ctx.request_repaint();
            true
        }
    }

    fn node(&self) -> Option<Arc<Node>> {
        self.node.lock().unwrap().as_ref()?.as_ref().ok().cloned()
    }

    /// What is chosen, in the order of the list.
    fn chosen(&self) -> Vec<&Source> {
        self.sources.iter().filter(|s| self.selected.contains(&s.id)).collect()
    }

    fn chosen_ids(&self) -> Vec<SourceId> {
        self.chosen().iter().map(|s| s.id).collect()
    }

    /// The names of what friends get to see. The first one is special, because
    /// that is all that some of them get.
    fn picture_names(&self) -> Vec<String> {
        let pictures = self.share.as_ref().map(|s| s.status().pictures).unwrap_or_default();
        if pictures.is_empty() {
            return self.chosen().into_iter().map(short_label).collect();
        }
        pictures.into_iter().map(|p| p.name).collect()
    }

    fn start_share(&mut self, ctx: &egui::Context) {
        let (Some(node), sources) = (self.node(), self.chosen_ids()) else { return };
        if sources.is_empty() {
            return;
        }
        let used = self.profile.map(|i| &self.profiles[i]);
        let new = self.new_source.take();
        self.renew = used.filter(|_| !cfg!(windows)).map(|p| match new {
            Some(_) => Renew::Unsaved,
            None => Renew::Profile(p.name.clone()),
        });
        let remember = used.map(|p| new.or_else(|| p.sources.first().cloned()).unwrap_or_default());
        let cfg = ShareConfig { sources, settings: self.settings(), remember };
        self.seen_opened = 0;
        self.share_error = None;
        let ctx = ctx.clone();
        let share = Share::start(self.rt.handle(), cfg, move || ctx.request_repaint());
        share.remote.attend();
        node.set_share(Some(share.clone()));
        self.share = Some(share);
    }

    fn settings(&self) -> Settings {
        let limit = Limit::from_height(self.height);
        Settings {
            fps: self.fps,
            bitrate: self.mbit * 1_000_000,
            limit,
            audio: self.audio.clone(),
            sounds: self.sounds.clone(),
        }
    }

    fn watch_limit(&self) -> Limit {
        self.watch_height.map_or(self.screen, Limit::from_height)
    }

    fn stop_share(&mut self) {
        match self.node() {
            Some(node) => node.set_share(None),
            None => self.share.iter().for_each(|s| s.stop()),
        }
        self.share = None;
    }

    /// Linux: lets the user pick other pictures for the running stream.
    fn change_pictures(&mut self, share: &Share) {
        // Only a profile has a place for the restore token.
        self.renew = self.profile.map(|_| Renew::Unsaved);
        share.change_sources(share.sources(), self.profile.map(|_| String::new()));
    }

    /// Short codes have to be looked up first.
    fn open_code(&mut self, ctx: &egui::Context, code: Invite) {
        let Some(node) = self.node() else { return };
        if let Invite::Full(code) = code {
            return self.start_watch(ctx, code);
        }
        self.code_error = None;
        self.finding += 1;
        let (found, ctx) = (self.found.clone(), ctx.clone());
        self.rt.spawn(async move {
            let result = node.find(&code).await.map_err(|e| e.to_string());
            found.lock().unwrap().push(result);
            ctx.request_repaint();
        });
    }

    fn start_watch(&mut self, ctx: &egui::Context, code: ShareCode) {
        let Some(node) = self.node() else { return };
        if code.id == self.id {
            self.code_error = Some("Das ist dein eigener Code".into());
            return;
        }
        // A new code replaces the old one from the same friend.
        let known = self.tiles.iter().position(|t| t.watch.code.id == code.id);
        if known.is_some_and(|i| self.tiles[i].watch.code == code) {
            return;
        }
        if self.tiles.is_empty() && !self.fullscreen {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(1120.0, 630.0)));
        }
        let repaint = ctx.clone();
        let watch = Watch::start(self.rt.handle(), node, code, move || {
            // An immediate request would draw every picture twice.
            repaint.request_repaint_after(Duration::from_nanos(1))
        });
        watch.set_limit(self.watch_limit());
        match known {
            Some(i) => {
                std::mem::replace(&mut self.tiles[i].watch, watch).stop();
                self.tiles[i].remembered = false;
            }
            None => self.tiles.push(Tile::new(watch)),
        }
        self.code_input.clear();
        self.code_error = None;
        self.menu = false;
    }

    fn recent(&self) -> Vec<(ShareCode, String)> {
        (0..RECENT)
            .filter_map(|i| {
                let (code, name) = self.cfg.get(&format!("recent{i}"))?.split_once(' ')?;
                Some((code.parse().ok()?, name.to_owned()))
            })
            .collect()
    }

    fn remember(&mut self, code: ShareCode, name: String) {
        let mut list = self.recent();
        list.retain(|(c, _)| c.id != code.id);
        list.insert(0, (code, name));
        for (i, (code, name)) in list.into_iter().take(RECENT).enumerate() {
            self.cfg.set(&format!("recent{i}"), format!("{code} {name}"));
        }
    }

    fn home(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(4.0);
            self.version_rows(ui);
            if self.cfg.get("install") != Some("no") && self.can_install().is_some() {
                card(ui, "Als App installieren", |ui| self.install_rows(ui));
            }
            match self.node.lock().unwrap().as_ref() {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak("Netzwerk startet…");
                    });
                }
                Some(Err(e)) => {
                    ui.colored_label(BAD, e);
                }
                Some(Ok(_)) => {}
            }
            card(ui, "Streamen", |ui| match self.share.clone() {
                Some(share) => self.sharing(ui, &share),
                None => self.share_setup(ui),
            });
            card(ui, "Freunde", |ui| self.friends_card(ui));
            card(ui, "Zuschauen", |ui| self.join(ui));
            card(ui, "Dein Name", |ui| {
                let edit = egui::TextEdit::singleline(&mut self.name).char_limit(30).desired_width(f32::INFINITY);
                if ui.add(edit).lost_focus() {
                    self.cfg.set("name", &self.name);
                    if let Some(n) = self.node() {
                        *n.name.lock().unwrap() = self.name.clone();
                    }
                }
            });
            card(ui, "Eigene Webseite und Relay", |ui| {
                ui.weak(
                    "Damit gibt es für jeden Freund auch einen Link für den Browser. Finden Zuschauer keinen \
                     direkten Weg zu dir, läuft der Stream über dein Relay statt über ein langsames öffentliches.",
                );
                let edit = egui::TextEdit::singleline(&mut self.page.url)
                    .hint_text("https://cast.example.com")
                    .char_limit(200)
                    .desired_width(f32::INFINITY);
                let mut done = ui.add(edit).lost_focus();
                let edit = egui::TextEdit::singleline(&mut self.page.key)
                    .hint_text("Schlüssel des Relays, falls es einen hat")
                    .password(true)
                    .char_limit(200)
                    .desired_width(f32::INFINITY);
                done |= ui.add(edit).lost_focus();
                if done {
                    self.page = net::Page { url: self.page.url.trim().into(), key: self.page.key.trim().into() };
                    self.page.save(&mut self.cfg);
                    if let Some(Ok(n)) = &*self.node.lock().unwrap() {
                        n.set_page(self.page.clone());
                    }
                }
            });
            card(ui, "Programm", |ui| {
                let mut auto = self.update.is_auto();
                let checkbox = ui.checkbox(&mut auto, "Automatisch nach Updates suchen");
                if checkbox.on_hover_text("Fragt beim Start und alle 12 Stunden bei GitHub nach").changed() {
                    self.update.set_auto(auto);
                    self.cfg.set("update_check", auto);
                }
                self.program_rows(ui);
            });
        });
    }

    /// Whether a restart would end a stream.
    fn is_busy(&self) -> bool {
        self.share.is_some() || !self.tiles.is_empty()
    }

    fn version_rows(&mut self, ui: &mut egui::Ui) {
        let state = self.update.state();
        let (mut check, mut install) = (false, false);
        ui.horizontal(|ui| {
            let current = if state == State::Current { ", aktuell" } else { "" };
            ui.weak(format!("Version {}{current}", Version::current()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match &state {
                State::Unknown | State::Current | State::Failed(_) => {
                    check = ui.small_button("Nach Updates suchen").clicked();
                }
                State::Checking => {
                    ui.weak("Suche nach Updates…");
                    ui.spinner();
                }
                State::Available(new) => {
                    let text = RichText::new(format!("Auf {} aktualisieren", new.version)).color(Color32::WHITE);
                    install = ui.add(egui::Button::new(text).fill(ACCENT)).clicked();
                    ui.hyperlink_to("Was ist neu?", new.page());
                }
                State::Loading(new, part) => {
                    ui.weak(format!("Version {} wird geladen, {:.0} %", new.version, part * 100.0));
                    ui.spinner();
                }
                State::Ready(_) => {
                    ui.weak("Startet neu…");
                }
            });
        });
        if let State::Failed(e) = &state {
            ui.colored_label(BAD, e);
            ui.hyperlink_to("Von Hand herunterladen", update::PAGE);
        }
        if self.ask_update && matches!(state, State::Available(_)) {
            ui.label(
                "Dein Stream und alles, was du gerade anschaust, endet dabei. Danach öffnet sich nativecast wieder.",
            );
            ui.horizontal(|ui| {
                if ui.button("Trotzdem aktualisieren").clicked() {
                    self.ask_update = false;
                    self.start_update(ui.ctx());
                }
                if ui.button("Später").clicked() {
                    self.ask_update = false;
                }
            });
        }
        if check {
            let ctx = ui.ctx().clone();
            self.update.check(self.rt.handle(), move || ctx.request_repaint());
        }
        if install && self.is_busy() {
            self.ask_update = true;
        } else if install {
            self.start_update(ui.ctx());
        }
    }

    fn start_update(&self, ctx: &egui::Context) {
        let repaint = ctx.clone();
        self.update.install(self.rt.handle(), move || repaint.request_repaint());
    }

    /// Closes this window and opens the one of another copy.
    fn hand_over(&self, ctx: &egui::Context, program: PathBuf) {
        *self.next.lock().unwrap() = Some(program);
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    /// Why it makes sense to install this copy, if it does.
    fn can_install(&self) -> Option<String> {
        match self.installed {
            #[cfg(windows)]
            platform::Installed::No => Some(
                "Dann findest du nativecast im Startmenü und über die Windows-Suche. Administratorrechte sind nicht nötig."
                    .into(),
            ),
            #[cfg(target_os = "linux")]
            platform::Installed::No => Some(
                "Dann findest du nativecast im Startmenü, und Links zu Streams öffnen sich hier. Das Programm bleibt, wo es liegt."
                    .into(),
            ),
            #[cfg(windows)]
            platform::Installed::Other(version) if version < Version::current() => {
                Some(format!("Installiert ist noch Version {version}. Diese hier ist neuer."))
            }
            _ => None,
        }
    }

    fn install_rows(&mut self, ui: &mut egui::Ui) {
        let Some(reason) = self.can_install() else { return };
        ui.label(reason);
        ui.horizontal(|ui| {
            let button = egui::Button::new(RichText::new("Installieren").color(Color32::WHITE)).fill(ACCENT);
            if ui.add(button).clicked() {
                self.install(ui.ctx());
            }
            if self.cfg.get("install") != Some("no") && ui.button("Nein danke").clicked() {
                self.cfg.set("install", "no");
            }
        });
        self.install_error(ui);
    }

    fn install_error(&self, ui: &mut egui::Ui) {
        if let Some(Err(e)) = &self.install_result {
            ui.colored_label(BAD, e);
        }
    }

    #[cfg_attr(not(windows), allow(unused_variables))]
    fn install(&mut self, ctx: &egui::Context) {
        match platform::install() {
            Ok(program) => {
                self.installed = platform::installed();
                self.install_result = Some(Ok(()));
                // On Linux it has not moved.
                #[cfg(windows)]
                if !self.is_busy() {
                    self.hand_over(ctx, program);
                }
            }
            Err(e) => self.install_result = Some(Err(format!("Installieren: {e:#}"))),
        }
    }

    #[cfg(windows)]
    fn program_rows(&mut self, ui: &mut egui::Ui) {
        if self.install_result == Some(Ok(())) {
            ui.colored_label(GOOD, "Installiert. Ab dem nächsten Mal startest du nativecast über das Startmenü.");
        } else if matches!(self.installed, platform::Installed::This) {
            ui.weak("Entfernen lässt sich nativecast in den Windows-Einstellungen unter „Installierte Apps“.");
        } else if self.cfg.get("install") == Some("no") {
            self.install_rows(ui);
        }
    }

    #[cfg(target_os = "linux")]
    fn program_rows(&mut self, ui: &mut egui::Ui) {
        use platform::Installed;
        match self.installed {
            Installed::This => {
                if self.install_result == Some(Ok(())) {
                    ui.colored_label(GOOD, "Installiert. Du findest nativecast jetzt im Startmenü.");
                }
                if ui.button("Aus dem Startmenü entfernen").clicked() {
                    self.install_result = platform::uninstall(true).err().map(|e| Err(format!("Entfernen: {e:#}")));
                    self.installed = platform::installed();
                    // Whoever removes it does not want to be asked again.
                    self.cfg.set("install", "no");
                }
                self.install_error(ui);
            }
            Installed::Other => {
                ui.weak("Das Startmenü startet ein nativecast an einem anderen Ort.");
                if ui.button("Stattdessen dieses starten").clicked() {
                    self.install(ui.ctx());
                }
                self.install_error(ui);
            }
            Installed::No if self.cfg.get("install") == Some("no") => self.install_rows(ui),
            Installed::No | Installed::Foreign => {}
        }
    }

    /// Everybody who has a code, and what they may do with it.
    fn friends_card(&mut self, ui: &mut egui::Ui) {
        let before = self.friends.list();
        let mut list = before.clone();
        self.seen_question = self.seen_question.filter(|_| self.ask_friend.is_some());
        if list.is_empty() {
            ui.label(
                "Leg für jeden, der bei dir zuschauen soll, einen Eintrag an. Er bekommt dann seinen eigenen Code.",
            );
        }
        let viewers = self.share.as_ref().map(|s| s.viewers()).unwrap_or_default();
        let pictures = self.picture_names();
        for old in &before {
            let watching = viewers.iter().any(|v| v.token == old.token);
            if let Some(f) = list.iter_mut().find(|f| f.token == old.token) {
                self.friend_rows(ui, f, watching, &pictures);
            }
            let about = [AskFriend::Rename, AskFriend::Renew, AskFriend::Remove].map(|ask| Some(ask(old.token)));
            if about.contains(&self.ask_friend) {
                self.friend_question(ui, &mut list);
            }
            ui.separator();
        }
        ui.horizontal(|ui| {
            let name = friends::check_name(&list, &self.friend_input, None);
            if name_field(ui, &mut self.friend_input, "Name des Freundes", "Hinzufügen", name.is_ok())
                && let Ok(name) = name
            {
                self.friend_input.clear();
                let new = Friend::new(name);
                self.unsent.push(new.token);
                list.push(new);
            }
        });
        if let Err(e) = friends::check_name(&list, &self.friend_input, None)
            && !self.friend_input.is_empty()
        {
            ui.colored_label(WARN, e);
        }
        ui.horizontal(|ui| {
            // One is enough, everybody can have it.
            if !list.iter().any(|f| f.temporary) {
                let hint = "Für mehrere Leute auf einmal, zum Beispiel in einem Call. \
                            Er gilt, bis du nativecast beendest oder den Eintrag entfernst.";
                if ui.button("Code bis zum Neustart kopieren").on_hover_text(hint).clicked() {
                    let new = Friend::temporary(&list);
                    ui.ctx().copy_text(ShortCode::new(&new.token).to_string());
                    ui.ctx().request_repaint_after(Duration::from_secs(2));
                    self.copied = Some((new.token, Instant::now()));
                    list.push(new);
                }
            }
            if self.ask_friend != Some(AskFriend::RenewAll)
                && before.len() > 1
                && ui.button("Alle Codes erneuern…").clicked()
            {
                self.ask_friend = Some(AskFriend::RenewAll);
            }
        });
        if self.ask_friend == Some(AskFriend::RenewAll) {
            self.friend_question(ui, &mut list);
        }
        if list != before {
            self.friends.set(list);
            self.friends_changed();
        }
    }

    fn friends_changed(&mut self) {
        friends::save(&mut self.cfg, &self.friends.list());
        if let Some(node) = self.node() {
            node.recheck();
        }
    }

    fn friend_rows(&mut self, ui: &mut egui::Ui, f: &mut Friend, watching: bool, pictures: &[String]) {
        let code = ShortCode::new(&f.token);
        let unsent = self.unsent.contains(&f.token);
        let mut copy = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(shorten(&f.name, 22)).strong());
            if watching {
                ui.colored_label(GOOD, "schaut zu");
            } else if unsent {
                ui.colored_label(WARN, "neuer Code");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("Mehr", |ui| {
                    if let Some(link) = web::link(&self.page.url, &code)
                        && ui.button("Link für den Browser kopieren").clicked()
                    {
                        copy = Some(link);
                    }
                    let button = ui.button("Link für die App kopieren");
                    if button.on_hover_text("Öffnet nativecast, wenn es installiert ist").clicked() {
                        copy = Some(web::app_link(&code));
                    }
                    let button = ui.button("Langen Code kopieren");
                    let hint = "Für Freunde mit Version 0.6 oder älter. Beide Codes gelten gleich lange.";
                    if button.on_hover_text(hint).clicked() {
                        copy = Some(ShareCode { id: self.id, token: f.token }.to_string());
                    }
                    if ui.button("Neuer Code…").clicked() {
                        self.ask_friend = Some(AskFriend::Renew(f.token));
                    }
                    if ui.button("Umbenennen…").clicked() {
                        self.ask_friend = Some(AskFriend::Rename(f.token));
                        self.friend_name = f.name.clone();
                    }
                    if ui.button("Entfernen…").clicked() {
                        self.ask_friend = Some(AskFriend::Remove(f.token));
                    }
                });
                let copied =
                    |&(token, at): &(Token, Instant)| token == f.token && at.elapsed() < Duration::from_secs(2);
                let text = if self.copied.as_ref().is_some_and(copied) { "Kopiert" } else { "Code kopieren" };
                let button = match unsent {
                    true => egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(ACCENT),
                    false => egui::Button::new(text),
                };
                if ui.add(button).clicked() {
                    copy = Some(code.to_string());
                }
            });
        });
        if let Some(text) = copy {
            ui.ctx().copy_text(text);
            self.unsent.retain(|t| *t != f.token);
            self.copied = Some((f.token, Instant::now()));
            ui.ctx().request_repaint_after(Duration::from_secs(2));
        }
        ui.horizontal(|ui| {
            ui.checkbox(&mut f.watch, "Darf zuschauen");
            ui.add_enabled_ui(f.watch, |ui| {
                ui.label("Steuern:");
                let combo = egui::ComboBox::from_id_salt(("control", f.token)).selected_text(f.control.label());
                combo.show_ui(ui, |ui| {
                    for policy in Policy::ALL {
                        ui.selectable_value(&mut f.control, policy, policy.label());
                    }
                });
            });
        });
        if f.watch {
            ui.horizontal(|ui| {
                ui.checkbox(&mut f.ask, "Bei neuen Geräten fragen").on_hover_text(
                    "Wer den Code zum ersten Mal auf einem Gerät benutzt, darf erst nach deiner Zusage zuschauen.",
                );
                if !f.devices.is_empty() {
                    let count = f.devices.len();
                    let text =
                        if count == 1 { "1 Gerät vergessen".into() } else { format!("{count} Geräte vergessen") };
                    if ui.small_button(text).on_hover_text("Beim nächsten Mal wirst du wieder gefragt.").clicked() {
                        f.devices.clear();
                    }
                }
            });
        }
        if f.watch && (pictures.len() > 1 || f.first_only) {
            ui.horizontal(|ui| {
                ui.label("Sieht:");
                let first = pictures.first().map_or("das erste Bild".into(), |name| shorten(name, 30));
                let text = |first_only| if first_only { format!("nur {first}") } else { "alle Bilder".into() };
                let combo = egui::ComboBox::from_id_salt(("pictures", f.token)).selected_text(text(f.first_only));
                combo.show_ui(ui, |ui| {
                    for first_only in [false, true] {
                        ui.selectable_value(&mut f.first_only, first_only, text(first_only));
                    }
                });
            });
        }
        if f.watch && f.control == Policy::Accept {
            let text = "Kann sofort deinen PC bedienen, ohne dass du zustimmst: Maus, Tastatur und kopierten Text.";
            ui.colored_label(WARN, text);
        }
        if f.temporary {
            ui.weak("Für alle, denen du ihn schickst. Er gilt, bis du nativecast beendest.");
        }
    }

    /// Asks before something changes that is hard to take back.
    fn friend_question(&mut self, ui: &mut egui::Ui, list: &mut Vec<Friend>) {
        let Some(ask) = self.ask_friend else { return };
        let area = ui.scope(|ui| self.friend_question_rows(ui, list, ask)).response;
        // It may begin right at the edge of the window.
        if self.seen_question != Some(ask) {
            self.seen_question = Some(ask);
            area.scroll_to_me(None);
        }
    }

    fn friend_question_rows(&mut self, ui: &mut egui::Ui, list: &mut Vec<Friend>, ask: AskFriend) {
        let name = |token| list.iter().find(|f| f.token == token).map(|f| shorten(&f.name, 30)).unwrap_or_default();
        let (text, button) = match ask {
            AskFriend::Rename(token) => {
                let name = friends::check_name(list, &self.friend_name, Some(token));
                ui.horizontal(|ui| {
                    if name_field(ui, &mut self.friend_name, "Neuer Name", "Speichern", name.is_ok())
                        && let (Ok(name), Some(f)) = (&name, list.iter_mut().find(|f| f.token == token))
                    {
                        f.name.clone_from(name);
                        self.ask_friend = None;
                    }
                    if ui.button("Abbrechen").clicked() {
                        self.ask_friend = None;
                    }
                });
                if let Err(e) = name
                    && !self.friend_name.is_empty()
                {
                    ui.colored_label(WARN, e);
                }
                return;
            }
            AskFriend::Renew(token) => {
                (format!("Neuer Code für {}? Der alte gilt dann sofort nicht mehr.", name(token)), "Erneuern")
            }
            AskFriend::Remove(token) => {
                (format!("{} entfernen? Der Code gilt dann sofort nicht mehr.", name(token)), "Entfernen")
            }
            AskFriend::RenewAll => (
                "Alle Codes erneuern? Die alten gelten dann sofort nicht mehr, und jeder braucht seinen neuen von dir."
                    .into(),
                "Alle erneuern",
            ),
        };
        ui.label(text);
        ui.horizontal(|ui| {
            if ui.button(button).clicked() {
                self.ask_friend = None;
                if let AskFriend::Remove(token) = ask {
                    list.retain(|f| f.token != token);
                }
                for f in list.iter_mut().filter(|f| [AskFriend::RenewAll, AskFriend::Renew(f.token)].contains(&ask)) {
                    f.renew();
                    self.unsent.push(f.token);
                }
            }
            if ui.button("Abbrechen").clicked() {
                self.ask_friend = None;
            }
        });
    }

    /// Applies a profile, or keeps the current settings without one.
    fn select_profile(&mut self, index: Option<usize>) {
        let other_picture = self.new_source.take().is_some() || index != self.profile;
        self.profile = index;
        self.ask = None;
        let used = index.map(|i| self.profiles[i].clone());
        self.cfg.set("last_profile", used.as_ref().map_or("", |p| &p.name));
        let Some(p) = used else {
            self.renew = None;
            return;
        };
        (self.audio, self.sounds) = (p.audio, p.sounds);
        (self.fps, self.mbit, self.height) = (p.fps, p.mbit, p.height);
        if let Some(share) = self.share.as_ref().filter(|_| !cfg!(windows))
            && other_picture
            && let Some(token) = p.sources.first()
        {
            share.change_sources(share.sources(), Some(token.clone()));
            self.renew = Some(Renew::Profile(p.name.clone()));
        }
        if cfg!(windows) && !p.sources.is_empty() {
            // Without a match nothing is selected, rather than something wrong.
            self.selected = self.find_ids(&p.sources);
        }
    }

    /// The sources of a profile that are available, in the order of the list.
    fn find_ids(&self, keys: &[String]) -> Vec<SourceId> {
        let found: Vec<_> = keys.iter().filter_map(|key| platform::find_source(&self.sources, key)).collect();
        let all = self.sources.iter().enumerate();
        all.filter(|(i, _)| found.contains(i)).map(|(_, s)| s.id).collect()
    }

    /// The current settings under a name.
    fn as_profile(&self, name: String) -> Profile {
        let saved = self.profile.map(|i| self.profiles[i].sources.clone()).unwrap_or_default();
        let sources = match &self.new_source {
            Some(token) => profile::token_sources(token.clone()),
            // A window that only changed its title is still the same, and a monitor
            // that is switched off should be there again next time.
            None if !cfg!(windows) || self.find_ids(&saved) == self.chosen_ids() => saved,
            None => self.chosen().iter().map(|s| s.key.clone()).collect(),
        };
        Profile {
            name,
            sources,
            audio: self.audio.clone(),
            sounds: self.sounds.clone(),
            fps: self.fps,
            mbit: self.mbit,
            height: self.height,
        }
    }

    fn profile_changed(&self) -> bool {
        self.profile.is_some_and(|i| self.as_profile(self.profiles[i].name.clone()) != self.profiles[i])
    }

    fn save_profile(&mut self) {
        if let Some(i) = self.profile {
            self.profiles[i] = self.as_profile(self.profiles[i].name.clone());
            self.new_source = None;
            profile::save(&mut self.cfg, &self.profiles);
        }
    }

    /// The portal hands out a new token for every source it opens.
    fn renew_source(&mut self) {
        let Some(status) = self.share.as_ref().map(|s| s.status()) else { return };
        if status.opened != self.seen_opened {
            self.seen_opened = status.opened;
            let token = status.restore_token.unwrap_or_default();
            match self.renew.take() {
                Some(Renew::Profile(name)) => {
                    profile::set_token(&mut self.cfg, &name, token);
                    self.profiles = profile::load(&self.cfg);
                }
                Some(Renew::Unsaved) => self.new_source = Some(token),
                None => {}
            }
        } else if status.ready && !status.picking {
            // Cancelled or failed.
            self.renew = None;
        }
    }

    fn profile_row(&mut self, ui: &mut egui::Ui, width: f32) {
        let mut selected = self.profile;
        let label = |p: &Profile| shorten(&p.name, 30);
        let mut text = self.profile.map_or("Kein Profil".into(), |i| label(&self.profiles[i]));
        let changed = self.profile_changed();
        if changed {
            text += " (geändert)";
        }
        ui.horizontal(|ui| {
            let combo = egui::ComboBox::from_id_salt("profile").width(width - 90.0).selected_text(text);
            combo.show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, None, "Kein Profil");
                for (i, p) in self.profiles.iter().enumerate() {
                    ui.selectable_value(&mut selected, Some(i), label(p));
                }
            });
            let used = self.profile.is_some();
            ui.menu_button("Profil", |ui| {
                if ui.button("Neues Profil…").clicked() {
                    self.ask = Some(Ask::NewName);
                    self.name_input.clear();
                }
                if ui.add_enabled(used, egui::Button::new("Umbenennen…")).clicked() {
                    self.ask = Some(Ask::Rename);
                    self.name_input = self.profile.map(|i| self.profiles[i].name.clone()).unwrap_or_default();
                }
                if ui.add_enabled(used, egui::Button::new("Löschen…")).clicked() {
                    self.ask = Some(Ask::Delete);
                }
            });
        });
        if selected != self.profile {
            self.select_profile(selected);
        }
    }

    fn profile_question(&mut self, ui: &mut egui::Ui, ask: Ask) {
        let mut done = false;
        if ask == Ask::Delete {
            let Some(i) = self.profile else { return self.ask = None };
            ui.horizontal(|ui| {
                ui.label(format!("„{}“ löschen?", shorten(&self.profiles[i].name, 24)));
                if ui.button("Löschen").clicked() {
                    self.profiles.remove(i);
                    profile::save(&mut self.cfg, &self.profiles);
                    self.select_profile(None);
                }
                done = ui.button("Abbrechen").clicked();
            });
        } else {
            let current = self.profile.filter(|_| ask == Ask::Rename);
            let name = profile::check_name(&self.profiles, &self.name_input, current);
            ui.horizontal(|ui| {
                if name_field(ui, &mut self.name_input, "Name des Profils", "Speichern", name.is_ok())
                    && let Ok(name) = &name
                {
                    match current {
                        Some(i) => {
                            if let Some(Renew::Profile(pending)) = &mut self.renew
                                && *pending == self.profiles[i].name
                            {
                                pending.clone_from(name);
                            }
                            self.profiles[i].name.clone_from(name);
                        }
                        None => {
                            let mut new = self.as_profile(name.clone());
                            if !cfg!(windows) {
                                // A token belongs to one profile, because it works only once.
                                new.sources = profile::token_sources(self.new_source.take().unwrap_or_default());
                            }
                            self.profiles.push(new);
                            self.profile = Some(self.profiles.len() - 1);
                        }
                    }
                    profile::save(&mut self.cfg, &self.profiles);
                    self.cfg.set("last_profile", name);
                    done = true;
                }
                done |= ui.button("Abbrechen").clicked();
            });
            if let Err(e) = name
                && !self.name_input.is_empty()
            {
                ui.colored_label(WARN, e);
            }
        }
        if done {
            self.ask = None;
        }
    }

    fn source_row(&mut self, ui: &mut egui::Ui, width: f32) {
        if let Some(share) = self.share.clone().filter(|_| !cfg!(windows)) {
            ui.horizontal(|ui| {
                if share.status().picking {
                    ui.spinner();
                    ui.label("Auswahl im Systemdialog…");
                    if ui.button("Abbrechen").clicked() {
                        share.cancel_change();
                    }
                } else if ui.button("Anderes Bild wählen").on_hover_text(SEVERAL_HINT).clicked() {
                    self.change_pictures(&share);
                }
            });
            return;
        }
        if !cfg!(windows) {
            let new = self.new_source.as_ref().map(|token| !token.is_empty());
            let remembered = self.profile.filter(|&i| new.unwrap_or(!self.profiles[i].sources.is_empty()));
            ui.horizontal(|ui| match (remembered, self.profile) {
                (Some(i), _) => {
                    ui.label("Wie beim letzten Mal");
                    let button =
                        ui.button("Neu wählen").on_hover_text("Beim nächsten Start fragt der Systemdialog wieder");
                    if button.clicked() {
                        self.new_source = None;
                        self.profiles[i].sources.clear();
                        profile::save(&mut self.cfg, &self.profiles);
                    }
                }
                (None, Some(_)) => {
                    ui.label("Auswahl im Systemdialog, wird im Profil gemerkt").on_hover_text(SEVERAL_HINT);
                }
                _ => {
                    ui.label("Auswahl im Systemdialog").on_hover_text(SEVERAL_HINT);
                }
            });
            return;
        }
        let text = match &self.chosen()[..] {
            [] => "Bitte wählen".to_owned(),
            [source] => source.label.clone(),
            several => several.iter().map(|s| short_label(s)).collect::<Vec<_>>().join(" + "),
        };
        if stay_open_menu(ui, width, &text, |ui| self.source_menu(ui)).clicked() {
            self.sources = platform::list_sources();
            // Windows that are closed by now.
            self.selected = self.chosen_ids();
        }
    }

    /// Several of these can be ticked, viewers then see them side by side.
    fn source_menu(&mut self, ui: &mut egui::Ui) {
        ui.weak("Hak alles an, was deine Freunde sehen sollen:");
        let count = self.chosen().len();
        egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
            let (monitors, windows): (Vec<_>, Vec<_>) =
                self.sources.iter().partition(|s| s.key.starts_with("monitor:"));
            for (title, list) in [("Monitore", monitors), ("Fenster", windows)] {
                if list.is_empty() {
                    continue;
                }
                ui.add_space(4.0);
                ui.label(RichText::new(title).strong());
                for source in list {
                    let mut on = self.selected.contains(&source.id);
                    let blocked = match on {
                        true if count == 1 && self.share.is_some() => {
                            Some("Etwas muss zu sehen sein. Hak erst etwas anderes an.")
                        }
                        false if count >= MAX_PICTURES => Some("Mehr geht nicht gleichzeitig."),
                        _ => None,
                    };
                    let checkbox = egui::Checkbox::new(&mut on, shorten(&source.label, 40));
                    let mut response = ui.add_enabled(blocked.is_none(), checkbox);
                    if let Some(reason) = blocked {
                        response = response.on_disabled_hover_text(reason);
                    }
                    if response.changed() {
                        self.selected.retain(|id| *id != source.id);
                        self.selected.extend(on.then_some(source.id));
                    }
                }
            }
        });
    }

    fn audio_row(&mut self, ui: &mut egui::Ui, width: f32) {
        let text = self.audio.summary();
        let mut audio = std::mem::take(&mut self.audio);
        if stay_open_menu(ui, width, &text, |ui| self.audio_menu(ui, &mut audio, false)).clicked() {
            self.audio_sources = platform::list_audio_sources();
        }
        self.audio = audio;
    }

    fn transmitted(&mut self, ui: &mut egui::Ui, pictures: &[PictureStatus]) {
        for p in pictures {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(shorten(&p.name, 40)).strong());
                match (&p.error, &p.format) {
                    (Some(e), _) => ui.colored_label(BAD, e),
                    (None, Some((w, h, _))) if p.watched => {
                        ui.colored_label(GOOD, format!("live, {w}×{h}, {:.0} fps, {:.1} Mbit/s", p.fps, p.mbps))
                    }
                    _ if p.watched => ui.weak("startet…"),
                    _ => ui.weak("sieht gerade niemand"),
                };
            });
            // Otherwise it is the same for all of them.
            if self.audio.mode == Mode::Auto {
                // In a line of its own, because the one above has no space left for it.
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    self.picture_sound(ui, p);
                });
            }
        }
    }

    /// The sound of one of the pictures that are shared, and a menu to change it.
    fn picture_sound(&mut self, ui: &mut egui::Ui, picture: &PictureStatus) {
        let Some(natural) = &picture.natural else { return };
        let place = self.sounds.iter().position(|(name, _)| *name == picture.name);
        let mut chosen = place.map(|i| self.sounds[i].1.clone()).unwrap_or_default();
        let automatic = chosen.mode == Mode::Auto;
        let text = match natural {
            _ if !automatic => chosen.summary(),
            PictureSound::System => "Ganzes System".into(),
            PictureSound::Program(Some(p)) if p.is_chat() => "Kein Ton (Discord)".into(),
            PictureSound::Program(Some(_)) => "Ton des Programms".into(),
            PictureSound::Program(None) => "Kein Ton: Programm wählen".into(),
        };
        let before = chosen.clone();
        ui.push_id(picture.number, |ui| {
            if stay_open_menu(ui, 220.0, &text, |ui| self.audio_menu(ui, &mut chosen, true)).clicked() {
                self.audio_sources = platform::list_audio_sources();
            }
        });
        if chosen != before {
            self.sounds.retain(|(name, _)| *name != picture.name);
            if chosen.mode != Mode::Auto {
                self.sounds.push((picture.name.clone(), chosen));
                let extra = self.sounds.len().saturating_sub(profile::MAX_SOUNDS);
                self.sounds.drain(..extra);
            }
        }
    }

    /// What is transmitted, and one list of sources that fits to it.
    /// `single` is for one of several pictures.
    fn audio_menu(&mut self, ui: &mut egui::Ui, audio: &mut AudioSelection, single: bool) {
        ui.horizontal_wrapped(|ui| {
            for (mode, name) in [
                (Mode::Auto, "Automatisch"),
                (Mode::System, "Ganzes System"),
                (Mode::Only, "Nur Auswahl"),
                (Mode::Off, "Kein Ton"),
            ] {
                ui.selectable_value(&mut audio.mode, mode, name);
            }
        });
        let hint = match audio.mode {
            Mode::Auto if single => {
                ui.weak("Ein Fenster überträgt den Ton seines Programms, ein Monitor das ganze System.");
                return;
            }
            Mode::Auto => {
                "Fenster übertragen den Ton ihres Programms, Monitore das ganze System, außer was hier angehakt ist:"
            }
            Mode::System => "Alles wird übertragen, außer was hier angehakt ist:",
            Mode::Only => "Nur was hier angehakt ist, wird übertragen:",
            Mode::Off => return,
        };
        ui.checkbox(&mut audio.own, "Auch nativecast selbst übertragen").on_hover_text(
            "Der Ton der Streams, die du gerade anschaust. Wem du zuschaust, der hört sich dann selbst.",
        );
        ui.separator();
        ui.weak(hint);

        // Chosen entries stay visible when they are not running.
        let mut entries = self.audio_sources.clone();
        let missing = audio.list().iter().filter(|e| !audio_select::contains(&self.audio_sources, e));
        entries.extend(missing.cloned());
        if !audio_select::contains(&entries, CHAT) {
            entries.push(CHAT.into());
        }
        let (mut devices, mut apps): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| audio_select::is_device(e));
        for list in [&mut devices, &mut apps] {
            list.sort_by_key(|e| e.to_lowercase());
        }

        egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
            for (title, list) in [("Programme", apps), ("Kanäle und Ausgabegeräte", devices)] {
                if list.is_empty() {
                    continue;
                }
                ui.add_space(4.0);
                ui.label(RichText::new(title).strong());
                for entry in list {
                    let mut on = audio_select::contains(audio.list(), &entry);
                    let mut text = RichText::new(shorten(audio_select::label(&entry), 40));
                    let running = audio_select::contains(&self.audio_sources, &entry);
                    if !running {
                        text = text.weak();
                    }
                    let mut response = ui.checkbox(&mut on, text);
                    if !running {
                        response = response.on_hover_text("Spielt gerade keinen Ton");
                    }
                    if response.changed() {
                        audio.set(&entry, on);
                    }
                }
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.audio_input)
                .hint_text("Anderes Programm")
                .char_limit(80)
                .desired_width(ui.available_width() - 180.0);
            let entered = ui.add(edit).lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if ui.button("Dazu").clicked() || entered {
                audio.set(&std::mem::take(&mut self.audio_input), true);
            }
            if ui.button("Neu laden").clicked() {
                self.audio_sources = platform::list_audio_sources();
            }
        });
        if audio.mode == Mode::Only && audio.include.iter().any(|e| audio_select::is_device(e)) {
            ui.colored_label(WARN, "Kanäle und Geräte enthalten alles, was dort läuft, auch Discord oder nativecast. Mischungen wie „OpenXLR Stream“ enthalten schon andere Kanäle. Beides gewählt klingt doppelt.");
        }
    }

    /// All settings. They can also be changed while streaming.
    fn settings_rows(&mut self, ui: &mut egui::Ui) {
        // Otherwise an open menu closes whenever a line above comes or goes.
        let fixed = egui::UiBuilder::new().scope_id(egui::Id::unique("settings"));
        ui.scope_builder(fixed, |ui| self.settings_grid(ui));
    }

    fn settings_grid(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width() - 90.0;
        egui::Grid::new("setup").num_columns(2).min_col_width(70.0).show(ui, |ui| {
            ui.label("Profil");
            self.profile_row(ui, width);
            ui.end_row();
            if let Some(ask) = self.ask {
                ui.label("");
                ui.vertical(|ui| self.profile_question(ui, ask));
                ui.end_row();
            }

            ui.label("Bild");
            self.source_row(ui, width);
            ui.end_row();

            ui.label("Ton");
            self.audio_row(ui, width);
            ui.end_row();

            ui.label("Auflösung");
            let before = self.height;
            let combo = egui::ComboBox::from_id_salt("height").width(width).selected_text(height_label(self.height));
            let response = combo.show_ui(ui, |ui| {
                for height in std::iter::once(0).chain(HEIGHTS) {
                    ui.selectable_value(&mut self.height, height, height_label(height));
                }
            });
            response.response.on_hover_text(
                "Mehr wird nie übertragen. Brauchen alle Zuschauer weniger, wird automatisch weniger übertragen.",
            );
            if self.height != before && self.profile.is_none() {
                self.cfg.set("height", self.height);
            }
            ui.end_row();

            ui.label("Bilder/s");
            ui.horizontal(|ui| {
                let before = self.fps;
                ui.add(egui::DragValue::new(&mut self.fps).range(FPS).speed(0.5))
                    .on_hover_text("Ziehen oder anklicken und eintippen, 5 bis 240");
                for fps in [30, 60, 120, 144] {
                    ui.selectable_value(&mut self.fps, fps, fps.to_string());
                }
                if self.fps != before && self.profile.is_none() {
                    self.cfg.set("fps", self.fps);
                }
            });
            ui.end_row();

            ui.label("Qualität");
            let slider = egui::Slider::new(&mut self.mbit, MBIT).suffix(" Mbit/s").logarithmic(true);
            if ui.add(slider).changed() && self.profile.is_none() {
                self.cfg.set("mbit", self.mbit);
            }
            ui.end_row();

            // Below the settings, so that nothing moves away under the pointer.
            if self.ask.is_none() && self.profile_changed() {
                ui.label("");
                ui.horizontal(|ui| {
                    let save = egui::Button::new(RichText::new("Profil speichern").color(Color32::WHITE)).fill(ACCENT);
                    if ui.add(save).clicked() {
                        self.save_profile();
                    }
                    if ui.button("Verwerfen").on_hover_text("Zurück zum gespeicherten Profil").clicked() {
                        self.select_profile(self.profile);
                    }
                });
                ui.end_row();
            }
        });
        let need = match self.picture_names().len() as u32 {
            0 | 1 => "Upload-Bedarf: Qualität × Zuschauer.".to_owned(),
            n => format!("Upload-Bedarf: {} Mbit/s je Zuschauer ({n} Bilder × {}).", n * self.mbit, self.mbit),
        };
        ui.weak(need + " Bei Engpässen wird automatisch reduziert.");
        if self.audio.own && self.audio.mode != Mode::Off && !self.tiles.is_empty() {
            ui.colored_label(
                WARN,
                "Du überträgst auch den Ton von nativecast: Wem du gerade zuschaust, der hört sich selbst.",
            );
        }
        if self.selected.is_empty() && self.profile.is_some() {
            ui.colored_label(WARN, "Das Bild dieses Profils ist gerade nicht verfügbar. Bitte wähle ein anderes.");
        }
    }

    fn share_setup(&mut self, ui: &mut egui::Ui) {
        self.settings_rows(ui);
        if let Some(e) = &self.share_error {
            ui.colored_label(BAD, e);
        }
        let ready = self.node().is_some() && !self.chosen().is_empty();
        let button = egui::Button::new(RichText::new("Stream starten").strong().color(Color32::WHITE)).fill(ACCENT);
        let clicked =
            ui.vertical_centered_justified(|ui| ui.add_enabled(ready, button.min_size(Vec2::new(0.0, 34.0))).clicked());
        if clicked.inner {
            self.start_share(&ui.ctx().clone());
        }
        self.nobody_hint(ui);
    }

    fn nobody_hint(&self, ui: &mut egui::Ui) {
        if !self.friends.list().iter().any(|f| f.watch) {
            ui.colored_label(WARN, "Noch darf niemand zuschauen. Leg unten bei „Freunde“ jemanden an.");
        }
    }

    fn sharing(&mut self, ui: &mut egui::Ui, share: &Arc<Share>) {
        let status = share.status();
        if share.is_closed() {
            self.share_error = status.error;
            self.share = None;
            return;
        }
        if !status.ready {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Warte auf die Auswahl im Systemdialog…");
            });
            if ui.button("Abbrechen").clicked() {
                self.stop_share();
            }
            return;
        }
        ui.horizontal(|ui| {
            if ui.button("Stream beenden").clicked() {
                self.stop_share();
            }
            let text = if self.preview { "Vorschau ausblenden" } else { "Vorschau zeigen" };
            if ui.button(text).on_hover_text("Zeigt dir, was deine Freunde sehen").clicked() {
                self.preview = !self.preview;
                self.cfg.set("preview", self.preview as u8);
                if !self.preview {
                    share.close_previews();
                }
            }
        });
        self.nobody_hint(ui);
        ui.label("Du überträgst:");
        self.transmitted(ui, &status.pictures);
        if self.preview && self.share.is_some() {
            self.previews(ui, share, &status.pictures);
        }
        // It is the same for all of them.
        if let Some((_, _, encoder)) = status.pictures.iter().find_map(|p| p.format.as_ref()) {
            ui.weak(encoder);
        }
        if let Some(e) = &status.audio_error {
            ui.colored_label(WARN, format!("Ton: {e}"));
        }
        if let Some(e) = share.remote.error() {
            ui.colored_label(WARN, format!("Steuerung: {e}"));
        }
        for v in share.viewers() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&v.name).strong());
                ui.label(path_label(v.relay, v.rtt_ms));
            });
        }
        if self.share.is_none() {
            return;
        }
        ui.separator();
        self.settings_rows(ui);
        if let Some(e) = &status.source_error {
            ui.colored_label(WARN, format!("Bild nicht gewechselt: {e}"));
        }
        share.set_settings(self.settings());
        // Linux has only one entry, there `change_pictures` asks the portal.
        let sources = self.chosen_ids();
        if !sources.is_empty() && sources != share.sources() {
            share.change_sources(sources, None);
        }
    }

    /// The pictures of our own stream, side by side.
    fn previews(&mut self, ui: &mut egui::Ui, share: &Share, pictures: &[PictureStatus]) {
        let several = pictures.len() > 1;
        let zoomed = self.preview_zoomed.filter(|z| pictures.iter().any(|p| p.number == *z));
        let pictures: Vec<_> = pictures.iter().filter(|p| zoomed.is_none_or(|z| z == p.number)).collect();
        // The place stays the same, whatever shape the pictures have.
        let (columns, rows) = if pictures.len() > 1 { (2, pictures.len().div_ceil(2)) } else { (1, 1) };
        let width = ui.available_width();
        let height = width / columns as f32 * WIDE.y / WIDE.x * rows as f32;
        let (area, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        // Whoever scrolls away does not need them.
        if !ui.is_rect_visible(area) {
            return;
        }
        let frames: Vec<_> = pictures.iter().map(|p| share.preview(p.number)).collect();
        let size = |f: &Option<Arc<Frame>>| f.as_ref().map_or(WIDE, |f| Vec2::new(f.width as f32, f.height as f32));
        let sizes: Vec<_> = frames.iter().map(size).collect();
        ui.painter().rect_filled(area, 4.0, Color32::BLACK);
        for (((cell, p), frame), size) in arrange(area, &sizes).into_iter().zip(&pictures).zip(&frames).zip(&sizes) {
            let place = match frame {
                Some(frame) => {
                    let scale = (cell.width() / size.x).min(cell.height() / size.y);
                    let place = Rect::from_center_size(cell.center(), *size * scale);
                    paint_picture(ui, place, frame, self.preview_renderers.get(p.number));
                    place
                }
                None => {
                    paint_text(ui, cell, if p.error.is_some() { "Kein Bild" } else { "Warte auf Bild…" });
                    cell
                }
            };
            if several {
                paint_name(ui, place, &p.name);
                let response = ui.interact(cell, ui.scope_id().with(("preview", p.number)), Sense::click());
                let hint = if zoomed.is_some() { "Klicken zeigt wieder alle" } else { "Klicken vergrößert" };
                if response.on_hover_text(hint).clicked() {
                    self.preview_zoomed = if zoomed.is_some() { None } else { Some(p.number) };
                }
            }
            self.previewed.push(p.number);
        }
        // It ends if nobody looks at it, and this window is only drawn when needed.
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }

    fn join(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut open = None;
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.code_input)
                .hint_text("Code einfügen")
                .desired_width(ui.available_width() - 110.0);
            let entered = ui.add(edit).lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let ready = self.node().is_some() && !self.code_input.trim().is_empty();
            if ui.add_enabled(ready, egui::Button::new("Verbinden")).clicked() || (entered && ready) {
                match self.code_input.parse::<Invite>() {
                    Ok(code) => open = Some(code),
                    Err(e) => self.code_error = Some(format!("{e:#}")),
                }
            }
        });
        if let Some(e) = &self.code_error {
            ui.colored_label(BAD, e);
        } else if self.finding > 0 {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Suche den Streamer…");
            });
        }
        ui.horizontal(|ui| {
            ui.label("Auflösung");
            let auto = match self.screen {
                Limit::NONE => "Automatisch".to_owned(),
                Limit(w, h) => format!("Automatisch (Bildschirm: {w}×{h})"),
            };
            let label = |h: Option<u32>| h.map_or(auto.clone(), height_label);
            let before = self.watch_height;
            let combo = egui::ComboBox::from_id_salt("watch_height").width(ui.available_width() - 10.0);
            let response = combo.selected_text(label(before)).show_ui(ui, |ui| {
                for height in [None, Some(0)].into_iter().chain(HEIGHTS.map(Some)) {
                    ui.selectable_value(&mut self.watch_height, height, label(height));
                }
            });
            response.response.on_hover_text(
                "Mehr brauchst du nicht. Der Host richtet sich nach dem Zuschauer, der am meisten braucht.",
            );
            if self.watch_height != before {
                self.cfg.set("watch_height", self.watch_height.map_or("auto".into(), |h| h.to_string()));
            }
        });
        let recent = self.recent();
        if !recent.is_empty() {
            ui.weak("Zuletzt:");
            ui.horizontal_wrapped(|ui| {
                for (code, name) in recent {
                    if ui.add_enabled(self.node().is_some(), egui::Button::new(name)).clicked() {
                        open = Some(Invite::Full(code));
                    }
                }
            });
        }
        if let Some(code) = open {
            self.open_code(&ctx, code);
        }
    }

    fn videos(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let mut area = ui.max_rect();
        ui.painter().rect_filled(area, 0.0, Color32::BLACK);
        let pictures: Vec<_> = self.tiles.iter().map(|t| t.watch.pictures()).collect();
        for (tile, pictures) in self.tiles.iter_mut().zip(&pictures) {
            tile.renderers.keep(&pictures.iter().map(|p| p.number).collect::<Vec<_>>(), frame.gl());
        }
        // Without a connection the picture may still come back.
        if let ([only], Some((_, number))) = (&pictures[..], self.zoomed)
            && !only.is_empty()
            && only.iter().all(|p| p.number != number)
        {
            self.zoomed = None;
        }
        let controlled = self.controlled();
        // The bar must not cover the picture then, so it gets its own place.
        let bar = Rect::from_min_max(egui::pos2(area.left(), area.bottom() - BAR_HEIGHT), area.max);
        if controlled.is_some() && !self.fullscreen {
            area.max.y -= BAR_HEIGHT;
        }
        let shown: Vec<usize> = match controlled.or(self.zoomed.map(|(i, _)| i)) {
            Some(i) => vec![i],
            None => (0..self.tiles.len()).collect(),
        };

        let moved = |e: &egui::Event| matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. });
        if ui.input(|i| i.events.iter().any(moved) || i.pointer.any_down()) {
            self.last_motion = Instant::now();
        }
        let idle = self.last_motion.elapsed();
        let controls = match controlled {
            Some(_) => !self.fullscreen,
            None => idle < Duration::from_millis(2500) || self.menu,
        };
        if controls {
            ui.ctx().request_repaint_after(Duration::from_millis(2600).saturating_sub(idle));
        } else if self.fullscreen && controlled.is_none() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        }

        let mut close = None;
        let mut visible = Vec::new();
        let zoomed = self.zoomed;
        for (rect, &i) in arrange(area, &vec![WIDE; shown.len()]).into_iter().zip(&shown) {
            let all = &pictures[i];
            let only = zoomed.filter(|z| z.0 == i && all.iter().any(|p| p.number == z.1)).map(|z| z.1);
            let is_shown = |p: &&Arc<Picture>| only.is_none_or(|number| number == p.number);
            let seen: Vec<Seen> = all.iter().filter(is_shown).map(|p| (p.clone(), p.frame())).collect();
            let size = |(_, frame): &Seen| frame.as_ref().map_or(WIDE, |f| Vec2::new(f.width as f32, f.height as f32));
            let sizes: Vec<_> = seen.iter().map(size).collect();
            let mut places = Vec::new();
            for ((cell, (picture, frame)), size) in arrange(rect, &sizes).into_iter().zip(&seen).zip(&sizes) {
                if controlled.is_none() {
                    self.picture_clicks(ui, cell, i, picture.number);
                }
                visible.push((i, picture.number));
                let Some(frame) = frame else {
                    paint_text(ui, cell, "Warte auf Bild…");
                    continue;
                };
                let scale = (cell.width() / size.x).min(cell.height() / size.y);
                let place = Rect::from_center_size(cell.center(), *size * scale);
                paint_picture(ui, place, frame, self.tiles[i].renderers.get(picture.number));
                if controls && all.len() > 1 {
                    paint_name(ui, place, &picture.name());
                }
                places.push((picture.number, place));
            }
            if seen.is_empty() {
                self.picture_clicks(ui, rect, i, 0);
                paint_text(
                    ui,
                    rect,
                    &match self.tiles[i].watch.status() {
                        WatchStatus::Connecting => "Verbinde…".to_owned(),
                        WatchStatus::Asking => "Der Host wird gefragt, ob du zuschauen darfst…".to_owned(),
                        WatchStatus::Playing => "Warte auf Bild…".to_owned(),
                        WatchStatus::Waiting(reason) => format!("{reason}\nVersuche es weiter…"),
                        WatchStatus::Failed(reason) => reason,
                    },
                );
            }
            if controlled.is_some() {
                self.grab.pictures = places;
            }
            let bar = if controlled.is_some() { bar } else { rect.with_min_y(rect.bottom() - BAR_HEIGHT) };
            if controls && self.tile_controls(ui, bar, i, &seen) {
                close = Some(i);
            }
            let notice = match self.tiles[i].watch.remote.phase() {
                Phase::Asking => Some("Warte, bis der Host die Steuerung erlaubt…"),
                Phase::Off(Some(reason)) if controls => Some(reason.text()),
                Phase::Active if self.control.as_ref().is_some_and(|c| c.1.elapsed() < Duration::from_secs(5)) => {
                    Some("Du steuerst diesen PC. Strg+Alt+X beendet das.")
                }
                _ => None,
            };
            if let Some(notice) = notice {
                paint_notice(ui, rect, notice);
            }
        }
        for (i, (tile, pictures)) in self.tiles.iter().zip(&pictures).enumerate() {
            pictures.iter().for_each(|p| tile.watch.set_wanted(p, visible.contains(&(i, p.number))));
        }
        if let Some(i) = close {
            self.close_tile(ui.ctx(), frame, i);
        }
    }

    /// One click enlarges a picture or shows all of them again.
    fn picture_clicks(&mut self, ui: &egui::Ui, cell: Rect, tile: usize, number: u8) {
        let response = ui.interact(cell, ui.scope_id().with(("picture", tile, number)), Sense::click());
        if response.double_clicked() {
            self.set_fullscreen(ui.ctx(), !self.fullscreen);
        } else if response.clicked() && (self.tiles.len() > 1 || self.tiles[tile].watch.pictures().len() > 1) {
            self.zoomed = if self.zoomed.is_some() { None } else { Some((tile, number)) };
        }
    }

    /// Overlay bar of one host. Returns true if it should be closed.
    fn tile_controls(&mut self, ui: &mut egui::Ui, bar: Rect, index: usize, seen: &[Seen]) -> bool {
        let mut close = false;
        let mut toggle_fullscreen = false;
        ui.painter().rect_filled(bar, 0.0, Color32::from_black_alpha(170));
        let mut bar_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bar.shrink2(Vec2::new(10.0, 8.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let watch = self.tiles[index].watch.clone();
        if bar_ui.button("Menü").clicked() {
            self.menu = !self.menu;
        }
        let mut volume = watch.volume() * 100.0;
        let pictures = watch.pictures();
        let sounds = watch.sounds();
        // The bar begins below the first picture, and this would seem to belong to it.
        if sounds.is_empty() {
            bar_ui.label(if pictures.len() > 1 { "Ton aller Bilder" } else { "Ton" });
        } else {
            let heard: Vec<_> = sounds.iter().filter(|s| watch.hears(s)).collect();
            let text = match &heard[..] {
                [] => "Ton: stumm".into(),
                [only] => format!("Ton: {}", shorten(&only.name, 20)),
                several => format!("Ton: {} Bilder", several.len()),
            };
            stay_open_menu(&mut bar_ui, 170.0, &text, |ui| sound_menu(ui, &watch, &sounds));
        }
        bar_ui.spacing_mut().slider_width = 90.0;
        let slider = bar_ui.add(egui::Slider::new(&mut volume, 0.0..=150.0).show_value(false));
        if slider.changed() {
            watch.set_volume(volume / 100.0);
        }
        if pictures.len() > 1 && sounds.is_empty() {
            slider.on_hover_text("Der Host überträgt nur einen Ton, für alle seine Bilder zusammen.");
        }
        if pictures.len() > 1 {
            let name = |p: &Picture, max| shorten(&p.name(), max);
            let zoomed = self.zoomed.filter(|(tile, _)| *tile == index);
            let only = zoomed.and_then(|(_, number)| pictures.iter().find(|p| p.number == number));
            bar_ui.menu_button(only.map_or("Alle Bilder".into(), |p| name(p, 20)), |ui| {
                if ui.selectable_label(only.is_none(), "Alle Bilder").clicked() {
                    // Other hosts stay hidden.
                    self.zoomed = self.zoomed.filter(|_| self.tiles.len() > 1).map(|_| (index, 0));
                }
                for p in &pictures {
                    let current = only.is_some_and(|o| o.number == p.number);
                    if ui.selectable_label(current, name(p, 40)).clicked() {
                        self.zoomed = Some((index, p.number));
                    }
                }
            });
        }
        let s = watch.stats();
        let arrived: Vec<_> = seen.iter().filter_map(|(p, frame)| Some((p, frame.as_ref()?))).collect();
        let describe = |(p, f): &(&Arc<Picture>, &Arc<Frame>)| format!("{}×{}  {:.0} fps", f.width, f.height, p.fps());
        if !arrived.is_empty() && bar_ui.available_width() > NUMBERS_WIDTH {
            let text = match &arrived[..] {
                [only] => describe(only),
                several => format!("{} Bilder", several.len()),
            };
            let mut details = format!("Puffer {} ms", s.delay_ms);
            for picture in &arrived {
                let p = picture.0;
                let name = if pictures.len() > 1 { shorten(&p.name(), 30) } else { "Bild".into() };
                details += &format!("\n{name}: {}, {} ausgelassen", describe(picture), p.skipped());
            }
            bar_ui.label(format!("{text}  {:.1} Mbit/s", s.mbps)).on_hover_text(details);
            bar_ui.label(path_label(s.relay, s.rtt_ms));
        }
        bar_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            close = ui.button("Trennen").clicked();
            toggle_fullscreen = ui.button("Vollbild").on_hover_text("F11 oder Doppelklick").clicked();
            match watch.remote.phase() {
                Phase::Off(_) => {
                    let ready = watch.status() == WatchStatus::Playing;
                    let ask = ui.add_enabled(ready, egui::Button::new("Steuern")).on_hover_text(
                        "Bittet den Host um Maus und Tastatur. Kopierter Text wird dabei in beide Richtungen abgeglichen.",
                    );
                    if ask.clicked() {
                        self.tiles.iter().for_each(|t| t.watch.remote.stop());
                        watch.remote.ask();
                    }
                }
                Phase::Asking => {
                    if ui.button("Anfrage abbrechen").clicked() {
                        watch.remote.stop();
                    }
                }
                Phase::Active => {
                    let button = egui::Button::new(RichText::new("Steuerung beenden").color(Color32::WHITE)).fill(ACCENT);
                    if ui.add(button).on_hover_text("Strg+Alt+X").clicked() {
                        watch.remote.stop();
                    }
                }
            }
        });
        if toggle_fullscreen {
            self.set_fullscreen(ui.ctx(), !self.fullscreen);
        }
        close
    }

    fn close_tile(&mut self, ctx: &egui::Context, frame: &eframe::Frame, index: usize) {
        let mut tile = self.tiles.remove(index);
        tile.watch.stop();
        tile.renderers.keep(&[], frame.gl());
        self.zoomed = None;
        if self.tiles.is_empty() {
            self.menu = false;
            self.set_fullscreen(ctx, false);
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(HOME_SIZE));
        }
    }

    /// The stream whose computer we control.
    fn controlled(&self) -> Option<usize> {
        self.tiles.iter().position(|t| t.watch.remote.phase() == Phase::Active)
    }

    /// Asks the host about new devices that want to watch.
    fn visitor_banner(&mut self, ui: &mut egui::Ui) {
        let Some(share) = self.share.clone() else { return };
        // One at a time, so that no button moves to where another one was.
        let asking = share.door.asking();
        let Some(visitor) = asking.first() else {
            self.knock = None;
            return;
        };
        let name = visitor.name();
        let name = if name.is_empty() { "Unbekannt".into() } else { shorten(&name, 40) };
        if self.knock.is_none_or(|(seen, _)| seen != visitor.id) {
            self.knock = Some((visitor.id, Instant::now()));
            self.announce(ui.ctx(), &name);
        }
        let left = self.knock.map_or(THINK, |(_, since)| THINK.saturating_sub(since.elapsed()));
        if !left.is_zero() {
            // egui may come back a little early, so this asks again each time.
            ui.ctx().request_repaint_after(left.max(Duration::from_millis(20)));
        }
        let frame = egui::Frame::new().fill(Color32::from_rgb(24, 44, 84)).inner_margin(10.0);
        egui::Panel::top("visitors").frame(frame).show(ui, |ui| {
            let how = if visitor.browser { " im Browser" } else { "" };
            ui.label(RichText::new(format!("{name} möchte{how} zuschauen")).strong());
            ui.label(if visitor.browser {
                "Browser erkennt nativecast nicht wieder, deshalb wirst du jedes Mal gefragt."
            } else {
                "Mit einem Gerät, das hier neu ist."
            });
            ui.add_enabled_ui(left.is_zero(), |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Einmal").on_hover_text("Bis du den Stream beendest").clicked() {
                        share.door.answer(visitor, true);
                    }
                    if !visitor.browser
                        && !visitor.guest.is_temporary()
                        && ui.button("Immer").on_hover_text("Dieses Gerät fragt dann nie mehr").clicked()
                    {
                        self.always_admit(visitor);
                        share.door.answer(visitor, true);
                    }
                    let refuse = ui.button("Ablehnen");
                    if refuse.on_hover_text("Fragt in diesem Stream nicht noch einmal").clicked() {
                        share.door.answer(visitor, false);
                    }
                    if asking.len() > 1 {
                        ui.weak(format!("und {} weitere", asking.len() - 1));
                    }
                });
            });
        });
    }

    fn always_admit(&mut self, visitor: &Visitor) {
        door::remember(&self.friends, visitor);
        self.friends_changed();
    }

    /// Tells the host that somebody is waiting, who may be busy with a game.
    fn announce(&self, ctx: &egui::Context, name: &str) {
        ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(UserAttentionType::Critical));
        // What egui remembers about a hidden window may be out of date.
        let hidden = ctx.input(|i| i.viewport().visible() == Some(false));
        if !cfg!(test) && (hidden || ctx.input(|i| i.viewport().focused) != Some(true)) {
            let title = format!("{name} möchte zuschauen");
            platform::notify(self.rt.handle(), title, "Antworte im Fenster von nativecast.");
        }
    }

    /// Asks the host about viewers who want control, and shows who has it.
    fn control_banner(&mut self, ui: &mut egui::Ui) {
        let share = self.share.clone();
        let active = share.as_ref().and_then(|s| s.remote.active());
        let title = active.as_ref().map_or(TITLE.to_owned(), |name| format!("{name} steuert deinen PC – {TITLE}"));
        // Also visible in the taskbar while the window is behind others.
        if title != self.title {
            ui.ctx().send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        let Some(share) = share else { return };
        let asking = share.remote.asking();
        if asking.is_empty() && active.is_none() {
            return;
        }
        if let Some((id, _)) = asking.last()
            && self.request.is_none_or(|(seen, _)| seen != *id)
        {
            self.request = Some((*id, Instant::now()));
            ui.ctx().send_viewport_cmd(ViewportCommand::RequestUserAttention(UserAttentionType::Critical));
            ui.ctx().request_repaint_after(THINK);
        }
        let considered = self.request.is_none_or(|(_, since)| since.elapsed() >= THINK);
        let frame = egui::Frame::new().fill(Color32::from_rgb(70, 50, 10)).inner_margin(10.0);
        egui::Panel::top("control").frame(frame).show(ui, |ui| {
            if let Some(name) = active {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("{name} steuert deinen PC")).strong());
                    if ui.add(egui::Button::new(RichText::new("Beenden").color(Color32::WHITE)).fill(BAD)).clicked() {
                        share.remote.end();
                    }
                });
            }
            for (id, name) in asking {
                ui.label(RichText::new(format!("{name} möchte deinen PC steuern")).strong());
                ui.label("Das gilt für Maus, Tastatur und kopierten Text. Du kannst es jederzeit beenden.");
                ui.add_enabled_ui(considered, |ui| {
                    ui.horizontal(|ui| {
                        for (text, accept) in [("Erlauben", true), ("Ablehnen", false)] {
                            if ui.button(text).clicked() {
                                share.remote.answer(id, accept);
                            }
                        }
                    });
                });
            }
        });
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(on));
    }
}

impl eframe::App for App {
    /// Runs before egui sees the input.
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let watch = self.controlled().map(|i| self.tiles[i].watch.clone());
        let before = self.control.as_ref().map(|(watch, _)| Arc::as_ptr(watch));
        if watch.as_ref().map(Arc::as_ptr) != before {
            // The other side starts from the beginning, too.
            self.grab = Grab::default();
            self.control = watch.clone().map(|watch| (watch, Instant::now()));
            ctx.request_repaint_after(Duration::from_secs(5));
        }
        let Some(watch) = watch else { return };
        let remote = &watch.remote;
        let focused = ctx.memory(|m| m.focused());
        let typing = focused.is_some();
        let mut clicked = false;
        // Our own menus may lie on top of the picture.
        let covered = |pos| ctx.layer_id_at(pos).is_some_and(|l| l.order != egui::Order::Background);
        let stop = self.grab.take(input, typing, &covered, &mut |i| {
            clicked |= matches!(i, crate::remote::Input::Button(_, true));
            remote.send(i)
        });
        // egui does not learn about a click on the picture.
        if clicked {
            egui::Popup::close_all(ctx);
            if let Some(id) = focused {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
        }
        if stop {
            remote.stop();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.node().is_some() {
            let codes = std::mem::take(&mut self.requests.lock().unwrap().codes);
            codes.into_iter().for_each(|code| self.open_code(&ctx, code));
            let found = std::mem::take(&mut *self.found.lock().unwrap());
            for result in found {
                self.finding = self.finding.saturating_sub(1);
                match result {
                    Ok(code) => self.start_watch(&ctx, code),
                    Err(e) => self.code_error = Some(e),
                }
            }
        }
        if let State::Ready(program) = self.update.state() {
            self.hand_over(&ctx, program);
        }
        let mut remember = Vec::new();
        for t in &mut self.tiles {
            if !t.remembered && t.watch.status() == WatchStatus::Playing {
                t.remembered = true;
                let name = t.watch.host_name.lock().unwrap().clone();
                remember.push((t.watch.code, if name.is_empty() { "Unbenannt".into() } else { name }));
            }
        }
        for (code, name) in remember {
            self.remember(code, name);
        }
        if !self.fullscreen {
            self.position = ctx.input(|i| i.viewport().outer_rect).map(|r| r.min).or(self.position);
        }
        self.renew_source();
        self.screen = screen_size(&ctx).unwrap_or(self.screen);
        let limit = self.watch_limit();
        self.tiles.iter().for_each(|t| t.watch.set_limit(limit));
        let busy = self.is_busy();
        if busy != self.awake {
            self.awake = busy;
            platform::keep_awake(self.rt.handle(), busy);
        }

        // Those of the last frame, before this one is drawn.
        self.preview_renderers.keep(&std::mem::take(&mut self.previewed), frame.gl());
        self.control_banner(ui);
        self.visitor_banner(ui);
        if self.tiles.is_empty() {
            egui::CentralPanel::default().show(ui, |ui| self.home(ui));
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::F11)) {
            self.set_fullscreen(&ctx, !self.fullscreen);
        }
        if self.fullscreen && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.set_fullscreen(&ctx, false);
        }
        if self.menu {
            egui::Panel::left("menu").exact_size(420.0).show(ui, |ui| self.home(ui));
        }
        egui::CentralPanel::no_frame().show(ui, |ui| self.videos(ui, frame));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.requests.lock().unwrap().closing = true;
        if let Some(p) = self.position {
            self.cfg.set("pos", format!("{},{}", p.x.round(), p.y.round()));
        }
        for t in &self.tiles {
            t.watch.stop();
        }
        if let Some(node) = self.node() {
            net::close(&self.rt, &node);
        }
    }
}

/// Splits an area into one cell for each picture of the given shape, as large as
/// possible. Monitors usually stand side by side, so that wins if it costs little.
fn arrange(area: Rect, pictures: &[Vec2]) -> Vec<Rect> {
    let count = pictures.len();
    let cell = |columns: usize| area.size() / Vec2::new(columns as f32, count.div_ceil(columns) as f32);
    let covered = |columns: usize| {
        let cell = cell(columns);
        let size = |p: &Vec2| *p * (cell.x / p.x).min(cell.y / p.y);
        pictures.iter().map(size).map(|s| s.x * s.y).sum::<f32>()
    };
    let most = (1..=count).map(covered).fold(0.0, f32::max);
    let Some(columns) = (1..=count).rev().find(|c| covered(*c) >= most * 0.75) else { return Vec::new() };
    let cell = cell(columns);
    let place = |i: usize| {
        let (row, column) = (i / columns, i % columns);
        // The last row may not be full.
        let empty = columns - (count - row * columns).min(columns);
        area.min + Vec2::new((column as f32 + empty as f32 / 2.0) * cell.x, row as f32 * cell.y)
    };
    (0..count).map(|i| Rect::from_min_size(place(i), cell)).collect()
}

fn paint_picture(ui: &egui::Ui, rect: Rect, frame: &Arc<Frame>, renderer: Arc<Mutex<VideoRenderer>>) {
    let frame = frame.clone();
    let callback = egui_glow::CallbackFn::new(move |_, painter| {
        renderer.lock().unwrap().paint(painter.gl(), &frame);
    });
    ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(callback) });
}

fn paint_text(ui: &egui::Ui, rect: Rect, text: &str) {
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, egui::FontId::proportional(18.0), Color32::GRAY);
}

/// Tells which one of several pictures this is.
fn paint_name(ui: &egui::Ui, picture: Rect, name: &str) {
    let font = egui::FontId::proportional(14.0);
    let galley = ui.painter().layout_no_wrap(shorten(name, 40), font, Color32::WHITE);
    let place = Rect::from_min_size(picture.min + Vec2::new(16.0, 12.0), galley.size());
    ui.painter().rect_filled(place.expand2(Vec2::new(8.0, 4.0)), 4.0, Color32::from_black_alpha(170));
    ui.painter().galley(place.min, galley, Color32::WHITE);
}

fn paint_notice(ui: &egui::Ui, rect: Rect, text: &str) {
    let font = egui::FontId::proportional(16.0);
    let galley = ui.painter().layout(text.to_owned(), font, Color32::WHITE, rect.width() - 40.0);
    let place = Align2::CENTER_TOP.anchor_size(rect.center_top() + Vec2::new(0.0, 16.0), galley.size());
    ui.painter().rect_filled(place.expand(8.0), 6.0, Color32::from_black_alpha(190));
    ui.painter().galley(place.min, galley, Color32::WHITE);
}

/// Which sounds of a host are heard, and how loud. Whatever has all of them takes the
/// place of the others.
fn sound_menu(ui: &mut egui::Ui, watch: &Watch, sounds: &[Arc<Sound>]) {
    let whole = sounds.iter().any(|s| s.whole && watch.hears(s));
    for sound in sounds {
        ui.horizontal(|ui| {
            let hears = watch.hears(sound);
            let mut on = hears;
            let response = ui.checkbox(&mut on, shorten(&sound.name, 30));
            if whole && !hears {
                response.clone().on_hover_text("Ist im Ton des Monitors schon enthalten. Ein Klick schaltet um.");
            }
            if response.changed() {
                watch.set_heard(sound, on);
            }
            if hears {
                let mut volume = sound.volume() * 100.0;
                if ui.add(egui::Slider::new(&mut volume, 0.0..=150.0).show_value(false)).changed() {
                    sound.set_volume(volume / 100.0);
                }
            }
        });
    }
}

/// Looks like a combo box, but stays open until there is a click somewhere else.
/// Returns the button.
fn stay_open_menu(ui: &mut egui::Ui, width: f32, text: &str, content: impl FnOnce(&mut egui::Ui)) -> egui::Response {
    let stay_open = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let text = egui::Button::new(text).truncate().right_text(" ").min_size(Vec2::new(width, 0.0));
    let menu = |ui: &mut egui::Ui| {
        ui.set_width(width);
        content(ui)
    };
    let button = ui.scope(|ui| {
        ui.set_max_width(width);
        MenuButton::from_button(text).config(stay_open).ui(ui, menu).0
    });
    // The same arrow as in the profile list, which no font contains.
    let center = button.inner.rect.right_center() - Vec2::new(16.0, 0.0);
    let arrow = [Vec2::new(-5.0, -3.0), Vec2::new(5.0, -3.0), Vec2::new(0.0, 3.0)].map(|v| center + v);
    let color = ui.visuals().text_color();
    ui.painter().add(egui::Shape::convex_polygon(arrow.to_vec(), color, egui::Stroke::NONE));
    button.inner
}

/// A field for a name with a button. Returns true once a valid one is confirmed.
fn name_field(ui: &mut egui::Ui, text: &mut String, hint: &str, button: &str, valid: bool) -> bool {
    let edit =
        egui::TextEdit::singleline(text).hint_text(hint).char_limit(40).desired_width(ui.available_width() - 200.0);
    let entered = ui.add(edit).lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    let clicked = ui.add_enabled(valid, egui::Button::new(button)).clicked();
    valid && (entered || clicked)
}

fn height_label(height: u32) -> String {
    match Limit::from_height(height) {
        Limit::NONE => "Original".into(),
        Limit(w, h) => format!("höchstens {w}×{h}"),
    }
}

/// Pixels of the screen the window is on. Unknown until the window is shown.
fn screen_size(ctx: &egui::Context) -> Option<Limit> {
    let size = ctx.input(|i| i.viewport().monitor_size)? * ctx.pixels_per_point();
    (size.x >= 320.0 && size.y >= 180.0).then(|| Limit(size.x.round() as u32, size.y.round() as u32))
}

fn card(ui: &mut egui::Ui, title: &str, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style()).inner_margin(14.0).corner_radius(8.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).strong().size(17.0));
        content(ui);
    });
    ui.add_space(4.0);
}

fn path_label(relay: bool, rtt_ms: u32) -> RichText {
    if relay {
        RichText::new(format!("über Relay, {rtt_ms} ms")).color(WARN)
    } else {
        RichText::new(format!("direkt, {rtt_ms} ms")).color(GOOD)
    }
}

/// Leaves out the size of a monitor.
fn short_label(source: &Source) -> String {
    let name = source.label.split_once(" (").filter(|_| source.key.starts_with("monitor:"));
    name.map_or(&source.label[..], |(name, _)| name).to_owned()
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_owned() } else { s.chars().take(max - 1).chain(['…']).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput, pos2};

    const SIZE: Vec2 = Vec2::new(1000.0, 600.0);

    struct Harness {
        app: App,
        ctx: egui::Context,
        time: f64,
        /// Visible texts and where they are.
        texts: Vec<(String, Pos2)>,
    }

    fn collect_texts(shape: egui::Shape, out: &mut Vec<(String, Pos2)>) {
        match shape {
            egui::Shape::Text(t) => out.push((t.galley.text().to_owned(), t.visual_bounding_rect().center())),
            egui::Shape::Vec(shapes) => shapes.into_iter().for_each(|s| collect_texts(s, out)),
            _ => {}
        }
    }

    impl Harness {
        fn new(tiles: u8) -> Self {
            Self::with(Config::in_memory(), tiles)
        }

        fn with(cfg: Config, tiles: u8) -> Self {
            let mut app = App::offline(crate::runtime(), cfg, None);
            for i in 0..tiles {
                let code = ShareCode { id: iroh::SecretKey::from_bytes(&[i + 1; 32]).public(), token: [i; 16] };
                app.tiles.push(Tile::new(Watch::new(code, || {})));
            }
            let mut h = Self { app, ctx: egui::Context::default(), time: 0.0, texts: Vec::new() };
            h.frame(vec![]);
            h
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.05;
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, SIZE));
            let mut input = RawInput { screen_rect, time: Some(self.time), events, ..Default::default() };
            let mut frame = eframe::Frame::_new_kittest();
            let app = &mut self.app;
            eframe::App::raw_input_hook(app, &self.ctx, &mut input);
            let mut output = self.ctx.run_ui(input, |ui| eframe::App::ui(app, ui, &mut frame));
            output.textures_delta.clear();
            self.texts.clear();
            for clipped in output.shapes {
                collect_texts(clipped.shape, &mut self.texts);
            }
        }

        fn shows(&self, text: &str) -> bool {
            self.texts.iter().any(|(t, _)| t == text)
        }

        /// Clicks the last widget with this text, menus being on top.
        fn click_text(&mut self, text: &str) {
            let found = self.texts.iter().rev().find(|(t, _)| t == text);
            let pos = found.unwrap_or_else(|| panic!("{text} not in {:?}", self.texts)).1;
            self.time += 1.0;
            self.click(pos);
            // Scrolling takes a moment.
            (0..8).for_each(|_| self.frame(vec![]));
        }

        /// Appends to the focused field and confirms.
        fn enter(&mut self, text: &str) {
            for (key, pressed) in [(Key::End, true), (Key::End, false), (Key::Enter, true), (Key::Enter, false)] {
                if (key, pressed) == (Key::Enter, true) {
                    self.frame(vec![Event::Text(text.into())]);
                }
                let modifiers = Default::default();
                self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
            }
            self.frame(vec![]);
        }

        /// To the end of the start page.
        fn scroll_down(&mut self) {
            let (unit, delta) = (egui::MouseWheelUnit::Point, Vec2::new(0.0, -5000.0));
            let (phase, source, modifiers) =
                (egui::TouchPhase::Move, egui::MouseWheelSource::Wheel, Default::default());
            self.frame(vec![Event::PointerMoved(pos2(200.0, 300.0))]);
            self.frame(vec![Event::MouseWheel { unit, delta, phase, source, modifiers }]);
            (0..40).for_each(|_| self.frame(vec![]));
        }

        fn click(&mut self, pos: Pos2) {
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let modifiers = Default::default();
                self.frame(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers }]);
            }
            self.frame(vec![]);
        }
    }

    #[test]
    fn an_update_is_offered_and_asks_before_it_ends_a_stream() {
        let mut h = Harness::new(0);
        assert!(h.shows(&format!("Version {}", Version::current())) && h.shows("Nach Updates suchen"));
        h.app.update.pretend(State::Current);
        h.frame(vec![]);
        assert!(h.shows(&format!("Version {}, aktuell", Version::current())));
        h.app.update.pretend(State::Failed("kein Netz".into()));
        h.frame(vec![]);
        assert!(h.shows("kein Netz") && h.shows("Von Hand herunterladen") && h.shows("Nach Updates suchen"));

        let mut h = Harness::new(1);
        h.app.menu = true;
        let new = State::Available(update::Release::example("99.0.0"));
        h.app.update.pretend(new.clone());
        h.frame(vec![]);
        assert!(h.shows("Was ist neu?") && !h.shows("Trotzdem aktualisieren"));
        h.click_text("Auf 99.0.0 aktualisieren");
        assert!(h.shows("Trotzdem aktualisieren") && h.app.update.state() == new);
        h.click_text("Später");
        assert!(!h.shows("Trotzdem aktualisieren") && h.app.update.state() == new);

        // The new program starts once this window is closed.
        assert!(h.app.next.lock().unwrap().is_none());
        h.app.update.pretend(State::Ready("new".into()));
        h.frame(vec![]);
        assert_eq!(*h.app.next.lock().unwrap(), Some("new".into()));
    }

    #[test]
    fn looking_for_updates_can_be_turned_off() {
        let mut h = Harness::new(0);
        assert!(h.app.update.is_auto());
        h.scroll_down();
        h.click_text("Automatisch nach Updates suchen");
        assert!(!h.app.update.is_auto());
        assert_eq!(h.app.cfg.get("update_check"), Some("false"));
        let mut cfg = Config::in_memory();
        cfg.set("update_check", false);
        assert!(!Harness::with(cfg, 0).app.update.is_auto());
    }

    #[test]
    fn installing_is_offered_until_the_user_declines() {
        let mut h = Harness::new(0);
        assert!(!h.shows("Nein danke"));
        for (installed, offered) in [
            (platform::Installed::No, true),
            #[cfg(target_os = "linux")]
            (platform::Installed::Other, false),
            #[cfg(target_os = "linux")]
            (platform::Installed::Foreign, false),
            #[cfg(windows)]
            (platform::Installed::Other("0.0.1".parse().unwrap()), true),
            #[cfg(windows)]
            (platform::Installed::Other("99.0.0".parse().unwrap()), false),
        ] {
            h.app.installed = installed;
            h.frame(vec![]);
            assert_eq!(h.shows("Nein danke"), offered);
        }
        h.app.installed = platform::Installed::No;
        h.frame(vec![]);
        h.click_text("Nein danke");
        assert!(!h.shows("Installieren"));
        // It is still possible further down.
        h.scroll_down();
        assert!(h.shows("Installieren") && !h.shows("Nein danke"));
    }

    #[test]
    fn menu_button_opens_the_side_panel_and_closes_it_again() {
        let mut h = Harness::new(1);
        h.click(pos2(30.0, SIZE.y - 22.0));
        assert!(h.app.menu);
        // The bar has moved to the right of the 420 pt wide panel.
        h.click(pos2(460.0, SIZE.y - 22.0));
        assert!(!h.app.menu);
    }

    #[test]
    fn disconnect_button_closes_the_stream() {
        let mut h = Harness::new(1);
        h.click(pos2(SIZE.x - 40.0, SIZE.y - 22.0));
        assert!(h.app.tiles.is_empty());
        h.frame(vec![]);
    }

    #[test]
    fn double_click_toggles_fullscreen_and_escape_leaves_it() {
        let mut h = Harness::new(1);
        h.click(pos2(500.0, 200.0));
        h.click(pos2(500.0, 200.0));
        assert!(h.app.fullscreen);
        let key = Key::Escape;
        h.frame(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]);
        assert!(!h.app.fullscreen);
    }

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: Default::default() }
    }

    #[test]
    fn the_volume_says_that_it_is_for_all_pictures() {
        let mut h = Harness::new(1);
        let watch = h.app.tiles[0].watch.clone();
        watch.pretend(1, 200, 100);
        h.frame(vec![Event::PointerMoved(pos2(750.0, 200.0))]);
        assert!(h.shows("Ton") && !h.shows("Ton aller Bilder"));
        watch.pretend(2, 200, 100);
        h.frame(vec![]);
        assert!(h.shows("Ton aller Bilder") && !h.shows("Ton"));
    }

    #[test]
    fn viewers_choose_between_the_sounds() {
        let mut h = Harness::new(1);
        let watch = h.app.tiles[0].watch.clone();
        watch.pretend(1, 200, 100);
        watch.pretend(2, 200, 100);
        let list = [(1, true, "Bildschirm"), (2, false, "Spiel"), (3, false, "Film")];
        watch.update_sounds(list.map(|(n, whole, name)| (n, whole, name.to_owned())).to_vec());
        let hears = || watch.sounds().iter().filter(|s| watch.hears(s)).map(|s| s.number).collect::<Vec<_>>();
        h.frame(vec![Event::PointerMoved(pos2(750.0, 200.0))]);
        assert!(h.shows("Ton: Bildschirm") && hears() == [1]);
        h.click_text("Ton: Bildschirm");
        h.click_text("Bildschirm");
        assert_eq!(hears(), [2, 3], "without the monitor its applications are heard");
        h.click_text("Spiel");
        assert_eq!(hears(), [3]);
        // A new list keeps what was chosen.
        watch.update_sounds(vec![(1, true, "Bildschirm".into()), (2, false, "Spiel".into())]);
        assert!(hears().is_empty());
        // The menu shrinks over a few frames.
        (0..5).for_each(|_| h.frame(vec![]));
        h.click_text("Bildschirm");
        assert_eq!(hears(), [1]);
    }

    #[test]
    fn controlling_sends_clicks_and_keys_to_the_other_computer() {
        let mut h = Harness::new(2);
        for tile in &h.app.tiles {
            // Like an older host that only knows one picture.
            tile.watch.pretend(0, 200, 100);
            tile.watch.remote.pretend(Phase::Off(None));
        }
        let watch = h.app.tiles[1].watch.clone();
        h.frame(vec![Event::PointerMoved(pos2(750.0, 200.0))]);
        h.click_text("Steuern");
        assert_eq!(watch.remote.phase(), Phase::Asking);
        assert!(h.shows("Warte, bis der Host die Steuerung erlaubt…"));
        assert_eq!(h.app.tiles[0].watch.remote.phase(), Phase::Off(None));

        watch.remote.pretend(Phase::Active);
        h.frame(vec![]);
        h.frame(vec![]);
        // Only this picture is left, above the bar: 1000 by 500 of 556.
        assert!(h.shows("Steuerung beenden") && !h.shows("Steuern"));
        assert_eq!(h.app.grab.pictures.iter().map(|(_, p)| p.height().round()).collect::<Vec<_>>(), [500.0]);
        h.click(pos2(500.0, 278.0));
        h.click(pos2(500.0, 278.0));
        use crate::remote::Input;
        let click = [Input::Move(32768, 32768), Input::Button(0, true), Input::Button(0, false)];
        assert_eq!(watch.remote.take_queue(), [click, click].concat());
        h.frame(vec![key(Key::F11, true), key(Key::F11, false), key(Key::Tab, true), key(Key::Tab, false)]);
        let keys = [(87, true), (87, false), (15, true), (15, false)].map(|(c, d)| Input::Key(c, d));
        assert_eq!(watch.remote.take_queue(), keys);
        assert!(!h.app.fullscreen && h.app.zoomed.is_none());

        // Our own controls still work.
        assert!(!watch.remote.is_stopping());
        h.click_text("Steuerung beenden");
        assert!(watch.remote.is_stopping() && watch.remote.take_queue().is_empty());
        h.frame(vec![key(Key::ControlLeft, true), key(Key::AltLeft, true), key(Key::X, true)]);
        assert!(watch.remote.is_stopping());

        watch.remote.pretend(Phase::Off(Some(crate::remote::Reason::Ended)));
        h.frame(vec![Event::PointerMoved(pos2(750.0, 200.0))]);
        assert!(h.shows("Steuerung beendet"));
        assert!(h.app.control.is_none());
    }

    #[test]
    fn the_host_is_asked_before_someone_gets_control() {
        let mut h = Harness::new(0);
        let share = Share::for_test(h.app.rt.handle());
        while !share.status().ready {
            std::thread::sleep(Duration::from_millis(10));
        }
        h.app.share = Some(share.clone());
        let anna = Friend::new("Anna".into());
        let mut ben = Friend::new("Ben".into());
        ben.control = Policy::Refuse;
        let ask =
            |f: &Friend, app: &App| share.remote.pretend_request(app.friends.guest(f.token, String::new()).unwrap());
        h.app.friends.set(vec![anna.clone(), ben.clone()]);
        share.remote.attend();
        // Nobody is asked about somebody who may not control anything.
        ask(&ben, &h.app);
        assert!(share.remote.asking().is_empty());

        ask(&anna, &h.app);
        h.frame(vec![]);
        h.frame(vec![]);
        assert!(h.shows("Anna möchte deinen PC steuern"));
        // A click that was on its way when the question appeared does not count.
        h.click_text("Erlauben");
        assert_eq!(share.remote.active(), None);
        h.app.request.as_mut().unwrap().1 -= THINK;
        h.frame(vec![]);
        h.click_text("Ablehnen");
        assert!(share.remote.active().is_none() && share.remote.asking().is_empty());

        ask(&anna, &h.app);
        h.frame(vec![]);
        h.frame(vec![]);
        h.app.request.as_mut().unwrap().1 -= THINK;
        h.frame(vec![]);
        h.click_text("Erlauben");
        assert_eq!(share.remote.active().as_deref(), Some("Anna"));
        assert!(h.shows("Anna steuert deinen PC") && h.app.title.starts_with("Anna steuert"));
        h.click_text("Beenden");
        h.app.stop_share();
    }

    #[test]
    fn the_host_is_asked_about_new_devices() {
        let mut h = Harness::new(0);
        let share = Share::for_test(h.app.rt.handle());
        h.app.friends.set(vec![Friend::new("Anna".into())]);
        h.frame(vec![]);
        h.click_text("Bei neuen Geräten fragen");
        let friend = friends::load(&h.app.cfg).remove(0);
        assert!(friend.ask);
        h.app.share = Some(share.clone());

        let visitor = |app: &App, browser| Visitor {
            guest: app.friends.guest(friend.token, String::new()).unwrap(),
            id: iroh::SecretKey::generate().public(),
            browser,
        };
        let known = visitor(&h.app, false);
        let mut answer = share.door.pretend(known.clone());
        h.frame(vec![]);
        h.frame(vec![]);
        assert!(h.shows("Anna möchte zuschauen"));
        // A click that was on its way when the question appeared does not count.
        h.click_text("Immer");
        assert!(answer.try_recv().is_err());
        h.app.knock.as_mut().unwrap().1 -= THINK;
        h.frame(vec![]);
        h.click_text("Immer");
        assert_eq!(answer.try_recv(), Ok(true));
        assert_eq!(friends::load(&h.app.cfg)[0].devices, [known.id]);
        h.frame(vec![]);
        assert!(!h.shows("Anna möchte zuschauen"));
        h.app.share = None;
        h.frame(vec![]);
        h.click_text("1 Gerät vergessen");
        assert!(friends::load(&h.app.cfg)[0].devices.is_empty());

        h.app.share = Some(share.clone());
        // The key of a browser is gone after the visit.
        let mut answer = share.door.pretend(visitor(&h.app, true));
        h.frame(vec![]);
        h.frame(vec![]);
        assert!(h.shows("Anna möchte im Browser zuschauen") && !h.shows("Immer"));
        h.app.knock.as_mut().unwrap().1 -= THINK;
        h.frame(vec![]);
        h.click_text("Ablehnen");
        assert_eq!(answer.try_recv(), Ok(false));
        h.app.stop_share();
    }

    #[test]
    fn a_code_can_end_with_the_program() {
        let mut h = Harness::new(0);
        h.app.friends.set(vec![Friend::new("Anna".into())]);
        h.frame(vec![]);
        h.click_text("Code bis zum Neustart kopieren");
        let list = h.app.friends.list();
        assert!(list.len() == 2 && list[1].temporary && list[1].name == "Gäste");
        assert!(h.app.copied.is_some_and(|(token, _)| token == list[1].token));
        // Only one, and it can be taken back like any other.
        assert!(h.shows("Gäste") && !h.shows("Code bis zum Neustart kopieren"));
        assert_eq!(friends::load(&h.app.cfg), list[..1]);
        h.click_text("Bei neuen Geräten fragen");
        assert!(h.app.friends.list()[1].ask && friends::load(&h.app.cfg) == list[..1]);
    }

    #[test]
    fn every_friend_has_a_code_and_rights_of_their_own() {
        let mut h = Harness::new(0);
        h.frame(vec![]);
        assert!(h.shows("Noch darf niemand zuschauen. Leg unten bei „Freunde“ jemanden an."));
        for name in ["Anna", "Ben"] {
            h.click_text("Name des Freundes");
            h.enter(name);
        }
        let saved = |h: &Harness| friends::load(&h.app.cfg);
        let first = saved(&h);
        assert_eq!(first.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Anna", "Ben"]);
        assert_eq!(h.app.friends.list(), first);
        assert!(first[0].token != first[1].token && h.shows("neuer Code"));
        // The last widget with this text belongs to Ben.
        h.click_text("Code kopieren");
        assert!(h.shows("Kopiert") && h.app.unsent == [first[0].token]);

        h.click_text("mit Rückfrage");
        h.click_text("ohne Rückfrage");
        assert_eq!([0, 1].map(|i| saved(&h)[i].control), [Policy::Ask, Policy::Accept]);
        assert!(h.texts.iter().any(|(t, _)| t.starts_with("Kann sofort deinen PC bedienen")));
        h.click_text("Darf zuschauen");
        assert_eq!([0, 1].map(|i| saved(&h)[i].watch), [true, false]);

        // Ben is at the lower edge, and the question comes below him.
        let height = |h: &Harness| h.texts.iter().rev().find(|(t, _)| t == "Mehr").unwrap().1.y;
        let missing = SIZE.y - 20.0 - height(&h);
        h.app.share_error = Some("\n".repeat((missing / 15.0) as usize));
        h.frame(vec![]);
        h.click_text("Mehr");
        h.click_text("Neuer Code…");
        assert_eq!(saved(&h)[1].token, first[1].token);
        let button = h.texts.iter().find(|(t, _)| t == "Erneuern").expect("the question is out of sight");
        assert!(button.1.y < SIZE.y - 10.0, "{button:?}");
        h.click_text("Erneuern");
        assert!(saved(&h)[1].token != first[1].token && saved(&h)[0] == first[0]);
        // The rest stays as it was.
        assert!(!saved(&h)[1].watch && saved(&h)[1].control == Policy::Accept);

        h.click_text("Mehr");
        h.click_text("Umbenennen…");
        h.click_text("Ben");
        h.enter(" 2");
        assert_eq!(saved(&h)[1].name, "Ben 2");
        let second = saved(&h);
        h.click_text("Alle Codes erneuern…");
        h.click_text("Abbrechen");
        assert_eq!(saved(&h), second);
        h.click_text("Alle Codes erneuern…");
        h.click_text("Alle erneuern");
        assert!((0..2).all(|i| saved(&h)[i].token != second[i].token && saved(&h)[i].name == second[i].name));

        h.click_text("Mehr");
        h.click_text("Entfernen…");
        h.click_text("Entfernen");
        assert_eq!(h.app.friends.list().iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Anna"]);
        assert_eq!(saved(&h), h.app.friends.list());
    }

    #[test]
    fn click_zooms_one_of_several_streams() {
        let mut h = Harness::new(2);
        h.click(pos2(750.0, 200.0));
        assert_eq!(h.app.zoomed, Some((1, 0)));
        h.time += 1.0;
        h.click(pos2(750.0, 200.0));
        assert_eq!(h.app.zoomed, None);
    }

    #[test]
    fn several_pictures_of_a_host_are_shown_enlarged_and_controlled() {
        use crate::{proto::Wish, remote::Input};
        let mut h = Harness::new(1);
        let watch = h.app.tiles[0].watch.clone();
        (1..=2).for_each(|number| watch.pretend(number, 160, 90));
        watch.set_limit(Limit::NONE);
        let mut told = [(0, Some(Limit::NONE))].into();
        h.frame(vec![Event::PointerMoved(pos2(750.0, 300.0))]);
        assert!(h.shows("Monitor 1") && h.shows("Monitor 2") && h.shows("Alle Bilder"));
        assert_eq!(watch.wishes(&mut told, true), []);

        // The right one fills the window, and the other one is not needed any more.
        h.click(pos2(750.0, 300.0));
        assert_eq!(h.app.zoomed, Some((0, 2)));
        assert_eq!(watch.wishes(&mut told, true), [Wish::Size(1, None)]);
        h.time += 1.0;
        h.click(pos2(200.0, 300.0));
        h.frame(vec![]);
        assert_eq!(h.app.zoomed, None);
        assert_eq!(watch.wishes(&mut told, true), [Wish::Size(1, Some(Limit::NONE))]);

        // The same with the menu, which also works while controlling.
        watch.remote.pretend(Phase::Active);
        h.frame(vec![]);
        h.frame(vec![]);
        h.click_text("Alle Bilder");
        h.click_text("Monitor 1");
        assert_eq!(h.app.zoomed, Some((0, 1)));
        h.click_text("Monitor 1");
        h.click_text("Alle Bilder");
        assert_eq!((h.app.zoomed, h.app.grab.pictures.len()), (None, 2));
        assert_eq!(watch.remote.take_queue(), []);
        // A click on a picture belongs to the other computer and closes the menu.
        h.click_text("Alle Bilder");
        assert!(h.texts.iter().filter(|(t, _)| t == "Monitor 2").count() == 2);
        h.click(pos2(750.0, 300.0));
        assert!(h.texts.iter().filter(|(t, _)| t == "Monitor 2").count() == 1);
        assert!(watch.remote.take_queue().contains(&Input::Button(0, true)));

        // 1000 by 556 points are left above the bar, 500 by 281 for each.
        h.frame(vec![Event::PointerMoved(pos2(250.0, 278.0))]);
        h.frame(vec![Event::PointerMoved(pos2(750.0, 278.0))]);
        let middle = Input::Move(32768, 32768);
        assert_eq!(watch.remote.take_queue(), [Input::Picture(1), middle, Input::Picture(2), middle]);
        // Above both of them.
        h.frame(vec![Event::PointerMoved(pos2(750.0, 50.0))]);
        assert_eq!(watch.remote.take_queue(), []);
    }

    #[test]
    fn pictures_are_arranged_as_large_as_possible() {
        let columns = |size: (f32, f32), pictures: &[Vec2]| {
            let cells = arrange(Rect::from_min_size(pos2(10.0, 20.0), size.into()), pictures);
            assert_eq!(cells.len(), pictures.len());
            cells.iter().filter(|c| c.top() == 20.0).count()
        };
        let upright = Vec2::new(9.0, 16.0);
        assert_eq!([1, 2, 3, 4, 5].map(|n| columns((1600.0, 900.0), &vec![WIDE; n])), [1, 2, 2, 2, 3]);
        assert_eq!([2, 3].map(|n| columns((900.0, 1600.0), &vec![WIDE; n])), [1, 1]);
        assert_eq!(columns((1600.0, 900.0), &[upright; 3]), 3);
        assert_eq!(columns((3200.0, 900.0), &[WIDE, upright, WIDE]), 3);
        assert_eq!(columns((1600.0, 900.0), &[]), 0);
        // The last row is centred.
        let cells = arrange(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0)), &[WIDE; 3]);
        assert_eq!(cells[2], Rect::from_min_size(pos2(400.0, 450.0), Vec2::new(800.0, 450.0)));
    }

    /// Linux leaves the choice to the desktop.
    #[cfg(windows)]
    #[test]
    fn several_monitors_can_be_ticked_and_saved() {
        let fake = |h: &mut Harness, count: isize| {
            let monitor = |i: isize| Source {
                id: SourceId::Monitor(i),
                label: format!("Monitor {i} (1920×1080)"),
                key: format!("monitor:{i}"),
            };
            h.app.sources = (1..=count).map(monitor).collect();
        };
        let mut h = Harness::new(0);
        fake(&mut h, 3);
        h.app.selected = vec![SourceId::Monitor(1)];
        h.frame(vec![]);
        h.click_text("Monitor 1 (1920×1080)");
        // Opening the menu asks the real system.
        fake(&mut h, 3);
        h.app.selected = vec![SourceId::Monitor(1)];
        (0..5).for_each(|_| h.frame(vec![]));
        h.click_text("Monitor 3 (1920×1080)");
        h.click_text("Monitor 2 (1920×1080)");
        h.click_text("Monitor 1 (1920×1080)");
        assert_eq!(h.app.chosen_ids(), [2, 3].map(SourceId::Monitor));
        assert!(h.shows("Monitor 2 + Monitor 3"));
        assert!(h.texts.iter().any(|(t, _)| t.starts_with("Upload-Bedarf: 30 Mbit/s je Zuschauer (2 Bilder × 15).")));

        let profile = h.app.as_profile("Zwei".into());
        assert_eq!(profile.sources, ["monitor:2", "monitor:3"]);
        h.app.profiles = vec![profile];
        h.app.selected = vec![];
        h.app.select_profile(Some(0));
        assert_eq!(h.app.chosen_ids(), [2, 3].map(SourceId::Monitor));
        // One of them is switched off, which does not change the profile.
        fake(&mut h, 2);
        h.app.select_profile(Some(0));
        assert_eq!(h.app.chosen_ids(), [SourceId::Monitor(2)]);
        assert!(!h.app.profile_changed());
        h.app.selected = vec![SourceId::Monitor(1)];
        assert!(h.app.profile_changed());
    }

    #[test]
    fn a_friend_may_see_only_the_first_of_several_pictures() {
        let mut h = Harness::new(0);
        h.app.friends.set(vec![Friend::new("Anna".into())]);
        #[cfg(windows)]
        let ids = [1, 2].map(SourceId::Monitor);
        #[cfg(target_os = "linux")]
        let ids = [1, 2].map(SourceId::TestPattern);
        let source = |(id, i)| Source { id, label: format!("Monitor {i} (1920×1080)"), key: format!("monitor:{i}") };
        h.app.sources = ids.into_iter().zip(1..).map(source).collect();
        h.app.selected = ids[..1].to_vec();
        h.frame(vec![]);
        assert!(!h.shows("Sieht:"));
        h.app.selected = ids.to_vec();
        h.frame(vec![]);
        h.click_text("alle Bilder");
        h.click_text("nur Monitor 1");
        assert!(h.app.friends.list()[0].first_only && friends::load(&h.app.cfg)[0].first_only);
        // Stays visible, so that it can be taken back.
        h.app.selected = ids[..1].to_vec();
        h.frame(vec![]);
        h.click_text("nur Monitor 1");
        h.click_text("alle Bilder");
        assert!(!h.app.friends.list()[0].first_only);
    }

    #[test]
    fn profiles_are_created_changed_renamed_and_deleted() {
        let mut h = Harness::new(0);
        h.app.sources = platform::list_sources();
        h.app.selected = h.app.sources.iter().take(1).map(|s| s.id).collect();
        assert!(h.app.profiles.is_empty(), "the app brings no profiles of its own");
        h.app.fps = 144;
        h.click_text("Profil");
        h.click_text("Neues Profil…");
        h.click_text("Name des Profils");
        h.enter("Filmabend");
        assert_eq!((h.app.profiles.len(), h.app.profile), (1, Some(0)));
        assert_eq!((h.app.profiles[0].name.as_str(), h.app.profiles[0].fps), ("Filmabend", 144));

        h.click_text("30");
        assert!(h.shows("Filmabend (geändert)"));
        h.click_text("Verwerfen");
        assert!(h.app.fps == 144 && !h.shows("Profil speichern"));
        h.click_text("30");
        // The host's choice comes first, the viewer's one says "Automatisch".
        h.click_text("Original");
        h.click_text("höchstens 1920×1080");
        h.click_text("Profil speichern");
        assert!(!h.shows("Profil speichern"));
        assert_eq!(profile::load(&h.app.cfg)[0].height, 1080);
        assert_eq!(profile::load(&h.app.cfg)[0].fps, 30);
        assert_eq!(h.app.cfg.get("last_profile"), Some("Filmabend"));

        h.click_text("Profil");
        h.click_text("Umbenennen…");
        h.click_text("Filmabend");
        h.enter(" 2");
        assert_eq!(profile::load(&h.app.cfg)[0].name, "Filmabend 2");

        h.click_text("Profil");
        h.click_text("Löschen…");
        h.click_text("Löschen");
        assert!(profile::load(&h.app.cfg).is_empty() && h.app.profile.is_none());
    }

    #[test]
    fn sound_menu_has_one_list_for_each_mode() {
        let mut h = Harness::new(0);
        h.app.audio_sources = ["firefox", "mpv", "device:OpenXLR Music"].map(String::from).into();
        h.frame(vec![]);
        h.click_text("Automatisch, ohne Discord");
        // Opening the menu asks the real system.
        h.app.audio_sources = ["firefox", "mpv", "device:OpenXLR Music"].map(String::from).into();
        // It may have found nothing. The menu then grows over a few frames.
        (0..5).for_each(|_| h.frame(vec![]));
        assert!(h.shows("Programme") && h.shows("Kanäle und Ausgabegeräte"));
        h.click_text("mpv");
        assert_eq!(h.app.audio.exclude, ["Discord", "mpv"]);

        h.click_text("Nur Auswahl");
        h.click_text("firefox");
        h.click_text("OpenXLR Music");
        h.click_text("Anderes Programm");
        h.enter("ytm-rs");
        assert_eq!(h.app.audio.include, ["firefox", "device:OpenXLR Music", "ytm-rs"]);
        assert!(h.shows("ytm-rs"), "stays visible although it is not running");
        h.click_text("firefox");
        assert_eq!(h.app.audio.include, ["device:OpenXLR Music", "ytm-rs"]);
        assert_eq!(h.app.audio.exclude, ["Discord", "mpv"], "the other list is kept");

        assert!(!h.app.audio.own);
        h.click_text("Auch nativecast selbst übertragen");
        assert!(h.app.audio.own && h.shows("Nur OpenXLR Music, ytm-rs, nativecast"));

        h.click_text("Kein Ton");
        assert!(!h.app.audio.wants(&["ytm-rs"], false) && !h.shows("Programme"));
        assert!(!h.shows("Auch nativecast selbst übertragen"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn settings_and_picture_can_be_changed_while_streaming() {
        let mut h = Harness::new(0);
        let id = platform::SourceId::TestPattern(720);
        h.app.sources = vec![Source { id, label: "Testbild".into(), key: String::new() }];
        h.app.selected = vec![id];
        let mut profile = h.app.as_profile("Filmabend".into());
        profile.sources = vec!["old".into()];
        h.app.profiles = vec![profile];
        profile::save(&mut h.app.cfg, &h.app.profiles);
        h.app.profile = Some(0);
        let cfg = ShareConfig { sources: vec![id], settings: h.app.settings(), remember: Some("old".into()) };
        let share = Share::start(h.app.rt.handle(), cfg, || {});
        h.app.share = Some(share.clone());
        h.app.renew = Some(Renew::Profile("Filmabend".into()));
        let wait = |count| {
            while share.status().opened < count {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait(1);
        h.frame(vec![]);
        h.frame(vec![]);
        // What is shared can be read even if nobody watches.
        assert!(h.shows("Bild 1") && h.shows("sieht gerade niemand"));
        // The test picture has no token, which is saved without asking after a start.
        assert!(profile::load(&h.app.cfg)[0].sources.is_empty());
        assert!(!h.shows("Profil speichern"));

        h.click_text("120");
        assert_eq!(share.settings().fps, 120);
        h.click_text("Profil speichern");
        assert_eq!(profile::load(&h.app.cfg)[0].fps, 120);

        // Another picture belongs to the profile only after saving.
        h.app.profiles[0].sources = vec!["old".into()];
        h.click_text("Anderes Bild wählen");
        wait(2);
        h.frame(vec![]);
        h.frame(vec![]);
        assert!(h.app.profiles[0].sources == ["old"] && h.shows("Anderes Bild wählen"));
        h.click_text("Profil speichern");
        assert!(h.app.profiles[0].sources.is_empty());

        // A menu stays open when a line above it goes away.
        let nobody = |h: &Harness| h.texts.iter().any(|(t, _)| t.starts_with("Noch darf niemand zuschauen."));
        h.click_text("Automatisch, ohne Discord");
        assert!(nobody(&h) && h.shows("Nur Auswahl"));
        h.app.friends.set(vec![Friend::new("Anna".into())]);
        (0..3).for_each(|_| h.frame(vec![]));
        assert!(!nobody(&h) && h.shows("Nur Auswahl"));
        h.click_text("Streamen");
        assert!(!h.shows("Nur Auswahl"));

        h.click_text("Vorschau zeigen");
        assert!(h.app.preview && h.app.cfg.get("preview") == Some("1"));
        assert!(h.shows("Warte auf Bild…") || !h.app.previewed.is_empty());
        assert!(h.shows("sieht gerade niemand"), "a preview is not a viewer");
        h.click_text("Vorschau ausblenden");
        assert!(h.app.previewed.is_empty() && !h.shows("Warte auf Bild…"));

        h.click_text("Stream beenden");
        assert!(share.is_closed() && h.app.share.is_none());
    }

    #[test]
    fn transmitted_pictures_do_not_widen_the_window() {
        let mut h = Harness::new(0);
        let picture = |number| PictureStatus {
            number,
            name: "Ein Fenster mit einem ziemlich langen Titel".into(),
            watched: number > 1,
            natural: Some(PictureSound::System),
            format: Some((3840, 2160, "H.264".into())),
            fps: 144.0,
            mbps: 100.0,
            ..Default::default()
        };
        let pictures = [1, 2].map(picture);
        for width in [300.0, 400.0, 900.0] {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)), ..Default::default() };
            let mut used = 0.0;
            let draw = |ui: &mut egui::Ui| {
                ui.set_max_width(width);
                h.app.transmitted(ui, &pictures);
                used = ui.min_rect().width();
            };
            h.ctx.run_ui(input, draw).textures_delta.clear();
            assert!(used > 200.0 && used <= width, "{used} of {width}");
        }
    }

    #[test]
    fn a_click_enlarges_one_of_several_previews() {
        let mut h = Harness::new(0);
        let share = Share::for_test(h.app.rt.handle());
        while !share.status().ready {
            std::thread::sleep(Duration::from_millis(10));
        }
        let picture = |number| PictureStatus { number, name: format!("Monitor {number}"), ..Default::default() };
        let pictures = [picture(1), picture(2)];
        let ctx = h.ctx.clone();
        let mut time = 0.0;
        let mut frame = |app: &mut App, events| {
            app.previewed.clear();
            time += 0.05;
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, SIZE));
            let input = RawInput { screen_rect, time: Some(time), events, ..Default::default() };
            // Only the graphics card would need them.
            ctx.run_ui(input, |ui| app.previews(ui, &share, &pictures)).textures_delta.clear();
            app.previewed.clone()
        };
        let mut click = |app: &mut App, pos| {
            frame(app, vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let modifiers = Default::default();
                frame(app, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers }]);
            }
            frame(app, vec![])
        };
        // On the free space below.
        assert_eq!(click(&mut h.app, pos2(750.0, 590.0)), [1, 2]);
        assert_eq!(click(&mut h.app, pos2(750.0, 100.0)), [2]);
        assert_eq!(click(&mut h.app, pos2(100.0, 100.0)), [1, 2]);
        // The enlarged one is gone.
        h.app.preview_zoomed = Some(7);
        assert_eq!(click(&mut h.app, pos2(750.0, 590.0)), [1, 2]);
        share.wait_for_end();
    }

    #[test]
    fn later_starts_leave_their_code_until_the_window_closes() {
        let mut h = Harness::new(0);
        let raised = Arc::new(Mutex::new(Vec::new()));
        let seen = raised.clone();
        let raise: platform::Raiser = Box::new(move |token| seen.lock().unwrap().push(token.map(str::to_owned)));
        let take = h.app.later_starts(h.ctx.clone(), Some(raise));
        let code = ShareCode { id: iroh::SecretKey::from_bytes(&[1; 32]).public(), token: [1; 16] };
        let code = Invite::Full(code);
        assert!(take(Call { code: Some(code), token: Some("t".into()) }));
        assert!(take(Call::default()));
        assert_eq!(*raised.lock().unwrap(), [Some("t".to_owned()), None]);
        // Kept until the network is up.
        h.frame(vec![]);
        assert_eq!(h.app.requests.lock().unwrap().codes, [code]);

        eframe::App::on_exit(&mut h.app, None);
        assert!(!take(Call::default()));
        assert_eq!(raised.lock().unwrap().len(), 2);
    }
}
