//! Viewers in a web browser.
//!
//! Browsers cannot send plain UDP, so their iroh connection always runs through
//! a relay. It only carries the handshake: both sides use it to agree on a direct
//! WebRTC connection, and video and sound then take that one. Only if no direct
//! path exists does the relay carry them, too.
//!
//! The control stream is the same as for desktop viewers, with a few more kinds of
//! messages. On a direct connection every message in a data channel is a piece of a
//! packet, see [`Outgoing`].

use crate::{
    friends::Guest,
    media::AudioPacket,
    proto::{self, Wish},
    share::{self, Lane, Packets, Path, Share, Viewer},
};
use anyhow::{Context, Result, bail, ensure};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use std::{
    collections::VecDeque,
    net::{IpAddr, SocketAddr},
    pin::pin,
    sync::{Arc, atomic::Ordering::Relaxed},
    task::Poll,
    time::{Duration, Instant},
};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc,
    change::SdpOffer,
    channel::ChannelId,
    net::{Protocol, Receive},
};
use tokio::{
    net::UdpSocket,
    sync::mpsc,
    time::{sleep, sleep_until, timeout, timeout_at},
};

pub const ALPN: &[u8] = b"nativecast-web/2";
/// Up to version 0.3 there was a single picture, like in [`proto::ALPN_1`].
pub const ALPN_1: &[u8] = b"nativecast-web/1";

// Messages from the browser.
const OFFER: u8 = b'O';
const CANDIDATE: u8 = b'C';
const USE_RELAY: u8 = b'R';
const ROUND_TRIP: u8 = b'T';
const NAME: u8 = b'M';
// Messages to the browser.
const ANSWER: u8 = b'A';
const NO_DIRECT: u8 = b'N';

/// They only tell us our own public address. The page uses the same ones.
const STUN_SERVERS: [&str; 2] = ["stun.cloudflare.com:3478", "stun.l.google.com:19302"];

/// The most unacknowledged data, for video and sound together.
const SEND_BUFFER: usize = 1 << 20;
/// How much video may wait in there, on top of what is on its way. The rest stays
/// in the queue of the viewer, where it lowers the bitrate and can be discarded.
/// What is in the buffer has to arrive, so the picture would lag behind.
const BUFFERED: Duration = Duration::from_millis(100);
/// Longer round trips come from congestion, and more data would add to it.
const MAX_ROUND_TRIP: Duration = Duration::from_millis(300);
/// Connections start slowly. Over long distances that would look like congestion,
/// so the whole buffer may be used at first.
const START: Duration = Duration::from_millis(1500);
/// Each address costs both sides time to try.
const MAX_ADDRESSES: usize = 8;
/// All browsers accept messages of this size.
const CHUNK: usize = 32 << 10;

type Message = (u8, Vec<u8>);

/// Address that opens a stream in the browser, for a page made by `web/build.sh`.
pub fn link(page: &str, code: &impl std::fmt::Display) -> Option<String> {
    page_url(page).map(|page| format!("{page}/t/{code}"))
}

pub const APP_LINK: &str = "nativecast:";

/// Address that opens a stream in this program, if it is installed. The code is
/// not the first part, because that is too long for the name of a host.
pub fn app_link(code: &impl std::fmt::Display) -> String {
    format!("{APP_LINK}//watch/{code}")
}

/// Completes an address as typed by the user.
pub fn page_url(page: &str) -> Option<String> {
    let page = page.trim().trim_end_matches('/');
    let scheme = if page.contains("://") { "" } else { "https://" };
    (!page.is_empty()).then(|| format!("{scheme}{page}"))
}

