//! Wire format and share codes.
//!
//! A viewer opens one bidirectional stream and sends a hello containing the
//! secret from the share code. The host answers with its name. From then on both
//! directions are sequences of messages: kind, length (u32) and content.
//!
//! The host lists its pictures there and opens unidirectional streams: one
//! long-lived audio stream and for every picture one video stream per "epoch".
//! When a viewer falls behind, the host resets the current video stream and
//! continues with a fresh one that starts at a keyframe.

use anyhow::{Context, Result, bail, ensure};
use bytes::{BufMut, Bytes, BytesMut};
use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};

pub const ALPN: &[u8] = b"nativecast/2";
/// Up to version 0.3 there was a single picture and no list. Its number is
/// missing everywhere, and 0 here. Messages came without a length and only from
/// the viewer.
pub const ALPN_1: &[u8] = b"nativecast/1";
/// Followed by the number of the picture.
pub const STREAM_VIDEO: u8 = 1;
pub const STREAM_AUDIO: u8 = 2;
/// The host's pictures, sent again after every change. See [`pictures_text`].
pub const PICTURES: u8 = b'P';
/// The host's own relay, for viewers without a direct way: address, key and a pass
/// in hex, each in a line. The pass is used once instead of the token, because
/// the viewer looks like a different device there. Older viewers ignore it.
pub const OWN_RELAY: u8 = b'Y';
/// The host's sounds if there is more than one, see [`sounds_text`]. Viewers
/// answer with the numbers of those they want to hear. Whoever never does that,
/// like older ones, gets a single sound with the number 0. Up to version 0.6 the
/// host's only sound has the number 1.
pub const SOUNDS: u8 = b'S';
/// Contains the number of the picture.
const KEYFRAME: u8 = b'K';
/// Contains the number of the picture and the largest useful width and height as
/// u16, little endian. Up to version 0.2 hosts read on byte by byte and find
/// nothing, or at worst send one more keyframe.
const SIZE: u8 = b'L';

const MAX_MESSAGE: usize = 64 << 10;
const MAX_VIDEO_PACKET: usize = 16 << 20;
const MAX_AUDIO_PACKET: usize = 4096;
const MEDIA_HEADER: usize = 13;

pub type Token = [u8; 16];

/// Everything a viewer needs to join: who to call and proof of invitation.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ShareCode {
    pub id: EndpointId,
    pub token: Token,
}

const PREFIX: &str = "nc1";
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

impl std::fmt::Display for ShareCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut raw = self.id.as_bytes().to_vec();
        raw.extend_from_slice(&self.token);
        write!(f, "{PREFIX}{}", base32(&raw))
    }
}

impl std::str::FromStr for ShareCode {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let lower = s.to_ascii_lowercase();
        // A link contains more than the code. It ends with the next separator,
        // and some programs add a slash.
        let s = match lower.contains(':') {
            true => {
                lower.split(['/', '#', '?', '&', ':']).find(|p| p.starts_with(PREFIX)).context("Ungültiger Link")?
            }
            false => &lower,
        };
        // Tolerate whitespace, quotes and backticks from chat messages.
        let s: String = s.chars().filter(char::is_ascii_alphanumeric).collect();
        let raw = s.strip_prefix(PREFIX).and_then(unbase32).context("Ungültiger Code")?;
        ensure!(raw.len() == 48, "Code unvollständig");
        let id = EndpointId::from_bytes(raw[..32].try_into().unwrap()).ok().context("Ungültiger Code")?;
        Ok(Self { id, token: raw[32..].try_into().unwrap() })
    }
}

fn base32(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut acc, mut bits) = (0u32, 0);
    for &b in data {
        acc = acc << 8 | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[(acc >> bits & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[(acc << (5 - bits) & 31) as usize] as char);
    }
    out
}

