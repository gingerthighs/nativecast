//! Codes that are short enough to be read out.
//!
//! A [`ShareCode`] has to contain who to call. A short code only leads to it: the
//! host leaves the whole code with the public directory of iroh, where viewers look
//! up its address anyway. Place and encryption both follow from the short code, so
//! the directory cannot read it, and nobody else can put something else there.

use crate::proto::{ShareCode, Token};
use anyhow::{Context, Result, ensure};
use iroh::{
    SecretKey,
    address_lookup::{EndpointData, EndpointInfo, PkarrRelayClient},
};

/// Where the entries are. Browsers can reach it, too.
pub const DIRECTORY: &str = iroh::address_lookup::N0_DNS_PKARR_RELAY_PROD;

const LEN: usize = 12;
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
/// Part of the format, like everything about [`Entry::new`].
const SALT: &[u8] = b"nativecast short code 1";
/// How long others may keep an entry before they ask again, in seconds.
const TTL: u32 = 30;

/// 60 bits, shown as `abcd-efgh-ijkl`. The start of the secret part of a code, so
/// everybody who has a code has a short one as well.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ShortCode([u8; LEN]);

impl ShortCode {
    pub fn new(token: &Token) -> Self {
        let bits = u64::from_be_bytes(token[..8].try_into().unwrap());
        Self(std::array::from_fn(|i| ALPHABET[(bits >> (59 - 5 * i)) as usize & 31]))
    }

    fn matches(&self, token: &Token) -> bool {
        Self::new(token) == *self
    }
}

impl std::fmt::Display for ShortCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = std::str::from_utf8(&self.0).unwrap();
        write!(f, "{}-{}-{}", &text[..4], &text[4..8], &text[8..])
    }
}

impl std::str::FromStr for ShortCode {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let lower = s.to_ascii_lowercase();
        // Links contain other words that are just as long, but without hyphens.
        let s = match lower.contains(':') {
            true => {
                let in_groups = |p: &&str| p.len() == LEN + 2 && p.split('-').all(|group| group.len() == 4);
                lower.split(['/', '#', '?', '&', ':', '>']).find(in_groups).context("Ungültiger Link")?
            }
            false => &lower,
        };
        let code: Vec<u8> = s.bytes().filter(u8::is_ascii_alphanumeric).collect();
        ensure!(code.iter().all(|c| ALPHABET.contains(c)), "Ungültiger Code");
        Ok(Self(code.try_into().ok().context("Ungültiger Code")?))
    }
}

/// Either kind of code, as somebody enters it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Invite {
    Full(ShareCode),
    Short(ShortCode),
}

impl std::fmt::Display for Invite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full(code) => code.fmt(f),
            Self::Short(code) => code.fmt(f),
        }
    }
}

impl std::str::FromStr for Invite {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        s.parse().map(Self::Short).or_else(|_| s.parse().map(Self::Full))
    }
}

/// The place in the directory that belongs to a short code.
pub struct Entry {
    key: SecretKey,
    pad: [u8; 48],
}

impl Entry {
    /// Slow on purpose, because of everybody who tries out codes. Takes some
    /// hundredths of a second.
    pub fn new(code: &ShortCode) -> Self {
        let mut out = [0; 80];
        argon2::Argon2::default().hash_password_into(&code.0, SALT, &mut out).expect("valid parameters");
        Self { key: SecretKey::from_bytes(out[..32].try_into().unwrap()), pad: out[32..].try_into().unwrap() }
    }

    /// Entries disappear after a while, so this has to be repeated.
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    pub async fn publish(&self, directory: &PkarrRelayClient, code: &ShareCode) -> Result<()> {
        let mut raw = [0; 48];
        raw[..32].copy_from_slice(code.id.as_bytes());
        raw[32..].copy_from_slice(&code.token);
        let text: String = self.apply(raw).iter().map(|b| format!("{b:02x}")).collect();
        let data = EndpointData::new(Vec::new()).with_user_data(text.parse()?);
        let info = EndpointInfo::from_parts(self.key.public(), data);
        directory.publish(&info.to_pkarr_signed_packet(&self.key, TTL)?).await?;
        Ok(())
    }