/// Serves one authenticated browser until it disconnects.
/// `fallback` is used without a direct path.
pub async fn serve(
    share: Arc<Share>,
    conn: Connection,
    guest: Guest,
    mut send: SendStream,
    recv: RecvStream,
    fallback: Path,
) {
    let numbered = conn.alpn() == ALPN;
    let (tx, mut messages) = mpsc::channel(32);
    let direct = async {
        let peer = tokio::select! {
            peer = negotiate(&mut send, &mut messages) => peer?,
            _ = conn.closed() => return Ok(()),
        };
        if let Some(peer) = peer {
            let (viewer, audio) = share.join(&conn, guest.clone(), Path::WebDirect, numbered);
            let result = tokio::select! {
                r = peer.run(&share, &viewer, audio, &mut send, &mut messages) => r,
                _ = conn.closed() => Ok(Ended::Done),
            };
            if let Ended::Done = result? {
                return Ok(());
            }
        }
        let (viewer, audio) = share.join(&conn, guest.clone(), fallback, numbered);
        let control = async {
            while let Some((kind, content)) = messages.recv().await {
                if let Some(wish) = Wish::parse(kind, &content) {
                    share.wish(&viewer, wish);
                }
            }
        };
        share::serve_streams(&viewer, audio, &mut send, control).await;
        anyhow::Ok(())
    };
    // Can come at any time, also while the way for the stream is not clear yet.
    let rename = |new: &[u8]| share.rename(&guest, proto::clean_name(new));
    tokio::select! {
        r = direct => if let Err(e) = r { eprintln!("Web-Zuschauer: {e:#}") },
        _ = read_messages(recv, tx, rename) => {}
    }
    conn.close(0u32.into(), b"");
}

async fn read_messages(mut recv: RecvStream, out: mpsc::Sender<Message>, rename: impl Fn(&[u8])) -> Result<()> {
    loop {
        let (kind, content) = proto::read_message(&mut recv).await?;
        if kind == NAME {
            rename(&content);
            continue;
        }
        out.send((kind, content)).await?;
    }
}

async fn write_message(send: &mut SendStream, kind: u8, content: &[u8]) -> Result<()> {
    send.write_all(&proto::message(kind, content)).await?;
    Ok(())
}

/// Establishes a direct connection, or returns `None` if the browser gave up on it.
async fn negotiate(send: &mut SendStream, messages: &mut mpsc::Receiver<Message>) -> Result<Option<Peer>> {
    let mut peer: Option<Peer> = None;
    loop {
        let message = match &mut peer {
            Some(p) => tokio::select! {
                m = messages.recv() => m,
                r = p.connect() => {
                    // The browser notices a failure as well and asks for the relay.
                    match r {
                        Ok(()) => return Ok(peer),
                        Err(e) => eprintln!("Web-Zuschauer, direkte Verbindung: {e:#}"),
                    }
                    peer = None;
                    continue;
                }
            },
            None => messages.recv().await,
        };
        let Some((kind, body)) = message else { bail!("Verbindung getrennt") };
        let text = String::from_utf8_lossy(&body);
        match (kind, &mut peer) {
            (USE_RELAY, _) => {
                log_relay(&text);
                return Ok(None);
            }
            (OFFER, None) => match Peer::new(&text).await {
                Ok((p, answer)) => {
                    write_message(send, ANSWER, answer.as_bytes()).await?;
                    peer = Some(p);
                }
                Err(e) => {
                    eprintln!("Web-Zuschauer, direkte Verbindung: {e:#}");
                    write_message(send, NO_DIRECT, b"").await?;
                }
            },
            // Browsers hide local addresses behind names that only they know.
            // Those connections still work, because the browser calls first.
            (CANDIDATE, Some(p)) => {
                if let Ok(c) = Candidate::from_sdp_string(&text) {
                    p.call(c)?;
                }
            }
            _ => {}
        }
    }
}

fn log_relay(reason: &str) {
    let reason = if reason.is_empty() { "ohne Angabe" } else { reason };
    eprintln!("Web-Zuschauer, keine direkte Verbindung: {reason}");
}

/// Why a direct connection is not used any more.
enum Ended {
    Done,
    /// The browser gave up on it just before it was ready.
    WantsRelay,
}

struct Datagram {
    data: Vec<u8>,
    source: SocketAddr,
    destination: SocketAddr,
}

struct Socket {
    addr: SocketAddr,
    udp: Arc<UdpSocket>,
}

/// A picture on its way to the browser.
struct Sending {
    lane: Arc<Lane>,
    packets: Packets,
    out: Outgoing,
    /// After an overflow everything up to the next epoch is discarded.
    discarding: bool,
}

