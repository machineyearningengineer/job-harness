//! An ACP stdio client of the durable host. This process owns no agent and
//! never retries a turn. Dropping the connection leaves work running there, and a
//! new process can take the session back: each event carries its host seq and each
//! opened session the host's boot, and a `session/resume` with [`REATTACH`] meta
//! `{tag, boot, after, seen, prompt}` attaches after `after` without calling the
//! agent, forwards only what follows `seen`, and answers `prompt`, the request the
//! old process left open, when that turn ends, or with an error if it never began.
//! When the host goes away, as it does to start a new build, this process waits up to
//! [`RECONNECT`] for it and attaches its sessions again. A host that only hung up
//! replays them, and the turns it still runs answer their prompts; a new host
//! reopens each session when next used, and what waited on the old one is lost.
use serde::{Deserialize, Serialize};
use serde_json::{Value as V, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use uuid::Uuid;

const TAG: &str = "org.job-harness/acp-session";
const SEQ: &str = "org.job-harness/acp-seq";
const BOOT: &str = "org.job-harness/acp-boot";
const GAP: &str = "org.job-harness/acp-gap";
const REATTACH: &str = "org.job-harness/acp-reattach";
/// Marks a held `elicitation/create` (a question) among the held permission requests.
const ELICITATION: &str = "elicitation/create";
/// How long to wait for the host's socket, at start and after it went away.
pub const RECONNECT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Server {
    name: String,
    command: PathBuf,
    #[serde(default)]
    args: Vec<String>,
}

struct Pending {
    id: V,
    method: String,
    session: String,
    tag: String,
    params: V,
}

#[derive(Default)]
struct Session {
    tag: String,
    seq: u64,
    ready: bool,
    busy: bool,
    /// Reattached: events up to here reached the client already.
    seen: u64,
    /// Reattached: the host's latest seq then, which ends the replay.
    replay: u64,
    /// Reattached mid-turn: the client's prompt request and, once seen, its turn.
    waiting: Option<(V, Option<V>)>,
}

#[derive(Default)]
struct Bridge {
    initialized: bool,
    next: u64,
    requests: HashMap<u64, Pending>,
    sessions: HashMap<String, Session>,
    permissions: HashMap<String, (V, String, V)>,
    deferred: Vec<(String, u64, V)>,
    servers: Vec<Server>,
    cwd: Option<PathBuf>,
    boot: String,
}

enum Send {
    Client(V),
    Host(V),
}

fn fail(id: &V, code: i32, message: &str) -> Send {
    Send::Client(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
}

/// The answer to a request whose host went away before answering it.
fn lost(id: &V) -> V {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,
        "message":"The desk restarted before answering; check the chat before sending it again"}})
}

impl Bridge {
    fn send(&mut self, p: Pending, mut msg: V) -> Send {
        self.next += 1;
        msg["id"] = self.next.into();
        self.requests.insert(self.next, p);
        Send::Host(msg)
    }