fn unbase32(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        acc = acc << 5 | ALPHABET.iter().position(|&a| a == c)? as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

pub async fn write_hello(s: &mut SendStream, token: &Token, name: &str) -> Result<()> {
    let mut b = BytesMut::new();
    b.put_slice(token);
    put_name(&mut b, name);
    s.write_all(&b).await?;
    Ok(())
}

pub async fn read_hello(r: &mut RecvStream) -> Result<(Token, String)> {
    let mut token = Token::default();
    r.read_exact(&mut token).await?;
    Ok((token, read_name(r).await?))
}

pub async fn write_welcome(s: &mut SendStream, name: &str) -> Result<()> {
    let mut b = BytesMut::new();
    put_name(&mut b, name);
    s.write_all(&b).await?;
    Ok(())
}

pub async fn read_name(r: &mut RecvStream) -> Result<String> {
    let mut len = [0u8];
    r.read_exact(&mut len).await?;
    let mut buf = vec![0; len[0] as usize];
    r.read_exact(&mut buf).await?;
    Ok(clean_name(&buf))
}

/// Names come from strangers and are shown in one line.
pub fn clean_name(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).chars().filter(|c| !c.is_control()).take(40).collect()
}

fn put_name(b: &mut BytesMut, name: &str) {
    let mut end = name.len().min(255);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    b.put_u8(end as u8);
    b.put_slice(&name.as_bytes()[..end]);
}

pub fn message(kind: u8, content: &[u8]) -> Vec<u8> {
    let mut m = vec![kind];
    m.extend_from_slice(&(content.len() as u32).to_le_bytes());
    m.extend_from_slice(content);
    m
}

/// Returns kind and content. Must not be cancelled, or half of a message gets lost.
pub async fn read_message(r: &mut RecvStream) -> Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head).await?;
    let len = u32::from_le_bytes(head[1..].try_into().unwrap()) as usize;
    ensure!(len <= MAX_MESSAGE, "Nachricht zu groß");
    let mut content = vec![0; len];
    r.read_exact(&mut content).await?;
    Ok((head[0], content))
}

/// One line for each picture, with its number and its name.
pub fn pictures_text(pictures: &[(u8, String)]) -> String {
    pictures.iter().map(|(number, name)| format!("{number} {}\n", clean_name(name.as_bytes()))).collect()
}

pub fn parse_pictures(text: &[u8]) -> Vec<(u8, String)> {
    let parse = |line: &str| {
        let (number, name) = line.split_once(' ')?;
        Some((number.parse().ok()?, clean_name(name.as_bytes())))
    };
    String::from_utf8_lossy(text).lines().filter_map(parse).collect()
}

/// One line for each sound: its number, `*` if it contains all the others or else
/// `-`, and its name.
pub fn sounds_text(sounds: &[(u8, bool, String)]) -> String {
    let line = |(number, whole, name): &(u8, bool, String)| {
        format!("{number} {} {}\n", if *whole { '*' } else { '-' }, clean_name(name.as_bytes()))
    };
    sounds.iter().map(line).collect()
}

pub fn parse_sounds(text: &[u8]) -> Vec<(u8, bool, String)> {
    let parse = |line: &str| {
        let mut parts = line.splitn(3, ' ');
        let (number, whole) = (parts.next()?.parse().ok()?, parts.next()? == "*");
        Some((number, whole, clean_name(parts.next()?.as_bytes())))
    };
    String::from_utf8_lossy(text).lines().filter_map(parse).collect()
}

/// Largest width and height that a picture may be transmitted with.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Limit(pub u32, pub u32);

impl Default for Limit {
    fn default() -> Self {
        Self::NONE
    }
}

impl Limit {
    pub const NONE: Self = Self(u32::MAX, u32::MAX);
    /// Encoders refuse tiny pictures.
    const SMALLEST: Self = Self(320, 180);

    /// Limit for the usual 16:9 sizes. 0 stands for the original size.
    pub fn from_height(height: u32) -> Self {
        if height == 0 { Self::NONE } else { Self((height * 16).div_ceil(9), height) }
    }

    /// Fits into both.
    pub fn and(self, other: Self) -> Self {
        Self(self.0.min(other.0), self.1.min(other.1))
    }

    /// Has room for both.
    pub fn or(self, other: Self) -> Self {
        Self(self.0.max(other.0), self.1.max(other.1))
    }

