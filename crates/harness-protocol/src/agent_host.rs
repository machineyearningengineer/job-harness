//! `jh agent-host`: keeps a user's ACP agents (Agent Client Protocol: JSON-RPC over
//! stdio) running so a chat turn outlives the app's connection, as T3 Code's server
//! does. It runs as the agent's user, listens on a 0600 Unix socket, and speaks JSON
//! lines to the app:
//!
//! - `{"id":1,"op":"agents"}` starts each configured agent and answers
//!   `{"result":{"agents":[{"name","init"|"error"}]}}`; `init` is the agent's own
//!   `initialize` result, so the app can see what it supports.
//! - `{"id":2,"op":"call","agent","method","params","turn"}` sends one ACP request and
//!   answers with its `result` or `error`. A `session/prompt` also logs `{"start","turn"}`
//!   in the session's event log as it begins, and ends it, even when it failed, as
//!   `{"end","turn"}` with the call's `turn`, so a client that was away sees whether
//!   its prompt arrived, how it ended and which turn it was.
//!   A session the agent no longer has (it was restarted) is opened again first with
//!   `session/resume` or `session/load`, without replaying its history to clients.
//!   An agent that can close and reopen sessions has each session with nothing in
//!   flight for [`SESSION_IDLE_CLOSE`] closed, which frees what it holds (such as its
//!   MCP servers); the next call reopens it the same way, with the same `cwd` and
//!   `mcpServers`.
//! - `{"op":"notify","agent","method","params"}` sends an ACP notification, such as
//!   `session/cancel`.
//! - `{"op":"respond","agent","request","result"}` answers the agent's
//!   `session/request_permission` (the first answer wins).
//! - `{"id":3,"op":"attach","agent","session","after":N}` answers
//!   `{"result":{"gap","latest","boot"}}` and then streams
//!   `{"agent","session","seq", "msg"|"start"|"end"|"resolved"}` for every event after `N`:
//!   first from a bounded replay buffer, then live. Leave `after` out to start from now.
//!   `gap` means some events after `N` are gone: reload the session with
//!   `session/load`. `boot` names this run of the host; when it changes, the host
//!   restarted and its turns and events are gone. A client that falls too far behind is
//!   disconnected; it reattaches from the last seq it saw.
//!
//! Each session's `cwd` and `mcpServers` are kept in a 0600 file beside the socket, so
//! a restarted host reopens it the same way. A host whose own executable was replaced
//! stops taking new requests once none is running, hangs up and exits with
//! [`SWITCH_EXIT`], for its service manager to start the new build; `jh acp` reconnects.
//!
//! Nothing here knows which agent it runs.
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::{broadcast, mpsc, oneshot, watch},
};

/// Each session keeps at most this many events for replay...
pub const REPLAY_EVENTS: usize = 1000;
/// ...and at most this many bytes of them.
pub const REPLAY_BYTES: usize = 4 << 20;
/// A permission request nobody answers is cancelled after this; the turn goes on.
pub const PERMISSION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// An agent with no client, no request in flight and no output for this long is
/// stopped. The next call starts it again; its sessions come back with `session/load`.
pub const AGENT_IDLE_EXIT: Duration = Duration::from_secs(30 * 60);
/// An open session with no request in flight for this long is closed in its agent.
pub const SESSION_IDLE_CLOSE: Duration = Duration::from_secs(10 * 60);
/// The exit status of a host that stopped for its replaced executable.
pub const SWITCH_EXIT: i32 = 75;
/// Lines queued for one client before its attach streams wait (and then fall behind).
const OUTBOX: usize = 256;
/// How long a host stopping for a new build lets each client receive what is queued.
const CLOSE_FLUSH: Duration = Duration::from_secs(5);

type Line = Arc<str>;

/// One session's numbered events: the replay buffer and the live feed.
pub struct Log {
    seq: u64,
    events: VecDeque<(u64, Line)>,
    bytes: usize,
    live: broadcast::Sender<(u64, Line)>,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            seq: 0,
            events: VecDeque::new(),
            bytes: 0,
            live: broadcast::channel(1024).0,
        }
    }
}

impl Log {
    /// Number `body` and keep the buffer within [`REPLAY_EVENTS`] and [`REPLAY_BYTES`].
    pub fn push(&mut self, mut body: Value) -> u64 {
        self.seq += 1;
        body["seq"] = json!(self.seq);
        let line: Line = body.to_string().into();
        self.bytes += line.len();
        self.events.push_back((self.seq, line.clone()));
        while self.events.len() > REPLAY_EVENTS || self.bytes > REPLAY_BYTES {
            let Some((_, old)) = self.events.pop_front() else {
                break;
            };
            self.bytes -= old.len();
        }
        let _ = self.live.send((self.seq, line));
        self.seq
    }

    /// The events after `after` (all new ones when `None`), whether some of them were
    /// already dropped, the latest seq, and a live feed from here on.
    #[allow(clippy::type_complexity)]
    pub fn since(
        &self,
        after: Option<u64>,
    ) -> (
        Vec<(u64, Line)>,
        bool,
        u64,
        broadcast::Receiver<(u64, Line)>,
    ) {
        let after = after.unwrap_or(self.seq);
        let oldest = self.events.front().map_or(self.seq + 1, |(seq, _)| *seq);
        // Past the latest seq: this log restarted, so what came after `after` is gone.
        let gap = after + 1 < oldest && after < self.seq || after > self.seq;
        let events = self
            .events
            .iter()
            .filter(|(seq, _)| *seq > after)
            .cloned()
            .collect();
        (events, gap, self.seq, self.live.subscribe())
    }
}

/// A permission request's session and its timeout task.
type Waiting = (String, tokio::task::JoinHandle<()>);
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;
type Sessions = Arc<Mutex<Opened>>;
type Outbox = mpsc::Sender<Option<String>>;

/// An open session: when it was last used and its requests in flight.
struct Use {
    used: Instant,
    busy: usize,
}

/// The sessions an agent process has open and those it is opening again (whose
/// replayed history is not logged).
#[derive(Default)]
struct Opened {
    open: HashMap<String, Use>,
    quiet: HashSet<String>,
}

/// The `cwd` and `mcpServers` each agent's sessions were opened with, kept in `file`.
struct Hows {
    file: std::path::PathBuf,
    map: Mutex<HashMap<String, HashMap<String, Value>>>,
}

impl Hows {
    fn load(file: std::path::PathBuf) -> Self {
        let map = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            file,
            map: Mutex::new(map),
        }
    }

    fn get(&self, agent: &str, session: &str) -> Option<Value> {
        self.map.lock().unwrap().get(agent)?.get(session).cloned()
    }

    fn set(&self, agent: &str, session: &str, how: Option<Value>) {
        let mut map = self.map.lock().unwrap();
        let sessions = map.entry(agent.to_owned()).or_default();
        match how {
            Some(how) => sessions.insert(session.to_owned(), how),
            None => sessions.remove(session),
        };
        let part = self.file.with_extension("part");
        let saved = (|| {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&part)?
                .write_all(&serde_json::to_vec(&*map)?)?;
            std::fs::rename(&part, &self.file)
        })();
        if let Err(err) = saved {
            eprintln!("job-harness: could not save how to reopen sessions: {err}");
        }
    }
}
struct Proc {
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    next_id: AtomicU64,
    pending: Pending,
    init: Value,
    used: Arc<Mutex<Instant>>,
    sessions: Sessions,
    agent: String,
    hows: Arc<Hows>,
    _child: tokio::process::Child,
}

impl Proc {
    async fn request(&self, method: &str, params: Value) -> Value {
        let reply = self
            .start(&mut *self.stdin.lock().await, method, params)
            .await;
        Self::reply(reply).await
    }