    fn client(&mut self, msg: V) -> Option<Send> {
        let id = &msg["id"];
        let Some(method) = msg["method"].as_str() else {
            let (request, _, options) = self.permissions.remove(id.as_str()?)?;
            if options == ELICITATION {
                // A question: pass on the person's answer, or cancel it.
                let answer = &msg["result"];
                let result = match answer["action"].as_str() {
                    Some("accept") if answer["content"].is_object() => {
                        json!({"action":"accept","content":answer["content"]})
                    }
                    Some("decline") => json!({"action":"decline"}),
                    _ => json!({"action":"cancel"}),
                };
                return Some(Send::Host(
                    json!({"op":"respond","request":request,"result":result}),
                ));
            }
            let outcome = &msg["result"]["outcome"];
            let selected = &outcome["optionId"];
            let result = if outcome["outcome"] == "selected"
                && selected.is_string()
                && options
                    .as_array()
                    .is_some_and(|a| a.iter().any(|o| o["optionId"] == *selected))
            {
                json!({"outcome":{"outcome":"selected","optionId":selected}})
            } else {
                json!({"outcome":{"outcome":"cancelled"}})
            };
            return Some(Send::Host(
                json!({"op":"respond","request":request,"result":result}),
            ));
        };
        let mut params = msg["params"].clone();
        let sid = params["sessionId"].as_str().unwrap_or_default().to_owned();
        let active = self.sessions.get(&sid).is_some_and(|s| s.ready);
        if id.is_null() {
            return (method == "session/cancel" && active).then(|| {
                Send::Host(json!({"op":"notify","method":method,"params":{"sessionId":sid}}))
            });
        }
        let mut p = Pending {
            id: id.clone(),
            method: method.into(),
            session: sid.clone(),
            tag: String::new(),
            params: V::Null,
        };
        if method == "initialize" && !self.initialized && self.requests.is_empty() {
            return Some(self.send(p, json!({"op":"init"})));
        }
        if !self.initialized || !params.is_object() {
            return Some(fail(id, -32600, "Initialize first and provide an object"));
        }
        match method {
            "session/new" | "session/load" | "session/resume" => {
                let new = method == "session/new";
                if !new && (sid.is_empty() || self.sessions.contains_key(&sid)) {
                    return Some(fail(id, -32602, "Missing or already attached session"));
                }
                let reattach = &params["_meta"][REATTACH];
                if method == "session/resume" && reattach.is_object() {
                    // The agent is not called, so nothing here launches anything: the
                    // tag only labels this client's own events, as the old process did.
                    let (Some(tag), Some(after)) =
                        (reattach["tag"].as_str(), reattach["after"].as_u64())
                    else {
                        return Some(fail(id, -32602, "Reattach needs a tag and after"));
                    };
                    let prompt = &reattach["prompt"];
                    let session = Session {
                        tag: tag.into(),
                        seq: after,
                        seen: reattach["seen"].as_u64().unwrap_or(after).max(after),
                        busy: !prompt.is_null(),
                        waiting: (!prompt.is_null()).then(|| (prompt.clone(), None)),
                        ..Default::default()
                    };
                    self.sessions.insert(sid.clone(), session);
                    p.method = "reattach".into();
                    p.params = json!({"boot": reattach["boot"]});
                    return Some(self.send(p, json!({"op":"attach","session":sid,"after":after})));
                }
                // Only operator-pinned commands and directories exist on the agent machine.
                p.tag = Uuid::new_v4().to_string();
                let servers: Vec<_> = self
                    .servers
                    .iter()
                    .map(|server| {
                        let mut entry = json!(server);
                        entry["env"] = json!([{"name":"ACP_SESSION_TAG","value":p.tag}]);
                        entry
                    })
                    .collect();
                params = json!({"mcpServers":servers});
                if let Some(cwd) = &self.cwd {
                    params["cwd"] = json!(cwd);
                }
                if !new {
                    params["sessionId"] = json!(sid);
                    p.params = params;
                    self.sessions.insert(
                        sid.clone(),
                        Session {
                            tag: p.tag.clone(),
                            ..Default::default()
                        },
                    );
                    return Some(self.send(p, json!({"op":"attach","session":sid})));
                }
                p.session.clear();
            }
            "session/list" => {
                params = params
                    .get("cursor")
                    .map_or_else(|| json!({}), |cursor| json!({"cursor":cursor}));
            }
            "session/prompt"
            | "session/set_mode"
            | "session/set_config_option"
            | "session/set_model"
            | "session/close" => {
                if !active {
                    return Some(fail(id, -32602, "Load the session first"));
                }
                if method == "session/prompt"
                    && std::mem::replace(&mut self.sessions.get_mut(&sid)?.busy, true)
                {
                    return Some(fail(id, -32000, "A turn is already running"));
                }
            }
            _ => return Some(fail(id, -32601, "Unsupported ACP method")),
        }
        let turn = Uuid::new_v4().to_string();
        if method == "session/prompt" {
            p.params = json!({"turn": turn});
        }
        Some(self.send(
            p,
            json!({"op":"call","method":method,"params":params,"ordered":true,"turn":turn}),
        ))
    }