    async fn read(&self, directory: &PkarrRelayClient) -> Result<ShareCode> {
        let info = EndpointInfo::from_pkarr_signed_packet(&directory.resolve(self.key.public()).await?)?;
        let text = info.user_data().context("empty entry")?.as_ref();
        let bytes = (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok());
        let raw: Option<[u8; 48]> = bytes.collect::<Option<Vec<_>>>().and_then(|b| b.try_into().ok());
        let raw = self.apply(raw.context("broken entry")?);
        Ok(ShareCode { id: iroh::EndpointId::from_bytes(raw[..32].try_into()?)?, token: raw[32..].try_into()? })
    }

    /// Encrypts or decrypts. The key belongs to a single code, which never changes.
    fn apply(&self, mut raw: [u8; 48]) -> [u8; 48] {
        raw.iter_mut().zip(self.pad).for_each(|(byte, pad)| *byte ^= pad);
        raw
    }
}

/// Finds the whole code. Fails if the host has not been there for some time.
pub async fn find(directory: &PkarrRelayClient, code: &ShortCode) -> Result<ShareCode> {
    let found = Entry::new(code).read(directory).await?;
    ensure!(code.matches(&found.token), "entry of another code");
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full() -> ShareCode {
        ShareCode { id: SecretKey::from_bytes(&[7; 32]).public(), token: [0xa5; 16] }
    }

    #[test]
    fn short_codes_survive_chats_and_links() {
        let code = ShortCode::new(&full().token);
        let text = code.to_string();
        assert_eq!(text, "uws2-ljnf-uws2");
        let bare = text.replace('-', "");
        for input in [
            text.clone(),
            text.to_uppercase(),
            format!(" `{bare}`\n"),
            text.replace('-', " "),
            format!("https://cast.example.com/t/{text}"),
            format!("<http://nativecastpc:8080/t/#{text}>"),
            format!("nativecast://watch/{text}/"),
        ] {
            assert_eq!(input.parse::<ShortCode>().unwrap(), code, "{input}");
            assert_eq!(input.parse::<Invite>().unwrap(), Invite::Short(code));
        }
        for input in ["", "uws2-ljnf", "uws2-ljnf-uws1", "http://nativecastpc/t/", &full().to_string()] {
            assert!(input.parse::<ShortCode>().is_err(), "{input}");
        }
        assert_eq!(full().to_string().parse::<Invite>().unwrap(), Invite::Full(full()));
        assert_ne!(ShortCode::new(&[0; 16]), code);
    }

    /// Leaves a test entry in the real directory. The scripts in ci check the same
    /// with whole streams.
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn the_directory_leads_to_the_whole_code() {
        let ep = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal).bind().await.unwrap();
        let resolver = ep.dns_resolver().unwrap().clone();
        let directory = PkarrRelayClient::new(DIRECTORY.parse().unwrap(), ep.tls_config().clone(), resolver);
        let token = SecretKey::generate().to_bytes()[..16].try_into().unwrap();
        let (code, short) = (ShareCode { token, ..full() }, ShortCode::new(&token));
        assert!(find(&directory, &short).await.is_err());
        Entry::new(&short).publish(&directory, &code).await.unwrap();
        assert_eq!(find(&directory, &short).await.unwrap(), code);
    }

    #[test]
    fn entries_can_only_be_read_with_the_code() {
        let [a, b] = [[1; 16], [2; 16]].map(|token| Entry::new(&ShortCode::new(&token)));
        assert_ne!(a.key.public(), b.key.public());
        assert!(a.apply([9; 48]) != [9; 48] && a.apply(a.apply([9; 48])) == [9; 48]);
        assert_ne!(b.apply(a.apply([9; 48])), [9; 48]);
        // Versions have to agree on this forever.
        let start: Vec<_> = a.key.public().as_bytes()[..4].to_vec();
        assert_eq!((start, a.pad[..4].to_vec()), (vec![237, 29, 134, 149], vec![166, 27, 201, 25]));
    }
}