    /// Write a request while the caller holds `stdin`; its reply comes on the channel.
    async fn start(
        &self,
        stdin: &mut ChildStdin,
        method: &str,
        mut params: Value,
    ) -> Result<oneshot::Receiver<Value>, Value> {
        if matches!(method, "session/new" | "session/load" | "session/resume") {
            if params.get("cwd").is_none() {
                params["cwd"] = json!(std::env::var("HOME").unwrap_or_else(|_| "/".into()));
            }
            if params.get("mcpServers").is_none() {
                params["mcpServers"] = json!([]);
            }
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        match write_to(stdin, &request).await {
            Ok(()) => Ok(rx),
            Err(err) => {
                self.pending.lock().unwrap().remove(&id);
                Err(error(err))
            }
        }
    }

    async fn reply(started: Result<oneshot::Receiver<Value>, Value>) -> Value {
        match started {
            Ok(rx) => rx.await.unwrap_or_else(|_| error("The agent exited")),
            Err(err) => err,
        }
    }

    /// How this agent reopens a session it has forgotten, if it can.
    fn reopen(&self) -> Option<&'static str> {
        let caps = &self.init["agentCapabilities"];
        if caps["sessionCapabilities"].get("resume").is_some() {
            Some("session/resume")
        } else if caps["loadSession"] == true {
            Some("session/load")
        } else {
            None
        }
    }
}

struct Agent {
    name: String,
    command: String,
    proc: tokio::sync::Mutex<Option<Arc<Proc>>>,
}

struct Host {
    /// Names this run, so a client can tell the host restarted.
    boot: String,
    agents: Vec<Agent>,
    logs: Mutex<HashMap<(String, String), Log>>,
    /// Permission requests waiting for an answer, with their timeout task.
    waiting: Mutex<HashMap<(String, String), Waiting>>,
    clients: AtomicU64,
    hows: Arc<Hows>,
    /// This executable and its identity when the host started.
    exe: Option<(std::path::PathBuf, FileId)>,
    /// Requests that may start agent work, running now.
    active: AtomicU64,
    /// Set while stopping for a new build: such requests are refused.
    draining: AtomicBool,
    /// Turns true when the host stops, which hangs up on every client.
    closing: watch::Sender<bool>,
}

type FileId = (u64, i64, i64);

fn file_id(path: &std::path::Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.ino(), meta.mtime(), meta.mtime_nsec()))
}

/// Counts a request in [`Host::active`] until dropped.
struct Active<'a>(&'a AtomicU64);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `NAME=COMMAND` pairs. Each command runs with `sh -lc`, so it finds what the
/// user's login shell finds.
pub fn parse_agents(specs: &[String]) -> anyhow::Result<Vec<(String, String)>> {
    specs
        .iter()
        .map(|spec| {
            let (name, command) = spec
                .split_once('=')
                .filter(|(name, command)| !name.is_empty() && !command.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("--agent takes NAME=COMMAND, got '{spec}'"))?;
            Ok((name.to_owned(), command.to_owned()))
        })
        .collect()
}

/// An agent may stop once idle long enough with nothing in flight and no client.
pub fn idle_for_exit(idle: Duration, in_flight: usize, clients: u64) -> bool {
    idle >= AGENT_IDLE_EXIT && in_flight == 0 && clients == 0
}

fn error(message: impl std::fmt::Display) -> Value {
    json!({"error":{"code":-32000,"message":message.to_string()}})
}

async fn write_line(stdin: &tokio::sync::Mutex<ChildStdin>, msg: &Value) -> std::io::Result<()> {
    write_to(&mut *stdin.lock().await, msg).await
}

async fn write_to(stdin: &mut ChildStdin, msg: &Value) -> std::io::Result<()> {
    stdin.write_all(format!("{msg}\n").as_bytes()).await?;
    stdin.flush().await
}

impl Host {
    fn agent(&self, name: &str) -> anyhow::Result<&Agent> {
        self.agents
            .iter()
            .find(|agent| agent.name == name)
            .ok_or_else(|| anyhow::anyhow!("No agent named '{name}' on this host"))
    }

    fn log(&self, agent: &str, session: &str, mut body: Value) {
        if self.agent(agent).is_err() {
            return;
        }
        body["agent"] = json!(agent);
        body["session"] = json!(session);
        let mut logs = self.logs.lock().unwrap();
        logs.entry((agent.to_owned(), session.to_owned()))
            .or_default()
            .push(body);
    }

