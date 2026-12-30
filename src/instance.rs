//! Keeps two windows from using the same identity. Viewers would reach
//! whichever registered last, which need not be the one that is streaming.

use crate::{
    platform::{Listener, connect, listen},
    short::Invite,
};
use anyhow::{Context, Result, ensure};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, sleep, timeout_at},
};

/// How long a window that is closing or just opening may take to answer.
const PATIENCE: Duration = Duration::from_secs(5);
/// How long one caller may keep the others waiting.
const CALL_TIME: Duration = Duration::from_secs(2);
const MAX_CALL: u64 = 4096;
const TAKEN: u8 = 1;

/// What a second start asks of the window that is already open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub code: Option<Invite>,
    /// Wayland: proves that the user caused this, so the window may take the focus.
    pub token: Option<String>,
}

pub enum Claim {
    /// No other window is open. Holds until the listener is dropped.
    Ours(Listener),
    /// Another window has taken the call.
    Theirs,
    /// Another window may be open, but it does not answer.
    Unclear,
}

pub fn name(id: &iroh::EndpointId) -> String {
    let id: String = id.as_bytes()[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("nativecast-{id}")
}

pub async fn claim(name: &str, call: &Call) -> Claim {
    let deadline = Instant::now() + PATIENCE;
    loop {
        // Tried again each time, since the other window may close meanwhile.
        if let Ok(listener) = listen(name) {
            return Claim::Ours(listener);
        }
        if let Ok(Ok(())) = timeout_at(deadline, hand_over(name, call)).await {
            return Claim::Theirs;
        }
        if Instant::now() >= deadline {
            return Claim::Unclear;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// Answers later starts. `take` returns false if the window is closing.
pub async fn serve(mut listener: Listener, take: impl Fn(Call) -> bool) {
    loop {
        match listener.accept().await {
            Ok(stream) => {
                let _ = timeout_at(Instant::now() + CALL_TIME, answer(stream, &take)).await;
            }
            Err(_) => sleep(Duration::from_millis(100)).await,
        }
    }
}

async fn hand_over(name: &str, call: &Call) -> Result<()> {
    let mut stream = connect(name).await?;
    let code = call.code.map(|c| c.to_string()).unwrap_or_default();
    let text = format!("{code}\n{}\n", call.token.as_deref().unwrap_or_default());
    stream.write_u16(text.len().try_into()?).await?;
    stream.write_all(text.as_bytes()).await?;
    ensure!(stream.read_u8().await? == TAKEN);
    Ok(())
}

async fn answer(mut stream: impl AsyncRead + AsyncWrite + Unpin, take: &impl Fn(Call) -> bool) -> Result<()> {
    let len = stream.read_u16().await? as u64;
    ensure!(len <= MAX_CALL);
    let mut text = vec![0; len as usize];
    stream.read_exact(&mut text).await?;
    if take(parse(std::str::from_utf8(&text)?)?) {
        stream.write_u8(TAKEN).await?;
        // A Windows pipe forgets what was not read before it is closed.
        let _ = stream.read_u8().await;
    }
    Ok(())
}

fn parse(text: &str) -> Result<Call> {
    let (code, token) = text.split_once('\n').context("incomplete")?;
    let code = if code.is_empty() { None } else { Some(code.parse().ok().context("not a code")?) };
    let token = Some(token.trim_end().to_owned()).filter(|t| !t.is_empty());
    Ok(Call { code, token })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::ShareCode;
    use std::sync::{Arc, Mutex};

    fn unused_name() -> String {
        name(&iroh::SecretKey::generate().public())
    }

    fn call() -> Call {
        let code = ShareCode { id: iroh::SecretKey::from_bytes(&[1; 32]).public(), token: [2; 16] };
        Call { code: Some(Invite::Full(code)), token: Some("kwin-1".into()) }
    }

    async fn ours(name: &str) -> Listener {
        match claim(name, &Call::default()).await {
            Claim::Ours(listener) => listener,
            Claim::Theirs => panic!("somebody else took the call"),
            Claim::Unclear => panic!("no answer"),
        }
    }

    #[tokio::test]
    async fn a_second_start_reaches_the_open_window() {
        let name = unused_name();
        let listener = ours(&name).await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let server = tokio::spawn(serve(listener, move |c| {
            seen.lock().unwrap().push(c);
            true
        }));
        for c in [call(), Call::default()] {
            assert!(matches!(claim(&name, &c).await, Claim::Theirs));
        }
        assert_eq!(*calls.lock().unwrap(), [call(), Call::default()]);
        // Another identity is not affected.
        drop(ours(&unused_name()).await);

        server.abort();
        let _ = server.await;
        ours(&name).await;
    }

    #[tokio::test]
    async fn waits_for_a_window_that_is_closing() {
        let name = unused_name();
        let server = tokio::spawn(serve(ours(&name).await, |_| false));
        tokio::spawn(async move {
            sleep(Duration::from_millis(500)).await;
            server.abort();
        });
        ours(&name).await;
    }

    #[tokio::test]
    async fn a_window_that_never_answers_does_not_block_the_start() {
        let name = unused_name();
        let _silent = ours(&name).await;
        assert!(matches!(claim(&name, &call()).await, Claim::Unclear));
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("").is_err());
        assert!(parse("nc1nonsense\n\n").is_err());
        assert_eq!(parse("\n\n").unwrap(), Call::default());
    }
}