    fn host(&mut self, mut msg: V) -> Option<Send> {
        if let Some(sid) = msg["session"].as_str() {
            let session = self.sessions.get_mut(sid)?;
            let seq = msg["seq"].as_u64()?;
            if seq <= session.seq {
                return None; // a second feed of the same log
            }
            session.seq = seq;
            if let Some(resolved) = msg.get("resolved") {
                self.permissions
                    .retain(|_, (req, s, _)| req != resolved || s != sid);
            }
            if let Some((prompt, turn)) = &mut session.waiting {
                let ended = turn
                    .as_ref()
                    .is_some_and(|t| *t == "*" || *t == msg["turn"]);
                let reply = if let Some(start) = msg.get("start") {
                    turn.get_or_insert(start.clone());
                    None
                } else if let (Some(end), true) = (msg.get("end"), ended) {
                    let mut reply = end.clone();
                    reply["jsonrpc"] = json!("2.0");
                    reply["id"] = prompt.clone();
                    Some(reply)
                } else if turn.is_none() && session.ready && seq >= session.replay {
                    Some(not_sent(prompt))
                } else {
                    None
                };
                if let Some(reply) = reply {
                    session.waiting = None;
                    session.busy = false;
                    self.deferred.push((sid.into(), 0, reply));
                }
            }
            let mut event = msg.get("msg")?.clone();
            if event["params"]["sessionId"] != sid {
                return None;
            }
            let question = event["method"] == "elicitation/create";
            if event["method"] == "session/request_permission" || question {
                // The same key for the same event, so a replayed request keeps it; the
                // boot keeps a late answer from reaching a new host's request.
                let key = format!("{}:{sid}:{seq}", self.boot);
                let options = if question {
                    json!(ELICITATION)
                } else {
                    event["params"]["options"].clone()
                };
                self.permissions
                    .insert(key.clone(), (event["id"].clone(), sid.into(), options));
                event["id"] = key.into();
            } else if event["method"] != "session/update" {
                return None;
            }
            if seq <= session.seen {
                return None; // the client had it from the process before
            }
            event["params"]["_meta"][TAG] = json!(session.tag);
            event["params"]["_meta"][SEQ] = json!(seq);
            event["params"]["_meta"][BOOT] = json!(self.boot);
            return Some(Send::Client(event));
        }
        let mut p = self.requests.remove(&msg["id"].as_u64()?)?;
        if p.method == "rejoin" {
            return self.rejoined(&p, &msg);
        }
        if p.method == "reattach" {
            return self.reattached(p, &msg);
        }
        let method = p.method.as_str();
        let sid = &p.session;
        let opening = matches!(method, "session/load" | "session/resume" | "session/new");
        let success = msg.get("error").is_none();
        if opening && !success {
            self.sessions.remove(sid);
        }
        if method == "session/prompt" {
            self.sessions.get_mut(sid)?.busy = false;
        }
        if success {
            if method == "initialize" {
                if msg["result"]["protocolVersion"] != 1 {
                    return Some(fail(&p.id, -32000, "Expected an ACP v1 agent"));
                }
                self.initialized = true;
                let caps = &mut msg["result"]["agentCapabilities"];
                let mut supported = json!({});
                for name in ["list", "resume", "close"] {
                    if let Some(cap) = caps["sessionCapabilities"].get(name) {
                        supported[name] = cap.clone();
                    }
                }
                caps["sessionCapabilities"] = supported;
                caps["mcpCapabilities"] = json!({});
                msg["result"]["authMethods"] = json!([]);
            } else if method == "session/new" && sid.is_empty() {
                let Some(s) = msg["result"]["sessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                else {
                    return Some(fail(&p.id, -32000, "Agent returned no session"));
                };
                if self.sessions.contains_key(s) {
                    return Some(fail(&p.id, -32000, "Session already attached"));
                }
                self.sessions.insert(
                    s.into(),
                    Session {
                        tag: p.tag.clone(),
                        ..Default::default()
                    },
                );
                let s = s.to_owned();
                p.session = s.clone();
                p.params = msg["result"].take();
                return Some(self.send(p, json!({"op":"attach","session":s,"after":0})));
            } else if opening {
                let session = self.sessions.get_mut(sid)?;
                if !p.params.is_null() {
                    if let Some(boot) = msg["result"]["boot"].as_str() {
                        self.boot = boot.into();
                    }
                    if method != "session/new" {
                        session.seq = msg["result"]["latest"].as_u64()?;
                        let call =
                            json!({"op":"call","method":method,"params":p.params,"ordered":true});
                        p.params = V::Null;
                        return Some(self.send(p, call));
                    }
                    msg["result"] = p.params;
                }
                session.ready = true;
                msg["result"]["_meta"][TAG] = json!(session.tag);
                msg["result"]["_meta"][BOOT] = json!(self.boot);
                msg["result"]["_meta"][SEQ] = json!(session.seq);
            } else if method == "session/close" {
                self.sessions.remove(sid);
                self.permissions.retain(|_, (_, s, _)| s != sid);
            }
        }
        msg["jsonrpc"] = json!("2.0");
        msg["id"] = p.id;
        let through = msg
            .as_object_mut()?
            .remove("through")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if self.sessions.get(sid).is_some_and(|s| s.seq < through) {
            self.deferred.push((sid.clone(), through, msg));
            return None;
        }
        Some(Send::Client(msg))
    }