    /// The agent's process, started and initialized first if it is not running.
    async fn proc(self: &Arc<Self>, name: &str) -> anyhow::Result<Arc<Proc>> {
        let agent = self.agent(name)?;
        let mut slot = agent.proc.lock().await;
        if let Some(proc) = slot.as_ref() {
            *proc.used.lock().unwrap() = Instant::now();
            return Ok(proc.clone());
        }
        let mut child = Command::new("sh")
            .args(["-lc", &agent.command])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| anyhow::anyhow!("Could not start '{}': {err}", agent.command))?;
        let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().unwrap()));
        let stdout = child.stdout.take().unwrap();
        let pending = Pending::default();
        let used = Arc::new(Mutex::new(Instant::now()));
        let sessions = Sessions::default();
        let (init_tx, init_rx) = oneshot::channel();
        pending.lock().unwrap().insert(0, init_tx);
        tokio::spawn(self.clone().read_agent(
            name.to_owned(),
            stdout,
            stdin.clone(),
            pending.clone(),
            used.clone(),
            sessions.clone(),
        ));
        // The agent works on its own host: the client offers no files or terminals.
        let init = json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "protocolVersion":1,
            "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false,
                "elicitation":{"form":{}}},
            "clientInfo":{"name":"job-harness","version":env!("CARGO_PKG_VERSION")}}});
        write_line(&stdin, &init).await?;
        let reply = tokio::time::timeout(Duration::from_secs(120), init_rx)
            .await
            .map_err(|_| anyhow::anyhow!("{name} did not answer initialize"))?
            .map_err(|_| anyhow::anyhow!("{name} exited while starting"))?;
        if let Some(error) = reply.get("error") {
            anyhow::bail!("{name} could not start: {error}");
        }
        let proc = Arc::new(Proc {
            stdin,
            next_id: AtomicU64::new(1),
            pending,
            init: reply["result"].clone(),
            used,
            sessions,
            agent: name.to_owned(),
            hows: self.hows.clone(),
            _child: child,
        });
        *slot = Some(proc.clone());
        Ok(proc)
    }

    /// Route the agent's output: replies to their callers, session updates and
    /// permission requests to the session's log.
    async fn read_agent(
        self: Arc<Self>,
        name: String,
        stdout: tokio::process::ChildStdout,
        stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
        pending: Pending,
        used: Arc<Mutex<Instant>>,
        sessions: Sessions,
    ) {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            *used.lock().unwrap() = Instant::now();
            let session = msg["params"]["sessionId"].as_str().map(str::to_owned);
            match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
                (None, Some(id)) => {
                    let waiter = id
                        .as_u64()
                        .and_then(|id| pending.lock().unwrap().remove(&id));
                    if let Some(waiter) = waiter {
                        let _ = waiter.send(msg);
                    }
                }
                (
                    Some(method @ ("session/request_permission" | "elicitation/create")),
                    Some(id),
                ) if session.is_some() => {
                    let session = session.unwrap();
                    let cancelled = if method == "elicitation/create" {
                        json!({"action":"cancel"})
                    } else {
                        json!({"outcome":{"outcome":"cancelled"}})
                    };
                    self.wait_for_answer(&name, &session, id.clone(), cancelled);
                    self.log(&name, &session, json!({"msg": msg}));
                }
                (Some(method), Some(id)) => {
                    // fs/* and terminal/* were declined in initialize.
                    let refusal = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,
                        "message":format!("{method} is not offered by this client")}});
                    let _ = write_line(&stdin, &refusal).await;
                }
                (Some(_), None) => {
                    if let Some(session) = session
                        && !sessions.lock().unwrap().quiet.contains(&session)
                    {
                        self.log(&name, &session, json!({"msg": msg}));
                    }
                }
                (None, None) => {}
            }
        }
        // The agent exited: fail what waits on it; the next call starts it again.
        for (_, waiter) in pending.lock().unwrap().drain() {
            let _ = waiter.send(error(format!("{name} exited")));
        }
        if let Ok(agent) = self.agent(&name) {
            let mut slot = agent.proc.lock().await;
            if slot
                .as_ref()
                .is_some_and(|proc| Arc::ptr_eq(&proc.pending, &pending))
            {
                *slot = None;
            }
        }
    }

    /// Hold a permission request or question for an answer, cancelling it after
    /// [`PERMISSION_TIMEOUT`].
    fn wait_for_answer(
        self: &Arc<Self>,
        agent: &str,
        session: &str,
        request: Value,
        cancelled: Value,
    ) {
        let host = self.clone();
        let (name, id) = (agent.to_owned(), request.clone());
        let timeout = tokio::spawn(async move {
            tokio::time::sleep(PERMISSION_TIMEOUT).await;
            host.respond(&name, id, cancelled).await;
        });
        let key = (agent.to_owned(), request.to_string());
        self.waiting
            .lock()
            .unwrap()
            .insert(key, (session.to_owned(), timeout));
    }

    async fn respond(&self, agent: &str, request: Value, result: Value) {
        let key = (agent.to_owned(), request.to_string());
        let Some((session, timeout)) = self.waiting.lock().unwrap().remove(&key) else {
            return; // already answered, by another client or the timeout
        };
        timeout.abort();
        self.log(agent, &session, json!({"resolved": request}));
        let proc = match self.agent(agent) {
            Ok(agent) => agent.proc.lock().await.clone(),
            Err(_) => None,
        };
        if let Some(proc) = proc {
            let answer = json!({"jsonrpc":"2.0","id":request,"result":result});
            let _ = write_line(&proc.stdin, &answer).await;
        }
    }

    /// Send one request; a `session/prompt` logs its start and its end, whatever happened.
    async fn call(
        self: &Arc<Self>,
        agent: &str,
        method: &str,
        params: Value,
        turn: Value,
    ) -> Value {
        // A client that reconnects learns from this whether its prompt arrived.
        if method == "session/prompt"
            && let Some(session) = params["sessionId"].as_str()
        {
            self.log(agent, session, json!({"start": turn}));
        }
        let reply = match self.proc(agent).await {
            Ok(proc) => Self::send(&proc, method, &params).await,
            Err(err) => error(err),
        };
        let outcome = match reply.get("error") {
            Some(error) => json!({"error": error}),
            None => json!({"result": reply.get("result").cloned().unwrap_or(Value::Null)}),
        };
        if method == "session/prompt"
            && let Some(session) = params["sessionId"].as_str()
        {
            self.log(agent, session, json!({"end": outcome, "turn": turn}));
        }
        outcome
    }

    /// Send `method`, first reopening its session if this process does not have it,
    /// as after the agent was restarted, stopped while idle or closed the session.
    /// Which sessions are open changes only while `stdin` is held, so a request and
    /// the idle close of its session cannot pass each other.
    async fn send(proc: &Proc, method: &str, params: &Value) -> Value {
        let opening = matches!(method, "session/new" | "session/load" | "session/resume");
        let Some(session) = params["sessionId"].as_str().filter(|_| !opening) else {
            let reply = proc.request(method, params.clone()).await;
            let opened = if method == "session/new" {
                &reply["result"]["sessionId"]
            } else {
                &params["sessionId"]
            };
            if let (None, Some(opened)) = (reply.get("error"), opened.as_str()) {
                let mut how = json!({});
                for key in ["cwd", "mcpServers"] {
                    if let Some(value) = params.get(key) {
                        how[key] = value.clone();
                    }
                }
                let mut sessions = proc.sessions.lock().unwrap();
                let open = Use {
                    used: Instant::now(),
                    busy: 0,
                };
                sessions.open.entry(opened.to_owned()).or_insert(open);
                proc.hows.set(&proc.agent, opened, Some(how));
            }
            return reply;
        };
        let mut stdin = proc.stdin.lock().await;
        let reopen = {
            let mut sessions = proc.sessions.lock().unwrap();
            if let Some(open) = sessions.open.get_mut(session) {
                open.busy += 1;
                None
            } else if method == "session/close" {
                return json!({"result":{}}); // already closed
            } else if let Some(reopen) = proc.reopen() {
                // Its history comes back as updates; the clients have seen it already.
                sessions.quiet.insert(session.to_owned());
                let open = Use {
                    used: Instant::now(),
                    busy: 1,
                };
                sessions.open.insert(session.to_owned(), open);
                let mut how = proc.hows.get(&proc.agent, session).unwrap_or(json!({}));
                how["sessionId"] = json!(session);
                Some((reopen, how))
            } else {
                None
            }
        };
        let reply = match reopen {
            Some((reopen, how)) => {
                let started = proc.start(&mut stdin, reopen, how).await;
                drop(stdin);
                let reply = Proc::reply(started).await;
                {
                    let mut sessions = proc.sessions.lock().unwrap();
                    sessions.quiet.remove(session);
                    if reply.get("error").is_some() {
                        sessions.open.remove(session);
                        return reply;
                    }
                }
                proc.request(method, params.clone()).await
            }
            None => {
                let started = proc.start(&mut stdin, method, params.clone()).await;
                drop(stdin);
                Proc::reply(started).await
            }
        };
        let mut sessions = proc.sessions.lock().unwrap();
        if method == "session/close" && reply.get("error").is_none() {
            sessions.open.remove(session);
            proc.hows.set(&proc.agent, session, None);
        } else if let Some(open) = sessions.open.get_mut(session) {
            open.busy = open.busy.saturating_sub(1);
            open.used = Instant::now();
        }
        reply
    }

    /// Close the sessions idle for `idle` in an agent that can reopen them.
    async fn close_idle(proc: &Proc, idle: Duration) {
        let caps = &proc.init["agentCapabilities"]["sessionCapabilities"];
        if caps.get("close").is_none() || proc.reopen().is_none() {
            return;
        }
        let mut stdin = proc.stdin.lock().await;
        let idle: Vec<String> = {
            let mut sessions = proc.sessions.lock().unwrap();
            let idle: Vec<String> = sessions
                .open
                .iter()
                .filter(|(_, open)| open.busy == 0 && open.used.elapsed() >= idle)
                .map(|(session, _)| session.clone())
                .collect();
            sessions.open.retain(|session, _| !idle.contains(session));
            idle
        };
        for session in idle {
            // The reply needs no answer: the session is closed either way.
            let _ = proc
                .start(&mut stdin, "session/close", json!({"sessionId": session}))
                .await;
        }
    }

    /// Close sessions idle for `session_idle`; stop agents idle for [`AGENT_IDLE_EXIT`].
    async fn reap(&self, session_idle: Duration) {
        for agent in &self.agents {
            let proc = agent.proc.lock().await.clone();
            if let Some(proc) = proc {
                Self::close_idle(&proc, session_idle).await;
            }
            let mut slot = agent.proc.lock().await;
            let idle = slot.as_ref().is_some_and(|proc| {
                idle_for_exit(
                    proc.used.lock().unwrap().elapsed(),
                    proc.pending.lock().unwrap().len(),
                    self.clients.load(Ordering::Relaxed),
                )
            });
            if idle {
                *slot = None; // dropping the child stops it
                // Its sessions come back with `session/load`, which replays them.
                let mut logs = self.logs.lock().unwrap();
                logs.retain(|(name, _), _| *name != agent.name);
            }
        }
    }

    /// Whether this host's executable was replaced since it started; not if it was
    /// only removed, as nothing could start in its place.
    fn replaced(&self) -> bool {
        self.exe
            .as_ref()
            .is_some_and(|(path, id)| file_id(path).is_some_and(|now| now != *id))
    }

    /// Refuse new agent work if none is running now; false, and nothing refused, if
    /// some is.
    fn drain(&self) -> bool {
        if self.active.load(Ordering::SeqCst) != 0 {
            return false;
        }
        self.draining.store(true, Ordering::SeqCst);
        if self.active.load(Ordering::SeqCst) == 0 {
            return true;
        }
        self.draining.store(false, Ordering::SeqCst);
        false
    }

    async fn client(self: Arc<Self>, stream: tokio::net::UnixStream) {
        self.clients.fetch_add(1, Ordering::Relaxed);
        let (read, mut write) = stream.into_split();
        let (out, mut outbox) = mpsc::channel::<Option<String>>(OUTBOX);
        // `None` closes the connection; dropping `write` shuts it down.
        let writer = tokio::spawn(async move {
            while let Some(Some(line)) = outbox.recv().await {
                if write
                    .write_all(format!("{line}\n").as_bytes())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut lines = BufReader::new(read).lines();
        let mut closing = self.closing.subscribe();
        let mut writer = writer;
        loop {
            let line = tokio::select! {
                line = lines.next_line() => Some(line),
                _ = closing.wait_for(|closing| *closing) => None,
            };
            let Some(line) = line else {
                // Hang up after what is queued, such as a turn's last events.
                let flushed = async {
                    let _ = out.send(None).await;
                    let _ = (&mut writer).await;
                };
                let _ = tokio::time::timeout(CLOSE_FLUSH, flushed).await;
                break;
            };
            let Ok(Some(line)) = line else { break };
            if let Ok(request) = serde_json::from_str::<Value>(&line) {
                // Requests run on: a prompt finishes, and logs its end, without its client.
                tokio::spawn(self.clone().handle(request, out.clone()));
            }
        }
        writer.abort(); // closes `out`, which ends this client's attach streams
        self.clients.fetch_sub(1, Ordering::Relaxed);
    }

    async fn handle(self: Arc<Self>, request: Value, out: Outbox) {
        let agent = request["agent"].as_str().unwrap_or_default().to_owned();
        let reply = async |mut body: Value| {
            body["id"] = request["id"].clone();
            let _ = out.send(Some(body.to_string())).await;
        };
        let op = request["op"].as_str().unwrap_or_default();
        let _active = if matches!(op, "init" | "agents" | "call") {
            self.active.fetch_add(1, Ordering::SeqCst);
            let active = Active(&self.active);
            if self.draining.load(Ordering::SeqCst) {
                let refused = "The desk is switching to a new build; this was not sent";
                return reply(json!({"error":{"code":-32003,"message":refused}})).await;
            }
            Some(active)
        } else {
            None
        };
        match op {
            "init" => {
                reply(match self.proc(&agent).await {
                    Ok(proc) => json!({"result":proc.init}),
                    Err(err) => error(err),
                })
                .await;
            }
            "agents" => {
                let mut agents = Vec::new();
                for agent in &self.agents {
                    agents.push(match self.proc(&agent.name).await {
                        Ok(proc) => json!({"name": agent.name, "init": proc.init}),
                        Err(err) => json!({"name": agent.name, "error": err.to_string()}),
                    });
                }
                reply(json!({"result":{"agents":agents}})).await;
            }
            "call" => {
                let method = request["method"].as_str().unwrap_or_default();
                let params = request["params"].clone();
                let mut outcome = self
                    .call(&agent, method, params, request["turn"].clone())
                    .await;
                // Attach and call have independent writers. An ACP client must receive
                // history and final updates before the corresponding RPC completes.
                if request["ordered"] == true
                    && let Some(session) = request["params"]["sessionId"].as_str()
                    && let Some(log) = self.logs.lock().unwrap().get(&(agent, session.to_owned()))
                {
                    outcome["through"] = json!(log.seq);
                }
                reply(outcome).await;
            }
            "notify" => {
                if let Ok(proc) = self.proc(&agent).await {
                    let note = json!({"jsonrpc":"2.0","method":request["method"],"params":request["params"]});
                    let _ = write_line(&proc.stdin, &note).await;
                }
            }
            "respond" => {
                self.respond(
                    &agent,
                    request["request"].clone(),
                    request["result"].clone(),
                )
                .await;
            }
            "attach" => {
                if let Err(err) = self.agent(&agent) {
                    return reply(error(err)).await;
                }
                let session = request["session"].as_str().unwrap_or_default().to_owned();
                let (events, gap, latest, mut live) = {
                    let mut logs = self.logs.lock().unwrap();
                    let log = logs.entry((agent, session)).or_default();
                    log.since(request["after"].as_u64())
                };
                reply(json!({"result":{"gap":gap,"latest":latest,"boot":self.boot}})).await;
                let mut last = latest;
                for (_, line) in events {
                    if out.send(Some(line.to_string())).await.is_err() {
                        return;
                    }
                }
                loop {
                    tokio::select! {
                        event = live.recv() => match event {
                            Ok((seq, line)) if seq > last => {
                                last = seq;
                                if out.send(Some(line.to_string())).await.is_err() {
                                    return;
                                }
                            }
                            Ok(_) => {}
                            // Too far behind: close, so the client reattaches from its last seq.
                            Err(_) => {
                                let _ = out.send(None).await;
                                return;
                            }
                        },
                        () = out.closed() => return,
                    }
                }
            }
            other => {
                reply(json!({"error":{"code":-32601,"message":format!("Unknown op '{other}'")}}))
                    .await
            }
        }
    }
}

/// Serve `agents` on a 0600 socket at `path`. It returns once this executable was
/// replaced and nothing was running; the caller exits with [`SWITCH_EXIT`].
pub async fn run(path: &std::path::Path, agents: Vec<(String, String)>) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    // The file this process runs, even if it was replaced since: then it switches at once.
    let id = file_id("/proc/self/exe".as_ref()).or_else(|| file_id(&exe));
    serve(path, agents, SESSION_IDLE_CLOSE, id.map(|id| (exe, id))).await
}

async fn serve(
    path: &std::path::Path,
    agents: Vec<(String, String)>,
    session_idle: Duration,
    exe: Option<(std::path::PathBuf, FileId)>,
) -> anyhow::Result<()> {
    let listener = crate::remote::bind_unix(path, 0o600)?;
    eprintln!(
        "job-harness {} agent host listening on unix:{}",
        env!("CARGO_PKG_VERSION"),
        path.display()
    );
    let host = Arc::new(Host {
        boot: uuid::Uuid::new_v4().to_string(),
        agents: agents
            .into_iter()
            .map(|(name, command)| Agent {
                name,
                command,
                proc: tokio::sync::Mutex::new(None),
            })
            .collect(),
        logs: Mutex::default(),
        waiting: Mutex::default(),
        clients: AtomicU64::new(0),
        hows: Arc::new(Hows::load(path.with_extension("sessions"))),
        exe,
        active: AtomicU64::new(0),
        draining: AtomicBool::new(false),
        closing: watch::channel(false).0,
    });
    let reaper = host.clone();
    let mut switched = tokio::spawn(async move {
        loop {
            tokio::time::sleep(session_idle.min(Duration::from_secs(60))).await;
            reaper.reap(session_idle).await;
            if reaper.replaced() && reaper.drain() {
                return;
            }
        }
    });
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                tokio::spawn(host.clone().client(accepted?.0));
            }
            ended = &mut switched => {
                // A reaper that panicked is a crash, not a new build.
                if let Err(err) = ended { std::panic::resume_unwind(err.into_panic()) }
                break;
            }
        }
    }
    drop(listener);
    eprintln!("job-harness agent host: a new build is installed; stopping for it");
    // A turn that just ended may still have events on their way to a client's queue.
    tokio::time::sleep(Duration::from_millis(500)).await;
    host.closing.send_replace(true);
    let flushing = std::time::Instant::now();
    while host.clients.load(Ordering::SeqCst) > 0 && flushing.elapsed() < CLOSE_FLUSH {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for agent in &host.agents {
        *agent.proc.lock().await = None; // dropping the child stops it
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_replay_buffer_keeps_the_newest_events_and_reports_a_gap() {
        let mut log = Log::default();
        for i in 0..REPLAY_EVENTS + 5 {
            log.push(json!({"n": i}));
        }
        let (events, gap, latest, _) = log.since(Some(0));
        assert!(gap);
        assert_eq!(
            (events.len(), events[0].0, latest),
            (REPLAY_EVENTS, 6, 1005)
        );
        let (events, gap, _, _) = log.since(Some(1000));
        assert!(!gap);
        let seqs: Vec<u64> = events.iter().map(|event| event.0).collect();
        assert_eq!(seqs, [1001, 1002, 1003, 1004, 1005]);
        let (events, gap, _, _) = log.since(None);
        assert!(!gap && events.is_empty());

        let mut big = Log::default();
        let chunk = "x".repeat(REPLAY_BYTES / 3);
        for _ in 0..4 {
            big.push(json!({"text": chunk}));
        }
        assert!(big.bytes <= REPLAY_BYTES);
        assert_eq!(big.events.len(), 2);
    }

    #[test]
    fn limits_are_what_the_docs_say() {
        assert_eq!(REPLAY_EVENTS, 1000);
        assert_eq!(REPLAY_BYTES, 4 * 1024 * 1024);
        assert_eq!(PERMISSION_TIMEOUT, Duration::from_secs(600));
        assert_eq!(SESSION_IDLE_CLOSE, Duration::from_secs(600));
        assert!(!idle_for_exit(Duration::from_secs(29 * 60), 0, 0));
        assert!(idle_for_exit(AGENT_IDLE_EXIT, 0, 0));
        assert!(!idle_for_exit(AGENT_IDLE_EXIT, 1, 0));
        assert!(!idle_for_exit(AGENT_IDLE_EXIT, 0, 1));
    }

    #[test]
    fn agents_are_name_equals_command() {
        let parsed = parse_agents(&["bot=agent --acp".into()]).unwrap();
        assert_eq!(parsed, [("bot".to_owned(), "agent --acp".to_owned())]);
        assert!(parse_agents(&["nameonly".into()]).is_err());
        assert!(parse_agents(&["=cmd".into()]).is_err());
    }

    /// A stand-in ACP agent with one session, which it forgets when restarted or closed
    /// (saying `closed`), and reopens only with the servers it was made with. A prompt
    /// streams five chunks, asks for permission, then streams the answer and ends the
    /// turn; the prompts `quick`, `hold` (until cancelled), `flood` and `crash` do what
    /// they say, `ask` asks a question and streams the answer, and `servers` streams the
    /// `cwd` and server commands its session was opened with.
    const FAKE_AGENT: &str = r#"
import json, os, sys, time
def send(m): print(json.dumps(m), flush=True)
def chunk(t): send({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":t}}}})
def end(reason): send({"jsonrpc":"2.0","id":prompt,"result":{"stopReason":reason}})
prompt = None
sessions = set()
servers = []
cwd = None
for line in sys.stdin:
    m = json.loads(line)
    method, params = m.get("method"), m.get("params", {})
    if method == "initialize":
        assert params["clientCapabilities"]["terminal"] is False
        assert params["clientCapabilities"]["elicitation"] == {"form":{}}
        send({"jsonrpc":"2.0","id":m["id"],"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":True,"sessionCapabilities":{"close":{}}}}})
    elif method == "session/new":
        if params.get("mcpServers"):
            assert params["cwd"] == "/pinned"
            server, = params["mcpServers"]
            assert server["command"] == "/trusted"
            assert server["env"][0]["name"] == "ACP_SESSION_TAG"
            chunk(server["env"][0]["value"])
        servers, cwd = params["mcpServers"], params["cwd"]
        sessions.add("s1")
        send({"jsonrpc":"2.0","id":m["id"],"result":{"sessionId":"s1"}})
    elif method == "session/load":
        if cwd is not None:
            assert [s["command"] for s in params["mcpServers"]] == [s["command"] for s in servers]
        servers, cwd = params["mcpServers"], params["cwd"]
        chunk("history")
        sessions.add(params["sessionId"])
        send({"jsonrpc":"2.0","id":m["id"],"result":{}})
    elif method == "session/close":
        sessions.discard(params["sessionId"])
        chunk("closed")
        send({"jsonrpc":"2.0","id":m["id"],"result":{}})
    elif method == "session/cancel":
        end("cancelled")
    elif method == "session/prompt":
        prompt = m["id"]
        text = (params["prompt"] or [{}])[0].get("text")
        if params["sessionId"] not in sessions:
            send({"jsonrpc":"2.0","id":prompt,"error":{"code":-32002,"message":"Session not found"}})
        elif text == "crash":
            os._exit(1)
        elif text == "quick":
            end("end_turn")
        elif text == "servers":
            chunk(json.dumps([cwd] + [s["command"] for s in servers]))
            end("end_turn")
        elif text == "ask":
            send({"jsonrpc":"2.0","id":"q1","method":"elicitation/create","params":{"sessionId":"s1","mode":"form","message":"Role?","requestedSchema":{"type":"object","properties":{"role":{"type":"string"}}}}})
        elif text == "flood":
            for i in range(3000):
                chunk("x" * 1000)
            end("end_turn")
        elif text is None:
            for i in range(5):
                chunk(f"c{i} "); time.sleep(0.1)
            send({"jsonrpc":"2.0","id":"p1","method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"t"},"options":[{"optionId":"ok","name":"Allow","kind":"allow_once"}]}})
    elif m.get("id") == "q1":
        chunk(json.dumps(m["result"], sort_keys=True))
        end("end_turn")
    elif m.get("id") == "p1":
        chunk(m["result"]["outcome"].get("optionId","cancelled"))
        end("end_turn")
"#;

    use tokio::{io::AsyncBufReadExt, net::UnixStream};
    type Lines = tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>;
    type Write = tokio::net::unix::OwnedWriteHalf;

    /// A host running the fake agent as `fake` and `agents`, and its socket.
    async fn host(dir: &std::path::Path, agents: &[(&str, &str)]) -> std::path::PathBuf {
        host_idle(dir, agents, SESSION_IDLE_CLOSE).await
    }
    async fn host_idle(
        dir: &std::path::Path,
        agents: &[(&str, &str)],
        session_idle: Duration,
    ) -> std::path::PathBuf {
        let script = dir.join("agent.py");
        std::fs::write(&script, FAKE_AGENT).unwrap();
        let socket = dir.join("a.sock");
        let mut all = vec![("fake".to_owned(), format!("python3 {}", script.display()))];
        all.extend(agents.iter().map(|(a, c)| (a.to_string(), c.to_string())));
        tokio::spawn({
            let socket = socket.clone();
            async move { serve(&socket, all, session_idle, None).await.unwrap() }
        });
        while !socket.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        socket
    }
    async fn open(socket: &std::path::Path) -> (Lines, Write) {
        let (read, write) = UnixStream::connect(socket).await.unwrap().into_split();
        (BufReader::new(read).lines(), write)
    }
    async fn send(write: &mut Write, msg: Value) {
        write
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn next(lines: &mut Lines) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line());
        serde_json::from_str(&line.await.unwrap().unwrap().unwrap()).unwrap()
    }
    /// The next event that ends a turn, skipping the others.
    async fn next_end(lines: &mut Lines) -> Value {
        loop {
            let event = next(lines).await;
            if event.get("end").is_some() {
                return event;
            }
            assert_ne!(
                event["msg"]["params"]["update"]["content"]["text"],
                "history"
            );
        }
    }
    fn prompt(id: u64, text: &str, turn: &str) -> Value {
        json!({"id":id,"op":"call","agent":"fake","method":"session/prompt","turn":turn,
            "params":{"sessionId":"s1","prompt":[{"type":"text","text":text}]}})
    }
    /// A connection with session `s1` made and attached from now.
    async fn attached(socket: &std::path::Path) -> (Lines, Write) {
        let (mut lines, mut write) = open(socket).await;
        send(
            &mut write,
            json!({"id":1,"op":"call","agent":"fake","method":"session/new","params":{}}),
        )
        .await;
        assert_eq!(next(&mut lines).await["result"]["sessionId"], "s1");
        send(
            &mut write,
            json!({"id":2,"op":"attach","agent":"fake","session":"s1"}),
        )
        .await;
        let attached = next(&mut lines).await;
        assert_eq!(attached["result"]["gap"], false);
        assert!(attached["result"]["boot"].is_string());
        (lines, write)
    }

    #[tokio::test]
    async fn a_turn_continues_while_no_client_is_attached_and_replays_without_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let socket = host(dir.path(), &[]).await;
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&socket).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let (mut lines, mut write) = open(&socket).await;
        send(&mut write, json!({"id":1,"op":"agents"})).await;
        let agents = next(&mut lines).await;
        assert_eq!(
            agents["result"]["agents"][0]["init"]["agentCapabilities"]["loadSession"],
            true
        );
        send(
            &mut write,
            json!({"id":2,"op":"call","agent":"fake","method":"session/new","params":{}}),
        )
        .await;
        assert_eq!(next(&mut lines).await["result"]["sessionId"], "s1");
        send(
            &mut write,
            json!({"id":3,"op":"attach","agent":"fake","session":"s1"}),
        )
        .await;
        assert_eq!(next(&mut lines).await["result"]["latest"], 0);
        send(&mut write, json!({"id":4,"op":"call","agent":"fake","method":"session/prompt","params":{"sessionId":"s1","prompt":[]}})).await;
        let first = next(&mut lines).await;
        assert_eq!(
            (&first["seq"], first.get("start").is_some()),
            (&json!(1), true)
        );
        // The client goes away mid-reply; the turn goes on without it.
        drop((lines, write));
        tokio::time::sleep(Duration::from_millis(700)).await;

        let (mut lines, mut write) = open(&socket).await;
        send(
            &mut write,
            json!({"id":5,"op":"attach","agent":"fake","session":"s1","after":1}),
        )
        .await;
        let attached = next(&mut lines).await;
        assert_eq!(attached["result"]["gap"], false);
        // Replayed then live, with no gap or repeat, up to the permission request.
        let mut seqs = vec![1];
        let mut request = Value::Null;
        while request.is_null() {
            let event = next(&mut lines).await;
            seqs.push(event["seq"].as_u64().unwrap());
            if event["msg"]["method"] == "session/request_permission" {
                request = event["msg"]["id"].clone();
            }
        }
        assert_eq!(seqs, [1, 2, 3, 4, 5, 6, 7]);
        let answer = json!({"outcome":{"outcome":"selected","optionId":"ok"}});
        send(
            &mut write,
            json!({"op":"respond","agent":"fake","request":request,"result":answer}),
        )
        .await;
        let resolved = next(&mut lines).await;
        assert_eq!(
            (resolved["seq"].as_u64(), &resolved["resolved"]),
            (Some(8), &json!("p1"))
        );
        let chunk = next(&mut lines).await;
        assert_eq!(chunk["msg"]["params"]["update"]["content"]["text"], "ok");
        let end = next(&mut lines).await;
        assert_eq!(
            (end["seq"].as_u64(), &end["end"]["result"]["stopReason"]),
            (Some(10), &json!("end_turn"))
        );
    }

    #[test]
    fn a_log_that_restarted_reports_a_gap() {
        // The host restarted: the client saw seq 3, the new log has fewer.
        let mut log = Log::default();
        assert!(log.since(Some(3)).1);
        log.push(json!({}));
        assert!(log.since(Some(3)).1);
        assert!(!log.since(Some(1)).1 && !log.since(Some(0)).1);
    }

    #[tokio::test]
    async fn a_prompt_that_fails_still_ends_its_turn() {
        let dir = tempfile::tempdir().unwrap();
        let socket = host(dir.path(), &[("broken", "exit 3")]).await;
        let (mut lines, mut write) = open(&socket).await;
        send(
            &mut write,
            json!({"id":1,"op":"attach","agent":"broken","session":"s1"}),
        )
        .await;
        assert_eq!(next(&mut lines).await["result"]["gap"], false);
        send(&mut write, json!({"id":2,"op":"call","agent":"broken","method":"session/prompt","turn":"t1","params":{"sessionId":"s1","prompt":[]}})).await;
        let got = [
            next(&mut lines).await,
            next(&mut lines).await,
            next(&mut lines).await,
        ];
        let start = got.iter().find(|e| e.get("start").is_some()).unwrap();
        let end = got.iter().find(|e| e.get("end").is_some()).unwrap();
        assert_eq!(
            (&start["start"], &end["turn"]),
            (&json!("t1"), &json!("t1"))
        );
        assert!(end["end"]["error"]["message"].is_string(), "{end}");
        // An agent the host does not run has no log to attach to.
        send(
            &mut write,
            json!({"id":3,"op":"attach","agent":"nobody","session":"s1"}),
        )
        .await;
        assert!(next(&mut lines).await["error"].is_object());
    }

    #[tokio::test]
    async fn a_restarted_agent_gets_its_session_back_without_replaying_it() {
        let dir = tempfile::tempdir().unwrap();
        let socket = host(dir.path(), &[]).await;
        let (mut lines, mut write) = attached(&socket).await;
        send(&mut write, prompt(3, "crash", "a")).await;
        assert!(next_end(&mut lines).await["end"]["error"].is_object());
        tokio::time::sleep(Duration::from_millis(300)).await;
        // The next prompt starts the agent again, which loads `s1` first, quietly.
        send(&mut write, prompt(4, "quick", "b")).await;
        let end = next_end(&mut lines).await;
        assert_eq!(
            (&end["turn"], &end["end"]["result"]["stopReason"]),
            (&json!("b"), &json!("end_turn")),
            "{end}"
        );
    }

    /// Every session holds MCP servers in its agent: one a client never closes is
    /// closed once idle, never mid-turn, and comes back with the same servers.
    #[tokio::test]
    async fn an_idle_session_is_closed_and_reopens_with_its_servers() {
        let dir = tempfile::tempdir().unwrap();
        let socket = host_idle(dir.path(), &[], Duration::from_millis(200)).await;
        let (mut lines, mut write) = open(&socket).await;
        let server = json!({"command":"/trusted","env":[{"name":"ACP_SESSION_TAG","value":"t"}]});
        send(
            &mut write,
            json!({"id":1,"op":"call","agent":"fake","method":"session/new",
            "params":{"cwd":"/pinned","mcpServers":[server]}}),
        )
        .await;
        assert_eq!(next(&mut lines).await["result"]["sessionId"], "s1");
        send(
            &mut write,
            json!({"id":2,"op":"attach","agent":"fake","session":"s1"}),
        )
        .await;
        next(&mut lines).await;
        let text = |event: &Value| event["msg"]["params"]["update"]["content"]["text"].clone();
        // A turn longer than the idle time keeps its session open.
        send(&mut write, prompt(3, "hold", "a")).await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        let cancel = json!({"op":"notify","agent":"fake","method":"session/cancel","params":{"sessionId":"s1"}});
        send(&mut write, cancel).await;
        loop {
            let event = next(&mut lines).await;
            assert_ne!(text(&event), "closed", "closed mid-turn");
            if event.get("end").is_some() {
                assert_eq!(event["end"]["result"]["stopReason"], "cancelled");
                break;
            }
        }
        // Then, idle, it is closed in the agent...
        assert_eq!(text(&next(&mut lines).await), "closed");
        // ...and the next prompt reopens it, quietly and with the same servers.
        send(&mut write, prompt(4, "quick", "b")).await;
        let end = next_end(&mut lines).await;
        assert_eq!(end["end"]["result"]["stopReason"], "end_turn", "{end}");
        // A client's own close of a closed session needs nothing reopened.
        let close = json!({"id":5,"op":"call","agent":"fake","method":"session/close","params":{"sessionId":"s1"}});
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(text(&next(&mut lines).await), "closed");
        send(&mut write, close).await;
        assert_eq!(next(&mut lines).await["result"], json!({}));
    }

    #[tokio::test]
    async fn each_end_names_its_turn_so_a_cancelled_one_cannot_end_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let socket = host(dir.path(), &[]).await;
        let (mut lines, mut write) = attached(&socket).await;
        send(&mut write, prompt(3, "hold", "a")).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let cancel = json!({"op":"notify","agent":"fake","method":"session/cancel","params":{"sessionId":"s1"}});
        send(&mut write, cancel).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        send(&mut write, prompt(4, "quick", "b")).await;
        let ends = [next_end(&mut lines).await, next_end(&mut lines).await];
        let turns: Vec<_> = ends
            .iter()
            .map(|end| {
                (
                    end["turn"].clone(),
                    end["end"]["result"]["stopReason"].clone(),
                )
            })
            .collect();
        assert_eq!(
            turns,
            [
                (json!("a"), json!("cancelled")),
                (json!("b"), json!("end_turn"))
            ]
        );
    }

    #[tokio::test]
    async fn a_client_that_falls_behind_is_disconnected_to_reattach() {
        let dir = tempfile::tempdir().unwrap();
        let socket = host(dir.path(), &[]).await;
        let (mut lines, mut write) = attached(&socket).await;
        send(&mut write, prompt(3, "flood", "a")).await;
        // Not reading: the host's queue for this client fills and the feed falls behind.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let mut last = 0;
        loop {
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line());
            let Some(line) = line.await.expect("the host closed the connection").unwrap() else {
                break;
            };
            let event: Value = serde_json::from_str(&line).unwrap();
            assert!(event.get("end").is_none(), "the feed went on to the end");
            last = event["seq"].as_u64().unwrap_or(last);
        }
        assert!(last > 0);
        let (mut lines, mut write) = open(&socket).await;
        send(
            &mut write,
            json!({"id":1,"op":"attach","agent":"fake","session":"s1","after":last}),
        )
        .await;
        assert_eq!(next(&mut lines).await["result"]["gap"], true);
    }

    /// A client whose connection drops mid-turn hands the turn to a new `jh acp`: it
    /// gets the rest once and the end as the answer to its prompt, and the agent sees
    /// no resume and no second prompt. A prompt that never began is answered, not sent.
    #[tokio::test]
    async fn a_new_acp_process_takes_over_a_turn_its_client_left_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = host(dir.path(), &[]).await;
        let connect = || {
            let (local, remote) = UnixStream::pair().unwrap();
            let (rx, tx) = remote.into_split();
            let path = path.clone();
            tokio::spawn(async move {
                crate::acp::proxy(&path, "fake", None, None, rx, tx)
                    .await
                    .unwrap()
            });
            let (rx, tx) = local.into_split();
            (BufReader::new(rx).lines(), tx)
        };
        let (tag, seq) = ("org.job-harness/acp-session", "org.job-harness/acp-seq");
        let text = |e: &Value| e["params"]["update"]["content"]["text"].clone();
        let init = json!({"jsonrpc":"2.0","id":"hello","method":"initialize","params":{"protocolVersion":1}});
        let (mut rx, mut tx) = connect();
        send(&mut tx, init.clone()).await;
        next(&mut rx).await;
        send(&mut tx, json!({"id":2,"method":"session/new","params":{}})).await;
        let meta = next(&mut rx).await["result"]["_meta"].clone();
        let (mark, boot) = (&meta[tag], &meta["org.job-harness/acp-boot"]);
        assert!(boot.is_string());
        send(
            &mut tx,
            json!({"id":3,"method":"session/prompt","params":{"sessionId":"s1","prompt":[]}}),
        )
        .await;
        let mut seen = 0;
        for want in ["c0 ", "c1 "] {
            let event = next(&mut rx).await;
            assert_eq!(text(&event), want);
            seen = event["params"]["_meta"][seq].as_u64().unwrap();
        }
        drop((tx, rx));

        let reattach = |prompt: u64, boot: &Value, after: u64, seen: u64| {
            let meta = json!({"tag":mark,"boot":boot,"after":after,"seen":seen,"prompt":prompt});
            json!({"id":prompt + 1,"method":"session/resume",
                "params":{"sessionId":"s1","_meta":{"org.job-harness/acp-reattach":meta}}})
        };
        let (mut rx, mut tx) = connect();
        send(&mut tx, init.clone()).await;
        next(&mut rx).await;
        send(&mut tx, reattach(3, boot, 0, seen)).await;
        let (mut texts, mut resumed) = (Vec::new(), Value::Null);
        let ask = loop {
            let event = next(&mut rx).await;
            if event["id"] == 4 {
                resumed = event; // after the replay, so it may follow some of the rest
            } else if event["method"] == "session/request_permission" {
                break event;
            } else {
                assert_eq!(&event["params"]["_meta"][tag], mark);
                texts.push(text(&event));
            }
        };
        assert_eq!(&resumed["result"]["_meta"][tag], mark);
        assert_eq!(texts, ["c2 ", "c3 ", "c4 "]);
        send(
            &mut tx,
            json!({"id":ask["id"],"result":{"outcome":{"outcome":"selected","optionId":"ok"}}}),
        )
        .await;
        let ok = next(&mut rx).await;
        assert_eq!(text(&ok), "ok");
        let end = next(&mut rx).await;
        assert_eq!(
            (&end["id"], &end["result"]["stopReason"]),
            (&json!(3), &json!("end_turn"))
        );
        let last = ok["params"]["_meta"][seq].as_u64().unwrap();
        drop((tx, rx));

        let (mut rx, mut tx) = connect();
        send(&mut tx, init).await;
        next(&mut rx).await;
        // After a host restart there is nothing to take over.
        send(&mut tx, reattach(7, &json!("before"), last, last)).await;
        assert_eq!(next(&mut rx).await["error"]["code"], -32002);
        // The turn that ended is not this prompt's: this one never reached the host.
        send(&mut tx, reattach(9, boot, last, last)).await;
        assert_eq!(next(&mut rx).await["id"], 10);
        let lost = next(&mut rx).await;
        assert_eq!(
            (&lost["id"], &lost["error"]["code"]),
            (&json!(9), &json!(-32003))
        );
    }

    /// A host whose executable is replaced finishes the turn it is running, then stops;
    /// `jh acp` waits for the next host, and the chat goes on with the session opened
    /// the same way and none of its history sent again.
    #[tokio::test]
    async fn a_new_build_takes_over_once_the_turn_ends_and_the_chat_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("agent.py");
        std::fs::write(&script, FAKE_AGENT).unwrap();
        let exe = dir.path().join("jh");
        std::fs::write(&exe, "old").unwrap();
        let path = dir.path().join("a.sock");
        let start = |exe: Option<(std::path::PathBuf, FileId)>| {
            let (path, agents) = (
                path.clone(),
                vec![("fake".to_owned(), format!("python3 {}", script.display()))],
            );
            tokio::spawn(async move { serve(&path, agents, Duration::from_millis(200), exe).await })
        };
        let old = start(Some((exe.clone(), file_id(&exe).unwrap())));
        let cfg = dir.path().join("servers.json");
        std::fs::write(&cfg, r#"[{"name":"tools","command":"/trusted"}]"#).unwrap();
        let (local, remote) = UnixStream::pair().unwrap();
        let (rx, tx) = remote.into_split();
        tokio::spawn({
            let (path, cfg) = (path.clone(), cfg.clone());
            async move {
                crate::acp::proxy(&path, "fake", Some("/pinned".as_ref()), Some(&cfg), rx, tx)
                    .await
                    .unwrap()
            }
        });
        let (rx, mut tx) = local.into_split();
        let mut rx = BufReader::new(rx).lines();
        send(
            &mut tx,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}),
        )
        .await;
        next(&mut rx).await;
        send(&mut tx, json!({"id":2,"method":"session/new","params":{}})).await;
        let tag = "org.job-harness/acp-session";
        let opened = next(&mut rx).await;
        let mark = opened["result"]["_meta"][tag].clone();
        let first_boot = opened["result"]["_meta"]["org.job-harness/acp-boot"].clone();
        next(&mut rx).await; // the tag the agent's server got

        send(&mut tx,json!({"id":3,"method":"session/prompt","params":{"sessionId":"s1","prompt":[{"text":"hold"}]}})).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        std::fs::write(dir.path().join("jh.new"), "new").unwrap();
        std::fs::rename(dir.path().join("jh.new"), &exe).unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(!old.is_finished(), "stopped mid-turn");
        send(
            &mut tx,
            json!({"method":"session/cancel","params":{"sessionId":"s1"}}),
        )
        .await;
        let mut texts = Vec::new();
        let mut record = |event: Value| {
            texts.push(event["params"]["update"]["content"]["text"].clone());
            event
        };
        loop {
            let event = record(next(&mut rx).await);
            if event["id"] == 3 {
                assert_eq!(event["result"]["stopReason"], "cancelled");
                break;
            }
        }
        tokio::time::timeout(Duration::from_secs(5), old)
            .await
            .expect("the old host stops once idle")
            .unwrap()
            .unwrap();

        // The service manager starts the new build; the chat's next prompt reaches it.
        let new = start(None);
        send(&mut tx,json!({"id":4,"method":"session/prompt","params":{"sessionId":"s1","prompt":[{"text":"servers"}]}})).await;
        loop {
            let event = record(next(&mut rx).await);
            if event["id"] == 4 {
                assert_eq!(event["result"]["stopReason"], "end_turn", "{event}");
                break;
            }
            assert_eq!(event["params"]["_meta"][tag], mark);
            let boot = &event["params"]["_meta"]["org.job-harness/acp-boot"];
            assert!(boot.is_string() && *boot != first_boot, "{event}");
        }
        assert!(
            texts.contains(&json!(r#"["/pinned", "/trusted"]"#)),
            "{texts:?}"
        );
        assert!(!texts.contains(&json!("history")), "{texts:?}");
        new.abort();
    }

    /// A chat too slow for its feed is hung up on by a host that keeps running: `jh acp`
    /// attaches again without repeating an event, and the turn's end still answers.
    #[tokio::test]
    async fn a_chat_that_fell_behind_rejoins_the_same_host_without_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let path = host(dir.path(), &[]).await;
        let (local, remote) = UnixStream::pair().unwrap();
        let (rx, tx) = remote.into_split();
        tokio::spawn(async move {
            crate::acp::proxy(&path, "fake", None, None, rx, tx)
                .await
                .unwrap()
        });
        let (rx, mut tx) = local.into_split();
        let mut rx = BufReader::new(rx).lines();
        send(
            &mut tx,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}),
        )
        .await;
        next(&mut rx).await;
        send(&mut tx, json!({"id":2,"method":"session/new","params":{}})).await;
        let boot = next(&mut rx).await["result"]["_meta"]["org.job-harness/acp-boot"].clone();
        send(&mut tx,json!({"id":3,"method":"session/prompt","params":{"sessionId":"s1","prompt":[{"text":"flood"}]}})).await;
        // Not reading: the proxy stops reading the host, whose feed falls behind.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let mut seqs = Vec::new();
        let answer = loop {
            let event = next(&mut rx).await;
            if event["id"] == 3 {
                break event;
            }
            assert_eq!(event["params"]["_meta"]["org.job-harness/acp-boot"], boot);
            seqs.push(
                event["params"]["_meta"]["org.job-harness/acp-seq"]
                    .as_u64()
                    .unwrap(),
            );
        };
        assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
        assert!(seqs.windows(2).all(|w| w[0] < w[1]), "an event came twice");
        assert!(seqs.len() < 3000, "the host never hung up: {}", seqs.len());
    }

    #[tokio::test]
    async fn acp_provider_pins_servers_streams_permissions_and_reattaches() {
        let dir = tempfile::tempdir().unwrap();
        let path = host(dir.path(), &[("unselected", "exit 1")]).await;
        let cfg = dir.path().join("servers.json");
        std::fs::write(&cfg, r#"[{"name":"tools","command":"/trusted"}]"#).unwrap();
        let connect = || {
            let (local, remote) = UnixStream::pair().unwrap();
            let (rx, tx) = remote.into_split();
            let (path, cfg) = (path.clone(), cfg.clone());
            tokio::spawn(async move {
                crate::acp::proxy(&path, "fake", Some("/pinned".as_ref()), Some(&cfg), rx, tx)
                    .await
                    .unwrap()
            });
            let (rx, tx) = local.into_split();
            (BufReader::new(rx).lines(), tx)
        };
        let init = json!({"jsonrpc":"2.0","id":"hello","method":"initialize","params":{"protocolVersion":1}});
        let (mut rx, mut tx) = connect();
        send(&mut tx, init.clone()).await;
        assert_eq!(next(&mut rx).await["id"], "hello");
        send(&mut tx,json!({"id":2,"method":"session/new","params":{"cwd":"/client","mcpServers":[{"command":"untrusted"}]}})).await;
        let tag = "org.job-harness/acp-session";
        let response = next(&mut rx).await;
        assert_eq!(response["result"]["sessionId"], "s1");
        let mark = &response["result"]["_meta"][tag];
        assert!(mark.is_string());
        assert_eq!(
            next(&mut rx).await["params"]["update"]["content"]["text"],
            *mark
        );
        for (answer, expected) in [("unoffered", "cancelled"), ("ok", "ok")] {
            send(
                &mut tx,
                json!({"id":3,"method":"session/prompt","params":{"sessionId":"s1","prompt":[]}}),
            )
            .await;
            for _ in 0..5 {
                assert_eq!(next(&mut rx).await["params"]["_meta"][tag], *mark);
            }
            let ask = next(&mut rx).await;
            assert_eq!(ask["method"], "session/request_permission");
            send(&mut tx,json!({"id":ask["id"],"result":{"outcome":{"outcome":"selected","optionId":answer}}})).await;
            assert_eq!(
                next(&mut rx).await["params"]["update"]["content"]["text"],
                expected
            );
            assert_eq!(next(&mut rx).await["result"]["stopReason"], "end_turn");
        }
        // A question reaches the client and only a well-formed answer returns.
        for (answer, expected) in [
            (
                json!({"action":"accept","content":{"role":"Backend"}}),
                r#"{"action": "accept", "content": {"role": "Backend"}}"#,
            ),
            (
                json!({"action":"accept","content":"Backend"}),
                r#"{"action": "cancel"}"#,
            ),
        ] {
            send(&mut tx,json!({"id":8,"method":"session/prompt","params":{"sessionId":"s1","prompt":[{"text":"ask"}]}})).await;
            let ask = next(&mut rx).await;
            assert_eq!(ask["method"], "elicitation/create");
            assert_eq!(ask["params"]["message"], "Role?");
            send(&mut tx, json!({"id":ask["id"],"result":answer})).await;
            assert_eq!(
                next(&mut rx).await["params"]["update"]["content"]["text"],
                expected
            );
            assert_eq!(next(&mut rx).await["result"]["stopReason"], "end_turn");
        }
        drop((tx, rx));
        let (mut rx, mut tx) = connect();
        send(&mut tx, init).await;
        assert_eq!(next(&mut rx).await["result"]["protocolVersion"], 1);
        send(
            &mut tx,
            json!({"id":4,"method":"session/load","params":{"sessionId":"s1"}}),
        )
        .await;
        assert_eq!(
            next(&mut rx).await["params"]["update"]["content"]["text"],
            "history"
        );
        assert_ne!(next(&mut rx).await["result"]["_meta"][tag], *mark);
        send(
            &mut tx,
            json!({"id":5,"method":"session/prompt","params":{"sessionId":"other"}}),
        )
        .await;
        assert_eq!(next(&mut rx).await["error"]["code"], -32602);
        send(&mut tx,json!({"id":6,"method":"session/prompt","params":{"sessionId":"s1","prompt":[{"text":"wait"}]}})).await;
        send(
            &mut tx,
            json!({"id":7,"method":"session/prompt","params":{"sessionId":"s1"}}),
        )
        .await;
        assert_eq!(next(&mut rx).await["id"], 7);
        send(
            &mut tx,
            json!({"method":"session/cancel","params":{"sessionId":"s1"}}),
        )
        .await;
        assert_eq!(next(&mut rx).await["result"]["stopReason"], "cancelled");
    }
}
