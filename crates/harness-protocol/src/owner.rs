//! Owner presence: proof that the human, not the agent, is in a chat turn right now.
//!
//! `jh serve --owner USER` listens on a second Unix socket and believes only
//! connections whose peer (SO_PEERCRED) is USER, a login that only the owner's own
//! computer can reach over SSH, with a forced command (`jh presence`). The desktop app
//! opens a window for the chat session the owner just typed in and closes it when
//! the turn ends; gated actions run only inside an open window for their session.
//! Nothing the agent's user can run opens one. Windows live in memory: a restart
//! closes them all.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The longest a window stays open without the app closing it.
pub const MAX_WINDOW: Duration = Duration::from_secs(15 * 60);

/// Open windows: session id -> when it closes.
#[derive(Clone, Default)]
pub struct Windows(Arc<Mutex<HashMap<String, Instant>>>);

impl Windows {
    pub fn open(&self, session: &str, for_: Duration) -> Instant {
        let until = Instant::now() + for_.min(MAX_WINDOW);
        let mut map = self.0.lock().unwrap();
        map.retain(|_, until| *until > Instant::now());
        map.insert(session.to_owned(), until);
        until
    }

    pub fn close(&self, session: &str) {
        self.0.lock().unwrap().remove(session);
    }

    /// How long the window for exactly `session` stays open, if it is open now.
    pub fn remaining(&self, session: &str) -> Option<Duration> {
        let until = *self.0.lock().unwrap().get(session)?;
        until.checked_duration_since(Instant::now())
    }
}

/// A chat session id as agents print them: no spaces, quotes or shell syntax.
pub fn valid_session(session: &str) -> bool {
    (1..=128).contains(&session.len())
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

/// `open SESSION [SECONDS]` or `close SESSION`, the only words the owner's login may
/// send, as one JSON request line.
pub fn parse_command(words: &str) -> anyhow::Result<Value> {
    let words: Vec<&str> = words.split_ascii_whitespace().collect();
    let request = match words.as_slice() {
        ["open", session] => json!({"op":"open","session":session,"seconds":MAX_WINDOW.as_secs()}),
        ["open", session, seconds] => {
            let seconds: u64 = seconds
                .parse()
                .map_err(|_| anyhow::anyhow!("SECONDS must be a whole number"))?;
            json!({"op":"open","session":session,"seconds":seconds})
        }
        ["close", session] => json!({"op":"close","session":session}),
        _ => anyhow::bail!("Usage: open SESSION [SECONDS] | close SESSION"),
    };
    if !valid_session(request["session"].as_str().unwrap_or_default()) {
        anyhow::bail!("Not a session id");
    }
    Ok(request)
}

/// Apply one request line from the owner.
pub fn handle(windows: &Windows, line: &str) -> Value {
    let Ok(request) = serde_json::from_str::<Value>(line) else {
        return json!({"ok":false,"error":"Send one JSON line"});
    };
    let session = request["session"].as_str().unwrap_or_default();
    if !valid_session(session) {
        return json!({"ok":false,"error":"Not a session id"});
    }
    match request["op"].as_str() {
        Some("open") => {
            let seconds = request["seconds"].as_u64().unwrap_or(0).max(1);
            let open = windows.open(session, Duration::from_secs(seconds));
            let seconds = open.saturating_duration_since(Instant::now()).as_secs();
            json!({"ok":true,"session":session,"open_for_seconds":seconds})
        }
        Some("close") => {
            windows.close(session);
            json!({"ok":true,"session":session,"closed":true})
        }
        _ => json!({"ok":false,"error":"op is open or close"}),
    }
}

/// The uid of local user `name` (or a number), from /etc/passwd.
#[cfg(unix)]
pub fn uid_of(name: &str) -> anyhow::Result<u32> {
    if let Ok(uid) = name.parse() {
        return Ok(uid);
    }
    std::fs::read_to_string("/etc/passwd")?
        .lines()
        .find_map(|line| {
            let mut fields = line.split(':');
            (fields.next() == Some(name))
                .then(|| fields.nth(1)?.parse().ok())
                .flatten()
        })
        .ok_or_else(|| anyhow::anyhow!("No local user '{name}'"))
}

/// Listen for the owner on `path` (mode 0666: the peer's uid is the check, so anyone
/// may connect and only `owner` is believed).
#[cfg(unix)]
pub async fn listen(
    path: &std::path::Path,
    owner: u32,
    windows: Windows,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let listener = crate::remote::bind_unix(path, 0o666)?;
    Ok(tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let windows = windows.clone();
            tokio::spawn(async move {
                let _ = serve_one(stream, owner, &windows).await;
            });
        }
    }))
}