    /// The host went away: attach each ready session again from its first event.
    /// What reached the client is not sent again, and a prompt in flight waits for its
    /// turn's end, until [`Self::rejoined`] tells whether the host restarted.
    fn rejoin(&mut self) -> Vec<Send> {
        let mut sends = Vec::new();
        for (_, p) in std::mem::take(&mut self.requests) {
            match self.sessions.get_mut(&p.session) {
                _ if p.method == "rejoin" => {}
                Some(session) if p.method == "session/prompt" && session.ready => {
                    session.waiting = Some((p.id, Some(p.params["turn"].clone())));
                }
                _ => sends.push(Send::Client(lost(&p.id))),
            }
        }
        self.permissions.clear();
        self.sessions.retain(|_, session| session.ready);
        let ids: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in ids {
            let session = self.sessions.get_mut(&sid).expect("listed");
            session.seen = session.seen.max(session.seq);
            session.seq = 0;
            let p = Pending {
                id: V::Null,
                method: "rejoin".into(),
                session: sid.clone(),
                tag: String::new(),
                params: json!({"boot": self.boot}),
            };
            sends.push(self.send(p, json!({"op":"attach","session":sid,"after":0})));
        }
        sends
    }

    /// A session attached again. A new host has none of its events or turns: its
    /// events are all new, and the answers that waited on the old host are lost.
    fn rejoined(&mut self, p: &Pending, msg: &V) -> Option<Send> {
        let boot = msg["result"]["boot"].as_str()?.to_owned();
        let restarted = p.params["boot"] != boot.as_str();
        self.boot = boot;
        let sid = &p.session;
        let session = self.sessions.get_mut(sid)?;
        session.replay = msg["result"]["latest"].as_u64().unwrap_or(0);
        if restarted {
            session.seen = 0;
            session.busy = false;
            for deferred in self.deferred.iter_mut().filter(|(s, ..)| s == sid) {
                *deferred = (sid.clone(), 0, lost(&deferred.2["id"]));
            }
            if let Some((prompt, _)) = session.waiting.take() {
                self.deferred.push((sid.clone(), 0, lost(&prompt)));
            }
        }
        None
    }

    /// Answer a reattach once its replay is through, so the questions it holds are
    /// known before any answer: it fails if the host restarted since the client's
    /// boot, as its turns and events are gone; the client resumes instead.
    fn reattached(&mut self, p: Pending, msg: &V) -> Option<Send> {
        let sid = &p.session;
        let attached = &msg["result"];
        if attached["boot"].is_null() || attached["boot"] != p.params["boot"] {
            self.sessions.remove(sid);
            return Some(fail(
                &p.id,
                -32002,
                "The desk restarted: resume the session",
            ));
        }
        self.boot = attached["boot"].as_str()?.into();
        let gap = attached["gap"] == true;
        let session = self.sessions.get_mut(sid)?;
        session.ready = true;
        session.replay = attached["latest"].as_u64()?;
        let mut result = json!({"_meta":{TAG:session.tag,BOOT:self.boot,SEQ:session.replay}});
        if gap {
            result["_meta"][GAP] = json!(true);
        }
        let reply = json!({"jsonrpc":"2.0","id":p.id,"result":result});
        self.deferred.push((sid.clone(), session.replay, reply));
        if let Some((prompt, turn)) = &mut session.waiting {
            if gap {
                // Its start may be among the lost events; only a running turn makes many.
                turn.get_or_insert(json!("*"));
            } else if turn.is_none() && session.replay <= session.seq {
                let reply = not_sent(prompt);
                session.waiting = None;
                session.busy = false;
                self.deferred.push((sid.clone(), 0, reply));
            }
        }
        None
    }
}

