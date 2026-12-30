//! The part of the web viewer that needs iroh: finds the host by its share code
//! and carries messages between it and the page. The TypeScript in `web/src` does the rest.

#[path = "../../../src/proto.rs"]
#[allow(dead_code)]
mod proto;
#[path = "../../../src/short.rs"]
mod short;
#[path = "../../../src/sync.rs"]
#[allow(dead_code)]
mod sync;

use iroh::{
    Endpoint, EndpointAddr, RelayConfig, RelayMap, RelayMode, RelayUrl,
    address_lookup::PkarrRelayClient,
    endpoint::{
        ApplicationClose, ConnectOptions, Connection, ConnectionError, QuicTransportConfig, RecvStream, SendStream,
        presets,
    },
};
use js_sys::{Function, Uint8Array};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    time::Duration,
};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;

const ALPN: &[u8] = b"nativecast-web/2";
/// Up to version 0.3 hosts had a single picture.
const ALPN_1: &[u8] = b"nativecast-web/1";

/// Data on its way through a relay. The public ones carry a few hundred kbit/s,
/// so more than this would only pile up and delay the stream by seconds.
const PUBLIC_WINDOW: u32 = 60_000;
const OWN_WINDOW: u32 = 4_000_000;

/// Errors are keywords, `app.ts` has the texts for them.
fn reason(conn: &Connection) -> &'static str {
    match conn.close_reason() {
        Some(ConnectionError::ApplicationClosed(ApplicationClose { error_code, .. })) => match u64::from(error_code) {
            1 => "denied",
            2 => "offline",
            3 => "ended",
            4 => "paused",
            _ => "lost",
        },
        _ => "lost",
    }
}

/// Whether the host does not know web viewers yet (TLS alert 120).
fn is_outdated(error: &dyn std::fmt::Debug) -> bool {
    format!("{error:?}").contains("error 120:")
}

#[wasm_bindgen(js_name = isValidCode)]
pub fn is_valid_code(code: &str) -> bool {
    code.parse::<short::Invite>().is_ok()
}

/// Looks up the whole code if it is a short one.
#[wasm_bindgen(js_name = findCode)]
pub async fn find_code(code: &str) -> Result<String, JsValue> {
    match code.parse().map_err(|_| "invalid")? {
        short::Invite::Full(code) => Ok(code.to_string()),
        short::Invite::Short(code) => {
            let directory = PkarrRelayClient::new(short::DIRECTORY.parse().map_err(|_| "invalid")?);
            let found = short::find(&directory, &code).await.map_err(|e| {
                web_sys::console::warn_1(&format!("{e:?}").into());
                "unknown"
            })?;
            Ok(found.to_string())
        }
    }
}

/// This browser's end of all connections.
#[wasm_bindgen]
pub struct Client {
    ep: Endpoint,
    /// The relay to use, or none to look the host up.
    relay: Option<RelayUrl>,
}

