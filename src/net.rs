//! The iroh endpoint: identity, incoming viewers and connection details.

use crate::{
    config::{Config, from_hex, to_hex},
    door::Visitor,
    friends::{self, Friend, Friends},
    proto::{self, ALPN, ALPN_1, ShareCode, Token},
    share::{CLOSE_ENDED, Path, Share},
    short::{self, Entry, Invite, ShortCode},
    web,
};
use anyhow::{Context, Result};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayConfig, RelayMap, RelayMode, RelayUrl, SecretKey,
    address_lookup::PkarrRelayClient,
    endpoint::{Connection, Incoming, QuicTransportConfig, QuicTransportConfigBuilder, VarInt, presets},
};
use noq_proto::congestion::Bbr3Config;
use std::{
    collections::{HashMap, hash_map::Entry as Slot},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, watch},
    time::timeout,
};

pub const CLOSE_DENIED: VarInt = VarInt::from_u32(1);
pub const CLOSE_OFFLINE: VarInt = VarInt::from_u32(2);
/// The code is valid, but its owner may not watch at the moment. Up to version
/// 0.3 viewers take it for a lost connection and try again, too.
pub const CLOSE_PAUSED: VarInt = VarInt::from_u32(4);

pub struct Node {
    pub ep: Endpoint,
    pub friends: Arc<Friends>,
    pub name: Mutex<String>,
    share: Mutex<Option<Arc<Share>>>,
    page: watch::Sender<Page>,
    /// What to tell viewers about our own relay, while we can be reached there.
    offer: Mutex<Option<OwnRelay>>,
    /// For streams that come through the relay of their host.
    through_relay: tokio::sync::Mutex<Option<(OwnRelay, Endpoint)>>,
    /// Where short codes lead to the whole ones.
    directory: PkarrRelayClient,
    /// Somebody has a new code.
    new_codes: Notify,
}

/// The user's page for viewers in the browser. Its relay has the same address.
#[derive(Clone, Default, PartialEq)]
pub struct Page {
    /// As typed, or empty.
    pub url: String,
    /// What the relay wants to see, or empty.
    pub key: String,
}

impl Page {
    pub fn load(cfg: &Config) -> Self {
        let get = |key| cfg.get(key).unwrap_or_default().to_owned();
        Self { url: get("web_url"), key: get("relay_key") }
    }

    pub fn save(&self, cfg: &mut Config) {
        cfg.set("web_url", &self.url);
        cfg.set("relay_key", &self.key);
    }
}

/// A relay that belongs to a host, and the key for it.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnRelay {
    url: RelayUrl,
    key: String,
}

impl OwnRelay {
    fn new(url: &str, key: &str) -> Result<Self> {
        Ok(Self { url: url.parse()?, key: key.trim().to_owned() })
    }

    /// The pass replaces the code there, see [`Door::issue_pass`](crate::door::Door::issue_pass).
    fn message(&self, pass: &Token) -> Vec<u8> {
        proto::message(proto::OWN_RELAY, format!("{}\n{}\n{}", self.url, self.key, to_hex(pass)).as_bytes())
    }

    /// Reads what a host says. Nobody gets to call programs in our own network.
    pub fn parse(content: &[u8]) -> Option<(Self, Token)> {
        let mut lines = std::str::from_utf8(content).ok()?.split('\n');
        let relay = Self::new(lines.next()?, lines.next()?).ok()?;
        let pass = from_hex(lines.next()?)?.try_into().ok()?;
        (relay.url.scheme() == "https" || only_relays()).then_some((relay, pass))
    }

    fn config(&self) -> RelayConfig {
        let config = RelayConfig::new(self.url.clone(), None);
        if self.key.is_empty() { config } else { config.with_auth_token(&self.key) }
    }
}

/// For tests: behaves as if there was no direct way to any host.
pub fn only_relays() -> bool {
    std::env::var_os("NATIVECAST_ONLY_RELAYS").is_some()
}