/// The answer to a prompt the host never received. It is not sent again.
fn not_sent(prompt: &V) -> V {
    json!({"jsonrpc":"2.0","id":prompt,"error":{"code":-32003,
        "message":"The connection dropped before the desk received this message; it was not resent"}})
}

async fn write(out: &mut (impl AsyncWrite + Unpin), value: &V) -> anyhow::Result<()> {
    out.write_all(format!("{value}\n").as_bytes()).await?;
    out.flush().await?;
    Ok(())
}

type Events = tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>;

/// Connect to the host, waiting up to [`RECONNECT`] for its socket to listen.
async fn connect(socket: &Path) -> anyhow::Result<(Events, tokio::net::unix::OwnedWriteHalf)> {
    let start = std::time::Instant::now();
    loop {
        match tokio::net::UnixStream::connect(socket).await {
            Ok(stream) => {
                let (read, write) = stream.into_split();
                return Ok((BufReader::new(read).lines(), write));
            }
            Err(err) if start.elapsed() >= RECONNECT => {
                anyhow::bail!("No agent host at {}: {err}", socket.display())
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
        }
    }
}

/// Proxy an ACP client to the named agent without trusting client-supplied launch data.
pub async fn serve(
    socket: &Path,
    agent: &str,
    cwd: Option<&Path>,
    config: Option<&Path>,
) -> anyhow::Result<()> {
    proxy(
        socket,
        agent,
        cwd,
        config,
        tokio::io::stdin(),
        tokio::io::stdout(),
    )
    .await
}

pub(crate) async fn proxy(
    socket: &Path,
    agent: &str,
    cwd: Option<&Path>,
    config: Option<&Path>,
    input: impl tokio::io::AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> anyhow::Result<()> {
    let mut bridge = Bridge {
        cwd: cwd.map(Path::to_owned),
        ..Default::default()
    };
    if let Some(path) = config {
        bridge.servers = serde_json::from_slice(&std::fs::read(path)?)?;
    }
    anyhow::ensure!(
        cwd.is_none_or(Path::is_absolute) && bridge.servers.iter().all(|s| s.command.is_absolute()),
        "Use absolute host paths"
    );
    let (mut events, mut host) = connect(socket).await?;
    let mut input = BufReader::new(input).lines();
    loop {
        let sends = tokio::select! {
            line=input.next_line()=> {
                let Some(line)=line? else {return Ok(());};
                Vec::from_iter(match serde_json::from_str(&line) {
                    Ok(v)=>bridge.client(v),
                    Err(_)=>Some(fail(&V::Null,-32700,"Invalid JSON")),
                })
            }
            line=events.next_line()=> match line.ok().flatten().map(|l| serde_json::from_str(&l)) {
                Some(Ok(event)) => Vec::from_iter(bridge.host(event)),
                // Gone, or cut off mid-line as it stopped.
                _ => {
                    (events, host) = connect(socket).await?;
                    bridge.rejoin()
                }
            }
        };
        for send in sends {
            match send {
                Send::Client(v) => write(&mut output, &v).await?,
                Send::Host(mut v) => {
                    v["agent"] = json!(agent);
                    // A host that went away is noticed on the read side, which rejoins.
                    let _ = write(&mut host, &v).await;
                }
            }
        }
        while let Some(i) = bridge
            .deferred
            .iter()
            .position(|(s, n, _)| bridge.sessions.get(s).is_none_or(|state| state.seq >= *n))
        {
            write(&mut output, &bridge.deferred.remove(i).2).await?;
        }
    }
}
