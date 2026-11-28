//! The owner's socket: where the human, not the agent, answers the `mail` tool's asks.
//!
//! `jh serve --owner USER` listens on a second Unix socket and believes only
//! connections whose peer (SO_PEERCRED) is USER, a login that only the owner's own
//! computer can reach over SSH, with a forced command (`jh presence`). Through it the
//! desktop app lists the asks waiting ([`crate::mail`]) with exactly what each would
//! send, and approves or discards one; approving runs it. Nothing the agent's user can
//! run is believed here.
use crate::mail::Mail;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// An ask id as the server makes them (a UUID): no spaces, quotes or shell syntax.
fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// A chat session id as agents print them: no spaces, quotes or shell syntax.
fn valid_session(session: &str) -> bool {
    (1..=128).contains(&session.len())
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

/// The most of a typed chat message relayed.
const MAX_SAID: usize = 8000;

/// `pending`, `approve ID`, `discard ID` or `said SESSION BASE64-TEXT` (what the owner
/// just typed in that chat session), the only words the owner's login may send, as
/// one JSON request line.
pub fn parse_command(words: &str) -> anyhow::Result<Value> {
    use base64::Engine as _;
    let words: Vec<&str> = words.split_ascii_whitespace().collect();
    let request = match words.as_slice() {
        ["pending"] => json!({"op":"pending"}),
        [op @ ("approve" | "discard"), id] => json!({"op":op,"id":id}),
        ["said", session, text] => {
            let text = base64::engine::general_purpose::STANDARD
                .decode(text)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .ok_or_else(|| anyhow::anyhow!("said takes base64 UTF-8 text"))?;
            json!({"op":"said","session":session,"text":text})
        }
        _ => anyhow::bail!("Usage: pending | approve ID | discard ID | said SESSION BASE64"),
    };
    checked(&request).ok_or_else(|| anyhow::anyhow!("Not an ask id, session or message"))
}

/// The request if it is one the owner may make, with nothing else in it.
fn checked(request: &Value) -> Option<Value> {
    let text = |key: &str| request[key].as_str();
    Some(match text("op")? {
        "pending" => json!({"op":"pending"}),
        op @ ("approve" | "discard") => {
            let id = text("id").filter(|id| valid_id(id))?;
            json!({"op":op,"id":id})
        }
        "said" => {
            let session = text("session").filter(|s| valid_session(s))?;
            let said = text("text").filter(|t| !t.is_empty() && t.chars().count() <= MAX_SAID)?;
            json!({"op":"said","session":session,"text":said})
        }
        _ => return None,
    })
}

/// The uid and primary group of local user `name` (or a uid), from /etc/passwd. A uid
/// that file does not list has no group here.
#[cfg(unix)]
pub fn ids_of(name: &str) -> anyhow::Result<(u32, Option<u32>)> {
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let entry = passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        let (user, uid, gid) = (fields.first()?, fields.get(2)?, fields.get(3)?);
        (*user == name || *uid == name).then(|| Some((uid.parse().ok()?, gid.parse().ok()?)))?
    });
    match (entry, name.parse()) {
        (Some((uid, gid)), _) => Ok((uid, Some(gid))),
        (None, Ok(uid)) => Ok((uid, None)),
        (None, Err(_)) => anyhow::bail!("No local user '{name}'"),
    }
}

/// Listen for the owner on `path`. With the owner's group the socket is 0660 in that
/// group, so nobody else can even connect (the server must be in the group); without,
/// 0666. Either way only a peer whose uid is `owner` is believed.
#[cfg(unix)]
pub async fn listen(
    path: &std::path::Path,
    owner: u32,
    group: Option<u32>,
    mail: Arc<Mail>,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let listener = crate::remote::bind_unix(path, if group.is_some() { 0o660 } else { 0o666 })?;
    if let Some(group) = group {
        std::os::unix::fs::chown(path, None, Some(group)).map_err(|err| {
            anyhow::anyhow!("Cannot give {} to group {group}: {err}", path.display())
        })?;
    }
    Ok(tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let mail = mail.clone();
                    tokio::spawn(async move {
                        let _ = serve_one(stream, owner, &mail).await;
                    });
                }
                // Out of descriptors, say: keep listening rather than stop for good.
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }))
}

#[cfg(unix)]
async fn serve_one(stream: tokio::net::UnixStream, owner: u32, mail: &Mail) -> std::io::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let peer = stream.peer_cred()?.uid();
    let (read, mut write) = stream.into_split();
    // Read the one line first, whoever sent it, so a refusal is not lost to a reset.
    let mut line = String::new();
    let mut reader = BufReader::new(read.take(4096));
    let read = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line)).await;
    let reply = if peer != owner {
        json!({"ok":false,"error":"Only the owner may answer asks"})
    } else if !matches!(read, Ok(Ok(_))) {
        json!({"ok":false,"error":"No request"})
    } else {
        match serde_json::from_str::<Value>(&line) {
            // The same requests the forced command makes, and nothing else.
            Ok(request) => match checked(&request) {
                Some(request) => mail.owner(&request).await,
                None => json!({"ok":false,"error":"pending, approve, discard or said"}),
            },
            Err(_) => json!({"ok":false,"error":"Send one JSON line"}),
        }
    };
    write.write_all(format!("{reply}\n").as_bytes()).await
}

/// `jh presence`: the owner login's forced command. Relays `SSH_ORIGINAL_COMMAND`
/// (or `words`) to the server's owner socket and returns its answer.
#[cfg(unix)]
pub fn relay(socket: &std::path::Path, words: &str) -> anyhow::Result<Value> {
    use std::io::{BufRead, Write};
    let request = parse_command(words)?;
    let mut stream = std::os::unix::net::UnixStream::connect(socket)
        .map_err(|err| anyhow::anyhow!("Cannot reach {}: {err}", socket.display()))?;
    // Approving waits for the send itself.
    stream.set_read_timeout(Some(Duration::from_secs(120)))?;
    writeln!(stream, "{request}")?;
    let mut line = String::new();
    std::io::BufReader::new(stream).read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pending_approve_and_discard_of_an_ask_id_are_accepted() {
        let id = "0b5c0d0e-1a2b-4c3d-8e9f-a0b1c2d3e4f5";
        assert_eq!(parse_command("pending").unwrap()["op"], "pending");
        assert_eq!(parse_command(&format!("approve {id}")).unwrap()["id"], id);
        assert_eq!(
            parse_command(&format!("discard {id}")).unwrap()["op"],
            "discard"
        );
        for bad in [
            "",
            "approve",
            "approve $(id)",
            "approve a;b",
            "approve zz",
            "pending x",
            "open s1 900",
            "rm -rf /",
            &format!("approve {id} {id}"),
        ] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
        assert!(!valid_id(&"a".repeat(65)));
        let said = parse_command("said acp-1 c2VuZCBpdA==").unwrap();
        assert_eq!(said["text"], "send it");
        for bad in [
            "said a;b c2VuZCBpdA==",
            "said acp-1 !!!",
            "said acp-1",
            "said acp-1 ",
        ] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
    }
}