/// Loads the persistent identity, so that the codes stay the same, and
/// everybody who has one.
pub fn load_identity(cfg: &mut Config) -> (SecretKey, Vec<Friend>) {
    let stored = cfg.get("identity").and_then(|s| <[u8; 48]>::try_from(from_hex(s)?).ok());
    let friends = friends::load(cfg);
    let raw = stored.unwrap_or_else(|| {
        let raw = new_identity();
        cfg.set("identity", to_hex(&raw));
        raw
    });
    (SecretKey::from_bytes(raw[..32].try_into().unwrap()), friends)
}

/// Up to version 0.3 the last 16 bytes were a code for everybody. They are not used
/// any more, but the length stays, so that identities stay valid.
fn new_identity() -> [u8; 48] {
    let mut raw = [0; 48];
    raw[..32].copy_from_slice(&SecretKey::generate().to_bytes());
    raw[32..].copy_from_slice(&SecretKey::generate().to_bytes()[..16]);
    raw
}

impl Node {
    pub async fn start(secret: SecretKey, friends: Arc<Friends>, name: String, page: Page) -> Result<Arc<Self>> {
        let ep = Endpoint::builder(presets::N0)
            .secret_key(secret)
            // The first one that the viewer knows as well is used.
            .alpns([ALPN, ALPN_1, web::ALPN, web::ALPN_1].map(<[u8]>::to_vec).into())
            .transport_config(transport(1_500_000)?.build())
            .bind()
            .await
            .context("Netzwerk konnte nicht gestartet werden")?;
        let directory =
            PkarrRelayClient::new(short::DIRECTORY.parse()?, ep.tls_config().clone(), ep.dns_resolver()?.clone());
        let node = Arc::new(Self {
            ep,
            friends,
            name: Mutex::new(name),
            share: Mutex::new(None),
            page: watch::Sender::new(page),
            offer: Default::default(),
            through_relay: Default::default(),
            directory,
            new_codes: Notify::new(),
        });
        tokio::spawn(accept_loop(node.clone(), node.ep.clone(), false));
        tokio::spawn(own_relay_loop(node.clone()));
        // Tests come with an identity of their own each time, and most need no entry.
        #[cfg(not(test))]
        tokio::spawn(short_codes_loop(node.clone()));
        Ok(node)
    }

    pub fn code(&self, friend: &Friend) -> ShareCode {
        ShareCode { id: self.ep.id(), token: friend.token }
    }

    /// The whole code, which a short one only leads to.
    pub async fn find(&self, code: &Invite) -> Result<ShareCode> {
        match code {
            Invite::Full(code) => Ok(*code),
            Invite::Short(code) => {
                let found = timeout(FIND_TIME, short::find(&self.directory, code)).await;
                found.map_err(anyhow::Error::from).flatten().context(
                    "Zu diesem kurzen Code ist gerade niemand zu finden. Stimmt er, muss nativecast beim Streamer laufen.",
                )
            }
        }
    }

    /// Has to be called after a change in the list of friends.
    pub fn recheck(&self) {
        self.new_codes.notify_one();
        if let Some(share) = self.share() {
            share.recheck();
        }
    }

    pub fn set_page(&self, page: Page) {
        self.page.send_if_modified(|old| {
            let changed = *old != page;
            *old = page;
            changed
        });
    }

    /// Calls a host through its own relay.
    pub async fn call_through(&self, relay: &OwnRelay, host: EndpointId) -> Result<Connection> {
        let ep = {
            // A separate one, because the main one already knows other ways to the
            // host, and those lead to a different endpoint there.
            let mut used = self.through_relay.lock().await;
            match &*used {
                Some((known, ep)) if known == relay => ep.clone(),
                _ => {
                    let map = RelayMap::from_iter([relay.config()]);
                    let mut builder = Endpoint::builder(presets::Minimal)
                        .transport_config(transport(1_500_000)?.build())
                        .relay_mode(RelayMode::Custom(map));
                    if only_relays() {
                        builder = builder.clear_ip_transports();
                    }
                    let ep = builder.bind().await?;
                    *used = Some((relay.clone(), ep.clone()));
                    ep
                }
            }
        };
        Ok(ep.connect(EndpointAddr::new(host).with_relay_url(relay.url.clone()), ALPN).await?)
    }