#[cfg(unix)]
async fn serve_one(
    stream: tokio::net::UnixStream,
    owner: u32,
    windows: &Windows,
) -> std::io::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let peer = stream.peer_cred()?.uid();
    let (read, mut write) = stream.into_split();
    let reply = if peer != owner {
        json!({"ok":false,"error":"Only the owner may open a window"})
    } else {
        let mut line = String::new();
        let mut reader = BufReader::new(read.take(4096));
        match tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line)).await {
            Ok(Ok(_)) => handle(windows, &line),
            _ => json!({"ok":false,"error":"No request"}),
        }
    };
    write.write_all(format!("{reply}\n").as_bytes()).await
}

/// `jh presence`: the owner login's forced command. Relays `SSH_ORIGINAL_COMMAND`
/// (or `words`) to the server's owner socket and prints its answer.
#[cfg(unix)]
pub fn relay(socket: &std::path::Path, words: &str) -> anyhow::Result<Value> {
    use std::io::{BufRead, Write};
    let request = parse_command(words)?;
    let mut stream = std::os::unix::net::UnixStream::connect(socket)
        .map_err(|err| anyhow::anyhow!("Cannot reach {}: {err}", socket.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    writeln!(stream, "{request}")?;
    let mut line = String::new();
    std::io::BufReader::new(stream).read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_open_for_one_session_expire_and_close() {
        let windows = Windows::default();
        assert!(windows.remaining("s1").is_none());
        windows.open("s1", Duration::from_secs(60));
        assert!(windows.remaining("s1").is_some());
        assert!(windows.remaining("s2").is_none(), "another session");
        windows.close("s1");
        assert!(windows.remaining("s1").is_none());
        windows.open("s3", Duration::from_millis(20));
        std::thread::sleep(Duration::from_millis(40));
        assert!(windows.remaining("s3").is_none(), "expired");
        // Never longer than the cap, whatever is asked.
        windows.open("s4", Duration::from_secs(86_400));
        assert!(windows.remaining("s4").unwrap() <= MAX_WINDOW);
    }

    #[test]
    fn only_open_and_close_of_a_plain_session_id_are_accepted() {
        assert_eq!(parse_command("open abc-1 60").unwrap()["seconds"], 60);
        assert_eq!(parse_command("close abc-1").unwrap()["op"], "close");
        for bad in [
            "",
            "open",
            "open a b c",
            "open $(id)",
            "open a;b",
            "open a x",
            "rm -rf /",
            "close a 1",
        ] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
        assert!(!valid_session(&"a".repeat(129)));
        let windows = Windows::default();
        assert_eq!(handle(&windows, "not json")["ok"], false);
        assert_eq!(
            handle(&windows, r#"{"op":"open","session":"a b"}"#)["ok"],
            false
        );
        assert_eq!(
            handle(&windows, r#"{"op":"open","session":"s","seconds":5}"#)["ok"],
            true
        );
        assert!(windows.remaining("s").is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_owner_socket_believes_only_the_owner_uid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("owner.sock");
        let me = my_uid();
        // Owned by someone else: this process (the "agent") is refused.
        let windows = Windows::default();
        let task = listen(&path, me.wrapping_add(1), windows.clone())
            .await
            .unwrap();
        let p = path.clone();
        let reply = tokio::task::spawn_blocking(move || relay(&p, "open s1 60"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(windows.remaining("s1").is_none());
        task.abort();
        // Owned by this uid: the window opens and closes.
        let task = listen(&path, me, windows.clone()).await.unwrap();
        let p = path.clone();
        let reply = tokio::task::spawn_blocking(move || relay(&p, "open s1 60"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply["ok"], true, "{reply}");
        assert!(windows.remaining("s1").is_some());
        let p = path.clone();
        tokio::task::spawn_blocking(move || relay(&p, "close s1"))
            .await
            .unwrap()
            .unwrap();
        assert!(windows.remaining("s1").is_none());
        task.abort();
    }

    #[cfg(unix)]
    fn my_uid() -> u32 {
        use std::os::unix::fs::MetadataExt;
        // The uid that owns a file this process just made.
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().metadata().unwrap().uid()
    }
}