/// The host's end of a WebRTC connection with one data channel for all pictures
/// and one for the sound.
struct Peer {
    rtc: Rtc,
    sockets: Vec<Socket>,
    incoming: mpsc::Receiver<Datagram>,
    /// Ends the tasks that read from the sockets.
    _readers: tokio::task::JoinSet<()>,
    video: Option<ChannelId>,
    audio: Option<ChannelId>,
}

impl Peer {
    async fn new(offer: &str) -> Result<(Self, String)> {
        let offer = SdpOffer::from_sdp_string(offer).context("Angebot unlesbar")?;
        let mut rtc = Rtc::builder().set_sctp_max_buffered_amount(SEND_BUFFER).build(Instant::now());
        let sockets = local_sockets().await;
        ensure!(!sockets.is_empty(), "keine Netzwerkadresse");
        for s in &sockets {
            rtc.add_local_candidate(Candidate::host(s.addr, "udp")?);
        }
        for (public, base) in public_addresses(&sockets).await {
            rtc.add_local_candidate(Candidate::server_reflexive(public, base, "udp")?);
        }
        let answer = rtc.sdp_api().accept_offer(offer)?.to_sdp_string();

        let (tx, incoming) = mpsc::channel(256);
        let mut readers = tokio::task::JoinSet::new();
        for s in &sockets {
            let (udp, destination, tx) = (s.udp.clone(), s.addr, tx.clone());
            readers.spawn(async move {
                let mut buf = [0; 2048];
                loop {
                    // Windows reports unreachable peers as errors here.
                    let Ok((n, source)) = udp.recv_from(&mut buf).await else {
                        sleep(Duration::from_millis(5)).await;
                        continue;
                    };
                    if tx.send(Datagram { data: buf[..n].to_vec(), source, destination }).await.is_err() {
                        break;
                    }
                }
            });
        }
        Ok((Self { rtc, sockets, incoming, _readers: readers, video: None, audio: None }, answer))
    }

    /// Starts trying an address of the browser. Routers only let its packets in
    /// after we sent some there.
    fn call(&mut self, address: Candidate) -> Result<()> {
        self.rtc.add_remote_candidate(address);
        self.rtc.handle_input(Input::Timeout(Instant::now()))?;
        Ok(())
    }

    /// Sends what is due and returns when to call again.
    async fn poll(&mut self) -> Result<Instant> {
        loop {
            ensure!(self.rtc.is_alive(), "Verbindung beendet");
            match self.rtc.poll_output()? {
                Output::Timeout(t) => return Ok(t),
                Output::Transmit(t) => {
                    if let Some(s) = self.sockets.iter().find(|s| s.addr == t.source) {
                        let _ = s.udp.send_to(&t.contents, t.destination).await;
                    }
                }
                Output::Event(Event::ChannelOpen(id, label)) => match label.as_str() {
                    "video" => self.video = Some(id),
                    "audio" => self.audio = Some(id),
                    _ => {}
                },
                Output::Event(Event::ChannelClose(_)) => bail!("Verbindung beendet"),
                Output::Event(Event::IceConnectionStateChange(IceConnectionState::Disconnected)) => {
                    bail!("Verbindung verloren")
                }
                Output::Event(_) => {}
            }
        }
    }

    fn receive(&mut self, d: Datagram) -> Result<()> {
        let Ok(contents) = d.data.as_slice().try_into() else { return Ok(()) };
        let receive = Receive { proto: Protocol::Udp, source: d.source, destination: d.destination, contents };
        self.rtc.handle_input(Input::Receive(Instant::now(), receive))?;
        Ok(())
    }

    /// Waits for network data or the given time. Can be cancelled at any time.
    async fn step(&mut self, due: Instant) -> Result<()> {
        tokio::select! {
            d = self.incoming.recv() => self.receive(d.context("Netzwerk beendet")?),
            _ = sleep_until(due.into()) => Ok(self.rtc.handle_input(Input::Timeout(Instant::now()))?),
        }
    }

    async fn connect(&mut self) -> Result<()> {
        while self.video.is_none() || self.audio.is_none() {
            let due = self.poll().await?;
            self.step(due).await?;
        }
        Ok(())
    }