    /// Replaces the active share; the previous one is stopped.
    pub fn set_share(&self, share: Option<Arc<Share>>) {
        if let Some(old) = std::mem::replace(&mut *self.share.lock().unwrap(), share) {
            old.stop();
        }
    }

    pub fn share(&self) -> Option<Arc<Share>> {
        self.share.lock().unwrap().clone().filter(|s| !s.is_closed())
    }
}

#[cfg(test)]
impl Node {
    /// A new one with a single friend called Kim.
    pub fn for_test(rt: &tokio::runtime::Runtime, name: &str) -> Arc<Self> {
        let friends = Friends::new(vec![Friend::new("Kim".into())]);
        rt.block_on(Self::start(SecretKey::generate(), friends, name.into(), Page::default())).unwrap()
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub fn first_code(&self) -> ShareCode {
        self.code(&self.friends.list()[0])
    }
}

/// `window` bounds how much stale video can pile up below our own queue.
fn transport(window: u64) -> Result<QuicTransportConfigBuilder> {
    Ok(QuicTransportConfig::builder()
        .send_window(window)
        .max_idle_timeout(Some(Duration::from_secs(10).try_into()?))
        .keep_alive_interval(Duration::from_secs(2)))
}

const FIND_TIME: Duration = Duration::from_secs(10);
/// The directory forgets entries that nobody renews.
const RENEW_ENTRY: Duration = Duration::from_secs(300);
const RETRY_ENTRY: Duration = Duration::from_secs(20);

/// Keeps the entries that short codes lead to, also while nobody streams. Viewers
/// can wait for the stream then.
#[cfg_attr(test, allow(dead_code))]
async fn short_codes_loop(node: Arc<Node>) {
    let mut entries: HashMap<Token, (Entry, Instant)> = HashMap::new();
    loop {
        let friends = node.friends.list();
        entries.retain(|token, _| friends.iter().any(|f| f.token == *token));
        for f in &friends {
            if let Slot::Vacant(slot) = entries.entry(f.token) {
                let code = ShortCode::new(&f.token);
                let Ok(entry) = tokio::task::spawn_blocking(move || Entry::new(&code)).await else { continue };
                slot.insert((entry, Instant::now()));
            }
        }
        for (token, (entry, due)) in &mut entries {
            if *due <= Instant::now() {
                let code = ShareCode { id: node.ep.id(), token: *token };
                let result = timeout(FIND_TIME, entry.publish(&node.directory, &code)).await;
                *due = Instant::now() + if matches!(result, Ok(Ok(()))) { RENEW_ENTRY } else { RETRY_ENTRY };
            }
        }
        let next = entries.values().map(|(_, due)| *due).min();
        tokio::select! {
            _ = tokio::time::sleep_until(next.unwrap_or(Instant::now() + RENEW_ENTRY).into()) => {}
            _ = node.new_codes.notified() => {}
        }
    }
}

/// Where the page from `web/compose.yml` is reachable if it runs on this computer.
/// The environment variable `NATIVECAST_LOCAL_PAGE` replaces it.
const LOCAL_PAGE: &str = "http://localhost:8080";

/// Listens on the relay that belongs to the user's page, for viewers without a
/// direct way. It has an endpoint of its own, because the main one only stays
/// connected to a single relay, and other viewers do not know this one.
async fn own_relay_loop(node: Arc<Node>) {
    let mut pages = node.page.subscribe();
    loop {
        let page = pages.borrow_and_update().clone();
        let listen = async {
            let Some(url) = web::page_url(&page.url) else { return std::future::pending().await };
            let result = async {
                let relay = OwnRelay::new(&url, &page.key)?;
                let ep = own_relay_endpoint(&node, &relay).await?;
                let offer = async {
                    ep.online().await;
                    *node.offer.lock().unwrap() = Some(relay);
                    std::future::pending::<()>().await
                };
                tokio::select! {
                    () = offer => {}
                    () = accept_loop(node.clone(), ep.clone(), true) => {}
                }
                anyhow::Ok(())
            };
            if let Err(e) = result.await {
                eprintln!("Eigenes Relay: {e:#}");
            }
            std::future::pending().await
        };
        tokio::select! {
            () = listen => {}
            r = pages.changed() => if r.is_err() { return },
        }
        *node.offer.lock().unwrap() = None;
    }
}

async fn own_relay_endpoint(node: &Node, relay: &OwnRelay) -> Result<Endpoint> {
    // The nearest one wins. The way through the internet and back would take the
    // stream through our own line twice.
    let local = std::env::var("NATIVECAST_LOCAL_PAGE").unwrap_or_else(|_| LOCAL_PAGE.to_owned());
    let relays = [OwnRelay::new(&local, &relay.key)?, relay.clone()];
    let relays = RelayMap::from_iter(relays.iter().map(OwnRelay::config));
    // Relays never lose anything, they let it pile up. So the delay has to tell
    // how much fits through, not the losses.
    let transport = transport(400_000)?.congestion_controller_factory(Arc::new(Bbr3Config::default())).build();
    Endpoint::builder(presets::Minimal)
        .secret_key(node.ep.secret_key().clone())
        .alpns([ALPN, web::ALPN, web::ALPN_1].map(<[u8]>::to_vec).into())
        .transport_config(transport)
        .relay_mode(RelayMode::Custom(relays))
        .bind()
        .await
        .context("konnte nicht gestartet werden")
}

async fn accept_loop(node: Arc<Node>, ep: Endpoint, own_relay: bool) {
    while let Some(incoming) = ep.accept().await {
        let node = node.clone();
        tokio::spawn(async move {
            let _ = handle_incoming(node, incoming, own_relay).await;
        });
    }
}

async fn handle_incoming(node: Arc<Node>, incoming: Incoming, own_relay: bool) -> Result<()> {
    let conn = incoming.await?;
    let handshake = async {
        let (send, mut recv) = conn.accept_bi().await?;
        let (token, name) = proto::read_hello(&mut recv).await?;
        anyhow::Ok((send, recv, token, name))
    };
    let (mut send, recv, token, name) = tokio::time::timeout(Duration::from_secs(10), handshake).await??;
    let id = conn.remote_id();
    let pass = node.share().and_then(|share| share.door.redeem(&token, id));
    let Some(guest) = node.friends.guest(pass.unwrap_or(token), name) else {
        conn.close(CLOSE_DENIED, b"denied");
        return Ok(());
    };
    let Some(share) = node.share() else {
        conn.close(CLOSE_OFFLINE, b"offline");
        return Ok(());
    };
    if let Some(code) = guest.refusal() {
        conn.close(code, b"");
        return Ok(());
    }
    // The welcome only follows once the host agrees. Until then nothing of the
    // stream is sent, and older viewers show that they are connecting.
    let browser = [web::ALPN, web::ALPN_1].contains(&conn.alpn());
    let visitor = Visitor { guest: guest.clone(), id, browser };
    let admitted = tokio::select! {
        admitted = share.door.enter(visitor, || share.repaint()) => admitted,
        _ = conn.closed() => return Ok(()),
    };
    // That may have taken a while.
    if share.is_closed() {
        conn.close(CLOSE_ENDED, b"ended");
        return Ok(());
    }
    if let Some(code) = guest.refusal().or((!admitted).then_some(CLOSE_PAUSED)) {
        conn.close(code, b"");
        return Ok(());
    }
    let own_name = node.name.lock().unwrap().clone();
    proto::write_welcome(&mut send, &own_name).await?;
    let offer = node.offer.lock().unwrap().clone();
    if let Some(relay) = offer
        && !own_relay
        && [ALPN, web::ALPN].contains(&conn.alpn())
    {
        send.write_all(&relay.message(&share.door.issue_pass(guest.token))).await?;
    }
    if browser {
        let fallback = if own_relay { Path::OwnRelay } else { Path::WebRelay };
        web::serve(share, conn, guest, send, recv, fallback).await;
    } else {
        let path = if own_relay { Path::OwnRelay } else { Path::Iroh };
        share.serve(conn, guest, send, recv, path).await;
    }
    Ok(())
}

/// Whether the active path runs through a relay, and its round-trip time.
pub fn path_info(conn: &Connection) -> (bool, u32) {
    let paths = conn.paths();
    let active = paths.iter().find(|p| p.is_selected());
    active.map_or((false, 0), |p| (p.is_relay(), p.rtt().as_millis() as u32))
}

/// Says goodbye to all peers so they notice right away.
pub fn close(rt: &tokio::runtime::Runtime, node: &Node) {
    node.set_share(None);
    let _ = rt.block_on(async {
        let through_relay = async {
            if let Some((_, ep)) = node.through_relay.lock().await.take() {
                ep.close().await;
            }
        };
        let all = async { tokio::join!(node.ep.close(), through_relay) };
        tokio::time::timeout(Duration::from_secs(1), all).await
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::endpoint::ConnectionError;

    #[test]
    fn the_identity_stays_but_not_the_old_common_code() {
        let mut cfg = Config::in_memory();
        // A new user starts without anybody.
        let (secret, friends) = load_identity(&mut cfg);
        assert!(friends.is_empty());
        let (again, friends) = load_identity(&mut cfg);
        assert!(again.to_bytes() == secret.to_bytes() && friends.is_empty());

        // From version 0.3, which had no list.
        let mut cfg = Config::in_memory();
        cfg.set("identity", to_hex(&[7; 48]));
        let (secret, friends) = load_identity(&mut cfg);
        assert!(secret.to_bytes() == [7; 32] && friends.is_empty());

        // Later ones had it in the list.
        let anna = Friend::new("Anna".into());
        let old = Friend { token: [7; 16], ..Friend::new("Alter gemeinsamer Code".into()) };
        friends::save(&mut cfg, &[old, anna.clone()]);
        let (secret, friends) = load_identity(&mut cfg);
        assert!(secret.to_bytes() == [7; 32] && friends == [anna]);
    }

    #[test]
    fn hosts_tell_viewers_about_their_relay() {
        let relay = OwnRelay::new("https://cast.example.com", " key ").unwrap();
        // One byte for the kind and two for the length come first.
        assert_eq!(OwnRelay::parse(&relay.message(&[7; 16])[3..]), Some((relay, [7; 16])));
        let pass = "07".repeat(16);
        let parse = |start: &str| OwnRelay::parse(format!("{start}\n{pass}").as_bytes());
        assert!(parse("https://cast.example.com/\n").unwrap().0.key.is_empty());
        for bad in ["http://192.168.0.1/\nkey", "https://cast.example.com", "nonsense\nkey", ""] {
            assert_eq!(parse(bad), None);
        }
        for bad in [&b"https://cast.example.com/\nkey"[..], b"https://cast.example.com/\nkey\n07", b"\xff\n\n"] {
            assert_eq!(OwnRelay::parse(bad), None);
        }
    }

    #[test]
    fn a_new_code_shuts_out_only_its_owner() {
        let rt = crate::runtime();
        let host = Node::for_test(&rt, "host");
        let mut friends = ["Anna", "Ben"].map(|name| Friend::new(name.into()));
        let change = |friends: &[Friend]| {
            host.friends.set(friends.to_vec());
            host.recheck();
        };
        change(&friends);
        let share = Share::for_test(rt.handle());
        host.set_share(Some(share.clone()));
        rt.block_on(async {
            let ep = Endpoint::bind(presets::Minimal).await.unwrap();
            // Returns whether there was a welcome, and what keeps the connection open.
            let join = async |friend: &Friend| {
                let conn = ep.connect(host.ep.addr(), ALPN).await.unwrap();
                let (mut send, mut recv) = conn.open_bi().await.unwrap();
                proto::write_hello(&mut send, &friend.token, "").await.unwrap();
                (proto::read_name(&mut recv).await.is_ok(), conn, (send, recv))
            };
            let closed =
                async |conn: &Connection| match tokio::time::timeout(Duration::from_secs(5), conn.closed()).await {
                    Ok(ConnectionError::ApplicationClosed(c)) => c.error_code,
                    other => panic!("{other:?}"),
                };
            let (anna, ben) = (join(&friends[0]).await, join(&friends[1]).await);
            assert!(anna.0 && ben.0);
            let old = friends[0].clone();
            friends[0].renew();
            change(&friends);
            assert_eq!(closed(&anna.1).await, CLOSE_DENIED);
            let again = join(&old).await;
            assert!(!again.0 && closed(&again.1).await == CLOSE_DENIED);
            assert!(join(&friends[0]).await.0);

            // Ben has not noticed any of this, but he may not watch any more.
            assert!(ben.1.close_reason().is_none());
            friends[1].watch = false;
            change(&friends);
            assert_eq!(closed(&ben.1).await, CLOSE_PAUSED);
            let again = join(&friends[1]).await;
            assert!(!again.0 && closed(&again.1).await == CLOSE_PAUSED);
            friends[1].watch = true;
            change(&friends);
            assert!(join(&friends[1]).await.0);
            ep.close().await;
        });
        host.set_share(None);
        share.wait_for_end();
    }

    #[test]
    fn new_devices_wait_for_the_host() {
        let rt = crate::runtime();
        let host = Node::for_test(&rt, "host");
        let friend = Friend { ask: true, ..Friend::new("Anna".into()) };
        host.friends.set(vec![friend.clone()]);
        let start = || {
            let share = Share::for_test(rt.handle());
            host.set_share(Some(share.clone()));
            share
        };
        let share = start();
        rt.block_on(async {
            // Everyone is a different device.
            let join = async |token: Token| {
                let ep = Endpoint::bind(presets::Minimal).await.unwrap();
                let conn = ep.connect(host.ep.addr(), ALPN).await.unwrap();
                let (mut send, mut recv) = conn.open_bi().await.unwrap();
                proto::write_hello(&mut send, &token, "").await.unwrap();
                let welcome = tokio::spawn(async move { proto::read_name(&mut recv).await.is_ok() });
                (welcome, conn, (send, ep))
            };
            let asked = async |share: &Share| {
                let question = async {
                    loop {
                        if let Some(v) = share.door.asking().pop() {
                            break v;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                };
                tokio::time::timeout(Duration::from_secs(5), question).await.expect("no question")
            };
            let code = async |conn: &Connection| match conn.closed().await {
                ConnectionError::ApplicationClosed(c) => c.error_code,
                other => panic!("{other:?}"),
            };

            let (welcome, conn, _keep1) = join(friend.token).await;
            let visitor = asked(&share).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(!welcome.is_finished() && share.viewers().is_empty() && !visitor.browser);
            share.door.answer(&visitor, true);
            assert!(welcome.await.unwrap() && conn.close_reason().is_none());

            let (welcome, conn, _keep2) = join(friend.token).await;
            share.door.answer(&asked(&share).await, false);
            assert!(!welcome.await.unwrap() && code(&conn).await == CLOSE_PAUSED);

            // Whoever is in may come back through the relay of the host.
            let (welcome, _conn, _keep) = join(share.door.issue_pass(friend.token)).await;
            assert!(welcome.await.unwrap() && share.door.asking().is_empty());

            // Without a window the answer is no, and the end of a stream is one, too.
            let old = share.door.issue_pass(friend.token);
            let (welcome, conn, _keep3) = join(friend.token).await;
            asked(&share).await;
            let next = start();
            assert!(!welcome.await.unwrap() && code(&conn).await == CLOSE_ENDED);
            let (welcome, conn, _keep4) = join(old).await;
            assert!(!welcome.await.unwrap() && code(&conn).await == CLOSE_DENIED);
            next.door.unattended();
            let (welcome, conn, _keep5) = join(friend.token).await;
            assert!(!welcome.await.unwrap() && code(&conn).await == CLOSE_PAUSED);
            host.set_share(None);
            next.wait_for_end();
        });
        share.wait_for_end();
    }

    /// The host for `ci/web-linux.sh`. Takes longer to answer than viewers wait for
    /// a relay, and they change the way in between.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs a relay and a viewer"]
    fn one_visit_is_one_question() {
        let rt = crate::runtime();
        let host = Node::for_test(&rt, "Testhost");
        let friend = Friend { ask: true, ..Friend::new("Anna".into()) };
        host.friends.set(vec![friend.clone()]);
        let env = |name| std::env::var(name).unwrap_or_default();
        host.set_page(Page { url: env("NATIVECAST_LOCAL_PAGE"), key: env("RELAY_KEY") });
        let share = Share::for_test(rt.handle());
        host.set_share(Some(share.clone()));
        println!("Code: {}", host.code(&friend));
        let mut questions = Vec::new();
        let (start, mut seen) = (std::time::Instant::now(), None);
        // Changing the way takes a moment.
        while seen.is_none_or(|at: std::time::Instant| at.elapsed() < Duration::from_secs(4)) {
            assert!(start.elapsed() < Duration::from_secs(55), "nobody came, questions: {}", questions.len());
            for visitor in share.door.asking() {
                if !questions.contains(&visitor.id) {
                    questions.push(visitor.id);
                    let share = share.clone();
                    rt.spawn(async move {
                        tokio::time::sleep(Duration::from_secs(6)).await;
                        assert!(share.viewers().is_empty(), "somebody came in without an answer");
                        share.door.answer(&visitor, true);
                    });
                }
            }
            if !share.viewers().is_empty() {
                seen = Some(std::time::Instant::now());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        println!("Fragen: {}", questions.len());
        host.set_share(None);
        share.wait_for_end();
        assert_eq!(questions.len(), 1);
    }

    #[test]
    fn viewers_in_browsers_are_gone_once_they_disconnect() {
        let rt = crate::runtime();
        let host = Node::for_test(&rt, "host");
        let share = Share::for_test(rt.handle());
        host.set_share(Some(share.clone()));
        let count = async |expected| {
            let reached = async {
                while share.viewers().len() != expected {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(5), reached).await.expect("Falsche Zahl von Zuschauern");
        };
        rt.block_on(async {
            let ep = Endpoint::bind(presets::Minimal).await.unwrap();
            // Several tasks notice the end, and the first one is up to chance.
            for _ in 0..12 {
                let conn = ep.connect(host.ep.addr(), web::ALPN).await.unwrap();
                let (mut send, mut recv) = conn.open_bi().await.unwrap();
                proto::write_hello(&mut send, &host.friends.list()[0].token, "").await.unwrap();
                proto::read_name(&mut recv).await.unwrap();
                // Goes without a direct connection.
                send.write_all(&proto::message(b'R', b"")).await.unwrap();
                count(1).await;
                conn.close(0u32.into(), b"");
                count(0).await;
            }
            ep.close().await;
        });
        host.set_share(None);
        share.wait_for_end();
    }
}