    /// The smaller size for a picture that does not fit. Keeps its proportions,
    /// and 4:2:0 video needs even numbers.
    pub fn shrink(self, width: u32, height: u32) -> Option<(u32, u32)> {
        if width <= self.0 && height <= self.1 {
            return None;
        }
        let scale = (self.0 as f64 / width as f64).min(self.1 as f64 / height as f64);
        let even = |v: u32| ((v as f64 * scale / 2.0).round() as u32 * 2).max(2);
        Some((even(width), even(height)))
    }
}

/// Something a viewer asks for. Pictures have numbers from 1 on. 0 stands for
/// the first one, or for all that nothing else was said about.
#[derive(Clone, PartialEq, Debug)]
pub enum Wish {
    Keyframe(u8),
    /// The largest useful size, or nothing if the picture is not needed for now.
    Size(u8, Option<Limit>),
    /// The sounds to transmit, or none for a single one with everything.
    Sounds(Vec<u8>),
}

impl Wish {
    /// `numbered` tells whether the host knows that there can be several pictures.
    pub fn message(self, numbered: bool) -> Vec<u8> {
        let (kind, content) = match self {
            Self::Keyframe(picture) => (KEYFRAME, vec![picture]),
            // Hosts without numbers do not know this.
            Self::Sounds(_) if !numbered => return Vec::new(),
            Self::Sounds(numbers) => (SOUNDS, numbers),
            Self::Size(picture, size) => {
                let Limit(w, h) = size.unwrap_or(Limit(0, 0));
                let [w, h] = [w, h].map(|v| (v.min(u16::MAX as u32) as u16).to_le_bytes());
                (SIZE, [&[picture][..], &w, &h].concat())
            }
        };
        if numbered { message(kind, &content) } else { [&[kind], &content[1..]].concat() }
    }

    /// Returns nothing for other kinds of messages.
    pub fn parse(kind: u8, content: &[u8]) -> Option<Self> {
        // Old pages mean the only one.
        let picture = content.first().copied().unwrap_or(0);
        match kind {
            KEYFRAME => Some(Self::Keyframe(picture)),
            SOUNDS => Some(Self::Sounds(content.to_vec())),
            SIZE => {
                let size: [u8; 4] = content.get(1..5)?.try_into().ok()?;
                Some(Self::Size(picture, parse_size(size)))
            }
            _ => None,
        }
    }

    /// Waits for the next one. Must not be cancelled, like [`read_message`].
    pub async fn read(r: &mut RecvStream, numbered: bool) -> Result<Self> {
        loop {
            if numbered {
                let (kind, content) = read_message(r).await?;
                if let Some(wish) = Self::parse(kind, &content) {
                    return Ok(wish);
                }
                continue;
            }
            let mut kind = [0u8];
            r.read_exact(&mut kind).await?;
            match kind[0] {
                KEYFRAME => return Ok(Self::Keyframe(0)),
                SIZE => {
                    let mut size = [0u8; 4];
                    r.read_exact(&mut size).await?;
                    // Old viewers always need the picture.
                    return Ok(Self::Size(0, parse_size(size).or(Some(Limit::SMALLEST))));
                }
                _ => {}
            }
        }
    }
}

fn parse_size(b: [u8; 4]) -> Option<Limit> {
    let size = |v: [u8; 2]| u16::from_le_bytes(v) as u32;
    (b != [0; 4]).then(|| Limit(size([b[0], b[1]]), size([b[2], b[3]])).or(Limit::SMALLEST))
}

/// Media packet header: length, timestamp, and a mark that tells keyframes, or for
/// sound which one it is.
pub fn media_header(pts_us: u64, mark: u8, len: usize) -> [u8; MEDIA_HEADER] {
    let mut h = [0; MEDIA_HEADER];
    h[..4].copy_from_slice(&(len as u32).to_le_bytes());
    h[4..12].copy_from_slice(&pts_us.to_le_bytes());
    h[12] = mark;
    h
}