    async fn run(
        mut self,
        share: &Share,
        viewer: &Viewer,
        mut audio: mpsc::Receiver<AudioPacket>,
        send: &mut SendStream,
        messages: &mut mpsc::Receiver<Message>,
    ) -> Result<Ended> {
        let (video_channel, audio_channel) = (self.video.context("Kanal fehlt")?, self.audio.context("Kanal fehlt")?);
        let mut audio_out = Outgoing::new(None);
        // The one that has waited longest comes first.
        let mut pictures: VecDeque<Sending> = VecDeque::new();
        let started = Instant::now();
        // Not every browser tells it.
        let mut round_trip = MAX_ROUND_TRIP;
        loop {
            for p in &mut pictures {
                if pin!(p.lane.abort_epoch.notified()).enable() {
                    p.out.clear();
                    p.discarding = true;
                }
            }
            let mut sent = false;
            while audio_out.write(&mut self.rtc, audio_channel, SEND_BUFFER)? {
                sent = true;
            }
            let video_limit = if started.elapsed() < START {
                SEND_BUFFER
            } else {
                video_buffer(share.bitrate() as f64 * viewer.watched() as f64, round_trip)
            };
            // Piece by piece in turn, so that a large packet does not hold up the other pictures.
            let mut idle = 0;
            while idle < pictures.len() {
                let more = pictures[0].out.write(&mut self.rtc, video_channel, video_limit)?;
                idle = if more { 0 } else { idle + 1 };
                sent |= more;
                pictures.rotate_left(1);
            }
            let due = self.poll().await?;
            if sent {
                // Sending may have made room for more.
                self.rtc.handle_input(Input::Timeout(Instant::now()))?;
            }
            let next = std::future::poll_fn(|cx| {
                for (i, p) in pictures.iter_mut().enumerate().filter(|(_, p)| p.out.is_empty()) {
                    if let Poll::Ready(packet) = p.packets.poll_recv(cx) {
                        return Poll::Ready((i, packet));
                    }
                }
                Poll::Pending
            });
            tokio::select! {
                r = self.step(due) => r?,
                p = audio.recv(), if audio_out.is_empty() => {
                    let p = p.context("Stream beendet")?;
                    audio_out.set(p.pts_us, p.sound, p.data);
                }
                (i, packet) = next => {
                    let (packet, new_epoch) = packet.context("Stream beendet")?;
                    let p = &mut pictures[i];
                    p.discarding &= !new_epoch;
                    if !p.discarding {
                        p.out.set(packet.pts_us, packet.key as u8, packet.data);
                    }
                }
                // Also right after joining.
                _ = viewer.changed.notified() => {
                    let lanes = viewer.lanes();
                    if viewer.numbered {
                        write_message(send, proto::PICTURES, viewer.pictures_text().as_bytes()).await?;
                        write_message(send, proto::SOUNDS, viewer.sounds_text().as_bytes()).await?;
                    }
                    pictures.retain(|p| lanes.iter().any(|l| Arc::ptr_eq(l, &p.lane)));
                    for lane in lanes {
                        if let Some(packets) = lane.take_packets() {
                            let out = Outgoing::new(viewer.numbered.then_some(lane.picture));
                            pictures.push_back(Sending { lane, packets, out, discarding: false });
                        }
                    }
                }
                m = messages.recv() => match m.context("Verbindung getrennt")? {
                    (ROUND_TRIP, content) => {
                        let ms = String::from_utf8_lossy(&content).parse().unwrap_or(0);
                        viewer.direct_rtt.store(ms, Relaxed);
                        round_trip = Duration::from_millis(ms.into());
                    }
                    (USE_RELAY, reason) => {
                        log_relay(&String::from_utf8_lossy(&reason));
                        return Ok(Ended::WantsRelay);
                    }
                    (kind, content) => {
                        if let Some(wish) = Wish::parse(kind, &content) {
                            share.wish(viewer, wish);
                        }
                    }
                },
            }
        }
    }
}

