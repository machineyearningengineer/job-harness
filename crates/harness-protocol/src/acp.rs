//! An ACP stdio client of the durable host. This process owns no agent and
//! never retries a turn. Dropping the connection leaves work running there.
use serde::{Deserialize, Serialize};
use serde_json::{Value as V, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use uuid::Uuid;

const TAG: &str = "org.job-harness/acp-session";
/// Marks a held `elicitation/create` (a question) among the held permission requests.
const ELICITATION: &str = "elicitation/create";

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
}

enum Send {
    Client(V),
    Host(V),
}

fn fail(id: &V, code: i32, message: &str) -> Send {
    Send::Client(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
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
        Some(self.send(p,json!({"op":"call","method":method,"params":params,"ordered":true,"turn":Uuid::new_v4().to_string()})))
    }

    fn host(&mut self, mut msg: V) -> Option<Send> {
        if let Some(sid) = msg["session"].as_str() {
            let session = self.sessions.get_mut(sid)?;
            session.seq = msg["seq"].as_u64()?;
            if let Some(resolved) = msg.get("resolved") {
                self.permissions
                    .retain(|_, (req, s, _)| req != resolved || s != sid);
            }
            let mut event = msg.get("msg")?.clone();
            if event["params"]["sessionId"] != sid {
                return None;
            }
            let question = event["method"] == "elicitation/create";
            if event["method"] == "session/request_permission" || question {
                let key = Uuid::new_v4().to_string();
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
            event["params"]["_meta"][TAG] = json!(session.tag);
            return Some(Send::Client(event));
        }
        let mut p = self.requests.remove(&msg["id"].as_u64()?)?;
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
}

async fn write(out: &mut (impl AsyncWrite + Unpin), value: &V) -> anyhow::Result<()> {
    out.write_all(format!("{value}\n").as_bytes()).await?;
    out.flush().await?;
    Ok(())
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
    let stream = tokio::net::UnixStream::connect(socket).await?;
    let (read, mut host) = stream.into_split();
    let mut events = BufReader::new(read).lines();
    let mut input = BufReader::new(input).lines();
    loop {
        let action = tokio::select! {
            line=input.next_line()=> {
                let Some(line)=line? else {return Ok(());};
                match serde_json::from_str(&line) {
                    Ok(v)=>bridge.client(v),
                    Err(_)=>Some(fail(&V::Null,-32700,"Invalid JSON")),
                }
            }
            line=events.next_line()=> {
                let Some(line)=line? else {anyhow::bail!("Agent host disconnected")};
                bridge.host(serde_json::from_str(&line)?)
            }
        };
        match action {
            Some(Send::Client(v)) => write(&mut output, &v).await?,
            Some(Send::Host(mut v)) => {
                v["agent"] = json!(agent);
                write(&mut host, &v).await?;
            }
            None => {}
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