#[wasm_bindgen]
impl Client {
    /// Uses the relay with the given address, or the public ones. Some want a key.
    pub async fn start(relay: Option<String>, key: Option<String>) -> Result<Client, JsError> {
        let relay = relay.map(|url| url.parse::<RelayUrl>()).transpose()?;
        let window = if relay.is_some() { OWN_WINDOW } else { PUBLIC_WINDOW };
        let transport = QuicTransportConfig::builder()
            .receive_window(window.into())
            .max_idle_timeout(Some(Duration::from_secs(10).try_into()?))
            .keep_alive_interval(Duration::from_secs(2))
            .build();
        let builder = match &relay {
            Some(url) => {
                let config = RelayConfig::new(url.clone(), None);
                let config = key.into_iter().fold(config, |c, key| c.with_auth_token(key));
                Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Custom(RelayMap::from_iter([config])))
            }
            None => Endpoint::builder(presets::N0),
        };
        let ep = builder.transport_config(transport).bind().await.map_err(|e| JsError::new(&format!("{e:#}")))?;
        Ok(Self { ep, relay })
    }

    /// Calls the host and introduces itself. A pass from an earlier connection
    /// replaces the secret in the code. `reached()` tells whether to go on, before
    /// the host hears who is there. Its answer can take a while, if it asks somebody.
    pub async fn connect(
        &self,
        code: &str,
        name: &str,
        pass: Option<String>,
        reached: Function,
    ) -> Result<Session, JsValue> {
        let mut code: proto::ShareCode = code.parse().map_err(|_| "invalid")?;
        if let Some(pass) = pass {
            code.token = parse_pass(&pass).ok_or("denied")?;
        }
        let mut address = EndpointAddr::new(code.id);
        if let Some(relay) = &self.relay {
            address = address.with_relay_url(relay.clone());
        }
        let explain = |e: &dyn std::fmt::Debug| {
            web_sys::console::warn_1(&format!("{e:?}").into());
            if is_outdated(e) { "outdated" } else { "unreachable" }
        };
        let options = ConnectOptions::new().with_additional_alpns(vec![ALPN_1.to_vec()]);
        let connecting = self.ep.connect_with_opts(address, ALPN, options).await.map_err(|e| explain(&e))?;
        let conn = connecting.await.map_err(|e| explain(&e))?;
        if !reached.call0(&JsValue::NULL)?.is_truthy() {
            conn.close(0u32.into(), b"");
            return Err("unreachable".into());
        }
        let hello = async {
            let (mut send, mut recv) = conn.open_bi().await?;
            proto::write_hello(&mut send, &code.token, name).await?;
            let host_name = proto::read_name(&mut recv).await?;
            anyhow::Ok((send, recv, host_name))
        };
        match hello.await {
            Ok((send, recv, host_name)) => {
                Ok(Session { conn, send: Rc::new(RefCell::new(Some(send))), recv: RefCell::new(Some(recv)), host_name })
            }
            Err(_) => Err(reason(&conn).into()),
        }
    }
}

/// Reads a pass as the host writes it, see [`proto::OWN_RELAY`].
fn parse_pass(hex: &str) -> Option<proto::Token> {
    let bytes = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok());
    bytes.collect::<Option<Vec<_>>>()?.try_into().ok()
}

/// A connection to one host, always through a relay.
#[wasm_bindgen]
pub struct Session {
    conn: Connection,
    send: Rc<RefCell<Option<SendStream>>>,
    recv: RefCell<Option<RecvStream>>,
    host_name: String,
}

#[wasm_bindgen]
impl Session {
    #[wasm_bindgen(getter, js_name = hostName)]
    pub fn host_name(&self) -> String {
        self.host_name.clone()
    }

    /// Whether the host can have several pictures and tells them apart by numbers.
    #[wasm_bindgen(getter)]
    pub fn numbered(&self) -> bool {
        self.conn.alpn() == ALPN
    }

    /// Sends control messages, one after the other. Wait for the previous one.
    pub async fn send(&self, kind: char, body: &[u8]) -> Result<(), JsValue> {
        let Some(mut stream) = self.send.borrow_mut().take() else { return Err("busy".into()) };
        let result = stream.write_all(&proto::message(kind as u8, body)).await;
        *self.send.borrow_mut() = Some(stream);
        result.map_err(|_| "lost".into())
    }

    /// Calls `on_message(kind, body)` for everything the host says.
    pub fn listen(&self, on_message: Function) {
        let Some(mut recv) = self.recv.borrow_mut().take() else { return };
        spawn_local(async move {
            while let Ok((kind, body)) = proto::read_message(&mut recv).await {
                let kind = (kind as char).to_string();
                let _ = on_message.call2(&JsValue::NULL, &kind.into(), &String::from_utf8_lossy(&body).as_ref().into());
            }
        });
    }