/// How many bytes of video may wait for a confirmation from the browser.
/// `bitrate` is the one of all its pictures together.
fn video_buffer(bitrate: f64, round_trip: Duration) -> usize {
    let time = BUFFERED + round_trip.min(MAX_ROUND_TRIP);
    ((bitrate / 8.0 * time.as_secs_f64()) as usize).min(SEND_BUFFER)
}

/// One media packet on its way into a data channel, cut into messages. The first
/// byte of each message tells whether a new packet starts there. For video the
/// number of the picture follows, unless the page only knows one.
struct Outgoing {
    picture: Option<u8>,
    head: Option<[u8; 13]>,
    data: bytes::Bytes,
}

impl Outgoing {
    fn new(picture: Option<u8>) -> Self {
        Self { picture, head: None, data: bytes::Bytes::new() }
    }

    fn clear(&mut self) {
        *self = Self::new(self.picture);
    }

    fn set(&mut self, pts_us: u64, mark: u8, data: bytes::Bytes) {
        self.head = Some(proto::media_header(pts_us, mark, data.len()));
        self.data = data;
    }

    fn is_empty(&self) -> bool {
        self.head.is_none() && self.data.is_empty()
    }

    /// Hands over the next message, unless `limit` bytes wait for a confirmation.
    /// Returns whether there was one.
    fn write(&mut self, rtc: &mut Rtc, channel: ChannelId, limit: usize) -> Result<bool> {
        if self.is_empty() {
            return Ok(false);
        }
        let mut channel = rtc.channel(channel).context("Kanal geschlossen")?;
        if channel.buffered_amount() >= limit {
            return Ok(false);
        }
        let mut m = vec![self.head.is_some() as u8];
        m.extend(self.picture);
        m.extend(self.head.iter().flatten());
        let n = self.data.len().min(CHUNK - m.len());
        m.extend_from_slice(&self.data[..n]);
        if !channel.write(true, &m)? {
            return Ok(false);
        }
        self.head = None;
        let _ = self.data.split_to(n);
        Ok(true)
    }
}

/// One socket for each address that a viewer might reach.
async fn local_sockets() -> Vec<Socket> {
    let mut addresses: Vec<IpAddr> = Vec::new();
    // The ones that lead to the internet come first.
    for target in ["1.1.1.1:53", "[2606:4700:4700::1111]:53"] {
        addresses.extend(route_source(target.parse().unwrap()));
    }
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        let ip = i.ip();
        let link_local = matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local());
        if !ip.is_loopback() && !link_local && !is_virtual(&i.name) && !addresses.contains(&ip) {
            addresses.push(ip);
        }
    }
    let mut sockets = Vec::new();
    for ip in addresses.into_iter().take(MAX_ADDRESSES) {
        // Fails for addresses that are not usable right now.
        if let Ok(udp) = UdpSocket::bind((ip, 0)).await
            && let Ok(addr) = udp.local_addr()
        {
            sockets.push(Socket { addr, udp: Arc::new(udp) });
        }
    }
    sockets
}