/// Reads one media packet, or `None` when the stream ended or was reset.
pub async fn read_media(r: &mut RecvStream, kind: u8) -> Result<Option<(u64, u8, Bytes)>> {
    let mut h = [0u8; MEDIA_HEADER];
    if r.read_exact(&mut h).await.is_err() {
        return Ok(None);
    }
    let len = u32::from_le_bytes(h[..4].try_into().unwrap()) as usize;
    let limit = if kind == STREAM_VIDEO { MAX_VIDEO_PACKET } else { MAX_AUDIO_PACKET };
    if len > limit {
        bail!("Paket zu groß ({len} Bytes)");
    }
    let mut data = vec![0; len];
    if r.read_exact(&mut data).await.is_err() {
        return Ok(None);
    }
    Ok(Some((u64::from_le_bytes(h[4..12].try_into().unwrap()), h[12], data.into())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_code_round_trips_through_chat_formatting() {
        let code = ShareCode { id: iroh::SecretKey::from_bytes(&[7; 32]).public(), token: [0xa5; 16] };
        let text = format!(" `{}`\n", code.to_string().to_uppercase());
        assert_eq!(text.parse::<ShareCode>().unwrap(), code);
        let links = [
            "nativecast://watch/{}",
            "nativecast://{}/",
            "https://cast.example.com/t/{}?public",
            "<http://a:8080/t/#{}>",
        ];
        for link in links {
            assert_eq!(link.replace("{}", &code.to_string()).parse::<ShareCode>().unwrap(), code, "{link}");
        }
    }

    #[test]
    fn wishes_survive_the_wire() {
        let send = |size| {
            let new = Wish::Size(7, size).message(true);
            assert_eq!(new[..5], [b'L', 5, 0, 0, 0]);
            // Version 1 has neither the length nor the number.
            assert_eq!([&new[..1], &new[6..]].concat(), Wish::Size(0, size).message(false));
            match Wish::parse(new[0], &new[5..]) {
                Some(Wish::Size(7, size)) => size,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(send(Some(Limit(1920, 1080))), Some(Limit(1920, 1080)));
        assert_eq!(send(Some(Limit(1, 1))), Some(Limit(320, 180)));
        assert_eq!(send(Some(Limit::NONE)).unwrap().shrink(15360, 8640), None);
        assert_eq!(send(None), None);
        assert_eq!(Wish::parse(b'L', &[1, 2]), None);
        assert_eq!(Wish::Keyframe(7).message(true), message(b'K', &[7]));
        assert_eq!(Wish::Keyframe(0).message(false), *b"K");
        assert_eq!(Wish::parse(b'K', &[]), Some(Wish::Keyframe(0)));
    }

    #[test]
    fn lists_of_pictures_survive_the_wire() {
        let list = [(1, "Monitor 1".to_owned()), (200, "Folge 3 – Serie".to_owned()), (3, String::new())];
        assert_eq!(parse_pictures(pictures_text(&list).as_bytes()), list);
        // Names must not add lines of their own.
        let text = pictures_text(&[(1, "a\n2 b".to_owned())]);
        assert_eq!(parse_pictures(text.as_bytes()), [(1, "a2 b".to_owned())]);
        assert_eq!(parse_pictures(b"x y\n300 z\n\n5"), []);
    }

    #[test]
    fn lists_of_sounds_survive_the_wire() {
        let list = [(1, true, "Monitor 1".to_owned()), (3, false, "Mein * Spiel".to_owned())];
        assert_eq!(parse_sounds(sounds_text(&list).as_bytes()), list);
        assert_eq!(parse_sounds(b""), []);
        assert_eq!(parse_sounds(b"x * y\n2 -\n300 - z\n"), []);
        let message = Wish::Sounds(vec![2, 3]).message(true);
        assert_eq!(Wish::parse(message[0], &[2, 3]), Some(Wish::Sounds(vec![2, 3])));
        assert!(Wish::Sounds(vec![1]).message(false).is_empty(), "older hosts do not know it");
    }

    #[test]
    fn rejects_broken_codes() {
        let code = ShareCode { id: iroh::SecretKey::from_bytes(&[7; 32]).public(), token: [1; 16] }.to_string();
        assert!(code[..code.len() - 4].parse::<ShareCode>().is_err());
        assert!("hallo".parse::<ShareCode>().is_err());
        assert!("nativecast://watch/".parse::<ShareCode>().is_err());
        assert!("".parse::<ShareCode>().is_err());
    }
}