    /// Calls `on_packet(picture, pts_us, mark, data)` for media sent through the relay.
    /// `picture` is a number, or null for sound. `mark` is not 0 for keyframes, and tells sounds apart.
    pub fn receive(&self, on_packet: Function) {
        let (conn, numbered) = (self.conn.clone(), self.numbered());
        spawn_local(async move {
            // The streams of a picture follow each other, but several pictures go on side by side.
            let waiting: Rc<RefCell<HashMap<u8, VecDeque<RecvStream>>>> = Default::default();
            while let Ok(mut stream) = conn.accept_uni().await {
                let (mut kind, mut number) = ([0u8], [0u8]);
                if stream.read_exact(&mut kind).await.is_err() {
                    continue;
                }
                match kind[0] {
                    proto::STREAM_AUDIO => spawn_local(read_stream(stream, None, on_packet.clone())),
                    proto::STREAM_VIDEO => {
                        if numbered && stream.read_exact(&mut number).await.is_err() {
                            continue;
                        }
                        let picture = number[0];
                        let is_read = waiting.borrow().contains_key(&picture);
                        waiting.borrow_mut().entry(picture).or_default().push_back(stream);
                        if !is_read {
                            spawn_local(read_picture(waiting.clone(), picture, on_packet.clone()));
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    /// Waits for the end of the connection and tells why.
    pub async fn closed(&self) -> String {
        let conn = self.conn.clone();
        conn.closed().await;
        reason(&conn).into()
    }

    pub fn close(&self) {
        self.conn.close(0u32.into(), b"");
    }

    /// Round-trip time through the relay in ms.
    #[wasm_bindgen(getter)]
    pub fn rtt(&self) -> f64 {
        let paths = self.conn.paths();
        paths.iter().find(|p| p.is_selected()).map_or(0.0, |p| p.rtt().as_secs_f64() * 1000.0)
    }
}

/// Reads streams in their order until none is waiting any more.
async fn read_picture(waiting: Rc<RefCell<HashMap<u8, VecDeque<RecvStream>>>>, picture: u8, on_packet: Function) {
    loop {
        let next = waiting.borrow_mut().get_mut(&picture).and_then(VecDeque::pop_front);
        let Some(stream) = next else { break };
        read_stream(stream, Some(picture), on_packet.clone()).await;
    }
    waiting.borrow_mut().remove(&picture);
}

async fn read_stream(mut stream: RecvStream, picture: Option<u8>, on_packet: Function) {
    let kind = if picture.is_some() { proto::STREAM_VIDEO } else { proto::STREAM_AUDIO };
    while let Ok(Some((pts_us, mark, data))) = proto::read_media(&mut stream, kind).await {
        let args = js_sys::Array::of4(
            &picture.map_or(JsValue::NULL, JsValue::from),
            &(pts_us as f64).into(),
            &mark.into(),
            &Uint8Array::from(data.as_ref()).into(),
        );
        let _ = on_packet.apply(&JsValue::NULL, &args);
    }
}

const MIN_DELAY: i64 = 150_000;

/// Decides when to present what, like the desktop viewer. Times are in µs.
#[wasm_bindgen]
pub struct Clock(sync::PlayClock);

#[wasm_bindgen]
impl Clock {
    #[wasm_bindgen(constructor)]
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(sync::PlayClock::new(MIN_DELAY))
    }

    /// Starts over, which gives up a delay that is not needed any more.
    pub fn reset(&mut self) {
        self.0 = sync::PlayClock::new(MIN_DELAY);
    }

    pub fn arrived(&self, pts_us: f64, now_us: f64) {
        self.0.on_arrival(pts_us as u64, now_us as u64);
    }

    pub fn due(&self, pts_us: f64) -> Option<f64> {
        self.0.due(pts_us as u64).map(|t| t as f64)
    }

    #[wasm_bindgen(getter, js_name = delayMs)]
    pub fn delay_ms(&self) -> u32 {
        self.0.delay_ms()
    }
}