/// Own address for packets to `target`. Sends nothing.
fn route_source(target: SocketAddr) -> Option<IpAddr> {
    let any: IpAddr = if target.is_ipv4() { [0; 4].into() } else { [0; 16].into() };
    let socket = std::net::UdpSocket::bind((any, 0)).ok()?;
    socket.connect(target).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// Networks of containers and virtual machines on this computer. There can be
/// dozens, and trying them all takes longer than viewers wait.
fn is_virtual(interface: &str) -> bool {
    let known = ["docker", "br-", "veth", "virbr", "vEthernet", "VMware", "VirtualBox"];
    known.iter().any(|n| interface.starts_with(n))
        || (cfg!(target_os = "linux") && std::path::Path::new("/sys/class/net").join(interface).join("bridge").exists())
}

/// Asks how the sockets appear on the internet: (public address, own address).
async fn public_addresses(sockets: &[Socket]) -> Vec<(SocketAddr, SocketAddr)> {
    let lookup = |name| timeout(Duration::from_millis(800), tokio::net::lookup_host(name));
    let (a, b) = tokio::join!(lookup(STUN_SERVERS[0]), lookup(STUN_SERVERS[1]));
    let servers: Vec<SocketAddr> = [a, b].into_iter().flatten().flatten().flatten().collect();
    let mut queries = tokio::task::JoinSet::new();
    for s in sockets {
        let (udp, own) = (s.udp.clone(), s.addr);
        let servers: Vec<_> = servers.iter().copied().filter(|a| a.is_ipv4() == own.is_ipv4()).collect();
        queries.spawn(async move { Some((stun_query(&udp, &servers).await?, own)) });
    }
    let mut found = Vec::new();
    let mut deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while let Ok(Some(result)) = timeout_at(deadline, queries.join_next()).await {
        if let Ok(Some((public, own))) = result {
            // Virtual networks never answer, so do not wait for all.
            deadline = deadline.min(tokio::time::Instant::now() + Duration::from_millis(150));
            if public != own {
                found.push((public, own));
            }
        }
    }
    // The sockets are read by somebody else from now on.
    queries.shutdown().await;
    found
}

async fn stun_query(udp: &UdpSocket, servers: &[SocketAddr]) -> Option<SocketAddr> {
    let mut id = [0; 12];
    id.copy_from_slice(&iroh::SecretKey::generate().to_bytes()[..12]);
    let mut buf = [0; 512];
    for _ in 0..3 {
        for server in servers {
            let _ = udp.send_to(&stun_request(&id), server).await;
        }
        let answer = async {
            loop {
                let (n, from) = udp.recv_from(&mut buf).await.ok()?;
                if let Some(addr) = stun_answer(&buf[..n], &id).filter(|_| servers.contains(&from)) {
                    return Some(addr);
                }
            }
        };
        if let Ok(Some(addr)) = timeout(Duration::from_millis(300), answer).await {
            return Some(addr);
        }
    }
    None
}

const STUN_COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];

fn stun_request(id: &[u8; 12]) -> Vec<u8> {
    [&[0, 1, 0, 0][..], &STUN_COOKIE, id].concat()
}

/// Reads the address from a STUN response (RFC 8489, XOR-MAPPED-ADDRESS).
fn stun_answer(m: &[u8], id: &[u8; 12]) -> Option<SocketAddr> {
    if m.get(..2)? != [1, 1] || m.get(4..8)? != STUN_COOKIE || m.get(8..20)? != id {
        return None;
    }
    let mask = &m[4..20];
    let mut rest = m.get(20..)?;
    loop {
        let len = u16::from_be_bytes(rest.get(2..4)?.try_into().ok()?) as usize;
        let value = rest.get(4..4 + len)?;
        if rest[..2] == [0, 0x20] {
            let port = u16::from_be_bytes(value.get(2..4)?.try_into().ok()?) ^ 0x2112;
            let ip: Vec<u8> = value.get(4..)?.iter().zip(mask).map(|(a, b)| a ^ b).collect();
            return match value[1] {
                1 => Some((<[u8; 4]>::try_from(ip).ok()?, port).into()),
                2 => Some((<[u8; 16]>::try_from(ip).ok()?, port).into()),
                _ => None,
            };
        }
        rest = rest.get(4 + len.next_multiple_of(4)..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_accept_sloppy_addresses() {
        let code = proto::ShareCode { id: iroh::SecretKey::from_bytes(&[7; 32]).public(), token: [1; 16] };
        let expected = Some(format!("https://cast.example.com/t/{code}"));
        assert_eq!(link(" cast.example.com/ ", &code), expected);
        assert_eq!(link("https://cast.example.com", &code), expected);
        assert_eq!(link("  ", &code), None);
    }

    #[test]
    fn buffered_video_follows_the_bitrate_and_the_distance() {
        let ms = Duration::from_millis;
        assert_eq!(video_buffer(8e6, ms(0)), 100_000);
        assert_eq!(video_buffer(4e6, ms(0)), 50_000);
        // Data on its way is not waiting.
        assert_eq!(video_buffer(8e6, ms(150)), 250_000);
        // Congestion must not allow for more and more.
        assert_eq!(video_buffer(8e6, ms(5000)), 400_000);
        assert_eq!(video_buffer(200e6, ms(300)), SEND_BUFFER);
    }

    #[tokio::test]
    async fn host_calls_the_browser_first() {
        let Some(own) = local_sockets().await.first().map(|s| s.addr.ip()) else { return };
        let browser = UdpSocket::bind((own, 0)).await.unwrap();
        let mut rtc = Rtc::new(Instant::now());
        let mut api = rtc.sdp_api();
        api.add_channel("video".into());
        let (offer, _pending) = api.apply().unwrap();
        let (mut peer, _) = Peer::new(&offer.to_sdp_string()).await.unwrap();
        peer.call(Candidate::host(browser.local_addr().unwrap(), "udp").unwrap()).unwrap();
        let mut buf = [0; 2048];
        tokio::select! {
            _ = peer.connect() => panic!("nobody answered"),
            r = timeout(Duration::from_secs(3), browser.recv_from(&mut buf)) => assert!(r.is_ok()),
        }
    }

    /// Without a page: speaks the protocol of the browser over the relay path.
    #[cfg(target_os = "linux")]
    #[test]
    fn viewers_change_their_name_while_watching() {
        use crate::net::Node;
        let rt = crate::runtime();
        let host = Node::for_test(&rt, "host");
        let share = Share::for_test(rt.handle());
        host.set_share(Some(share.clone()));
        let named = async |name: &str| {
            let shown = || share.viewers().iter().map(|v| v.name.clone()).collect::<Vec<_>>();
            let start = Instant::now();
            while shown() != [name] {
                assert!(start.elapsed() < Duration::from_secs(10), "{:?} instead of {name}", shown());
                sleep(Duration::from_millis(20)).await;
            }
        };
        rt.block_on(async {
            let ep = iroh::Endpoint::bind(iroh::endpoint::presets::Minimal).await.unwrap();
            let conn = ep.connect(host.ep.addr(), ALPN).await.unwrap();
            let (mut send, mut recv) = conn.open_bi().await.unwrap();
            proto::write_hello(&mut send, &host.first_code().token, "").await.unwrap();
            assert_eq!(proto::read_name(&mut recv).await.unwrap(), "host");
            // This one comes before the way for the stream is clear.
            write_message(&mut send, NAME, "Früh".as_bytes()).await.unwrap();
            write_message(&mut send, USE_RELAY, b"Test").await.unwrap();
            named("Kim („Früh“)").await;
            write_message(&mut send, NAME, "Kim\n".as_bytes()).await.unwrap();
            named("Kim").await;
            write_message(&mut send, NAME, "Jo".as_bytes()).await.unwrap();
            named("Kim („Jo“)").await;
            write_message(&mut send, NAME, b" ").await.unwrap();
            named("Kim").await;
            conn.close(0u32.into(), b"");
            ep.close().await;
        });
        host.set_share(None);
        share.wait_for_end();
    }

    #[test]
    fn stun_answers_are_understood() {
        // Test vectors from RFC 5769, shortened to the address.
        let id = [0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae];
        let head = |len: u8| [&[1, 1, 0, len][..], &STUN_COOKIE, &id].concat();
        // An unknown attribute with padding comes first.
        let v4 = [
            &head(20)[..],
            &[0x80, 0x22, 0, 3, 1, 2, 3, 0],
            &[0, 0x20, 0, 8, 0, 1, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43],
        ];
        assert_eq!(stun_answer(&v4.concat(), &id), Some("192.0.2.1:32853".parse().unwrap()));
        let v6 = [
            0, 0x20, 0, 20, 0, 2, 0xa1, 0x47, 0x01, 0x13, 0xa9, 0xfa, 0xa5, 0xd3, 0xf1, 0x79, 0xbc, 0x25, 0xf4, 0xb5,
            0xbe, 0xd2, 0xb9, 0xd9,
        ];
        let v6 = [&head(24)[..], &v6].concat();
        assert_eq!(stun_answer(&v6, &id), Some("[2001:db8:1234:5678:11:2233:4455:6677]:32853".parse().unwrap()));
        assert_eq!(stun_answer(&v6, &[0; 12]), None);
        assert!((0..v6.len()).all(|n| stun_answer(&v6[..n], &id).is_none()));
    }
}
