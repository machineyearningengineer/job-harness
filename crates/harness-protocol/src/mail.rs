//! The `mail` tool of `jh serve`: Gmail and Google Calendar through Executor
//! (<https://executor.sh>). The agent can only ask for what reaches other people.
//!
//! The credential (an Executor OAuth refresh token) belongs to the server's user, in
//! `~/.config/job-harness/mail.json` (0600), never in the ledger and never reachable
//! by an agent that only calls the socket. Reading, drafting and archiving always run.
//! Sending, answering an invitation and creating an event never run on the agent's
//! call: the call is kept as an ask (a send is also saved as a draft) and answered
//! `needs_owner`. Only the owner, on the owner socket ([`crate::owner`]), sees the
//! exact ask and approves or discards it; approving runs it. Every ask, approval and
//! outcome is recorded in the ledger's event log. Without `mail.json` nothing changes:
//! the tool answers `mail_not_connected`.
use harness_core::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Actions that run whenever mail is connected.
const FREE: &[&str] = &[
    "gmail.search",
    "gmail.readThread",
    "gmail.readMessage",
    "gmail.attachment",
    "gmail.labels",
    "gmail.draft",
    "gmail.modify",
    "calendar.agenda",
    "calendar.calendars",
    "calendar.freeBusy",
];
/// Actions that reach other people: only when the owner approves the exact ask.
const GATED: &[&str] = &["gmail.send", "calendar.respond", "calendar.createEvent"];
/// The audit events' tool name in the ledger.
const AUDIT: &str = "mail_gate";
/// Asks waiting for the owner, at most, and for how long.
const MAX_ASKS: usize = 20;
const ASK_LIFE: Duration = Duration::from_secs(24 * 3600);
pub const EXECUTOR_MCP: &str = "https://mcp.executor.sh/mcp";

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub schema_version: u32,
    /// `executor`, or `dry-run` to answer every action without calling anyone.
    pub provider: String,
    /// The one mailbox the tool acts on; an agent cannot pick another.
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

/// `$XDG_CONFIG_HOME/job-harness/mail.json`, else `~/.config/job-harness/mail.json`.
pub fn config_path() -> anyhow::Result<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|base| base.join("job-harness/mail.json"))
        .ok_or_else(|| anyhow::anyhow!("HOME is not set"))
}

fn load(path: &Path) -> Option<Config> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Write owner-only (created 0600, never wider), replacing the file atomically.
fn save(path: &Path, config: &Config) -> anyhow::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".mail.json.{}", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        options.mode(0o600);
    }
    let written = options.open(&temp).and_then(|mut file| {
        std::io::Write::write_all(&mut file, &serde_json::to_vec_pretty(config)?)?;
        file.sync_all()
    });
    if let Err(err) = written.and_then(|()| std::fs::rename(&temp, path)) {
        let _ = std::fs::remove_file(&temp);
        return Err(err.into());
    }
    Ok(())
}

fn envelope(ok: bool, data: Value, error: Option<(&str, String, &str)>) -> Value {
    let error = error.map(|(code, message, recovery)| {
        json!({"code":code,"message":message,"retryable":false,"recovery":recovery})
    });
    json!({"schema_version":2,"ok":ok,"data":if ok || !data.is_null() {data} else {Value::Null},"error":error,"next":[]})
}

fn refuse(code: &str, message: impl Into<String>, recovery: &str) -> Value {
    envelope(false, Value::Null, Some((code, message.into(), recovery)))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Flag,
    Number,
    Texts,
}

/// The fields an action that writes may carry, with their kinds; `None` for reads,
/// which pass through. Anything else (another mailbox's `from`, another calendar, a
/// raw message) is refused, so what the owner approves is all that is sent.
fn fields(action: &str) -> Option<&'static [(&'static str, Kind, bool)]> {
    use Kind::*;
    Some(match action {
        "gmail.send" | "gmail.draft" => &[
            ("to", Texts, false),
            ("cc", Texts, false),
            ("bcc", Texts, false),
            ("subject", Text, false),
            ("body", Text, true),
            ("html", Flag, false),
            ("replyToMessageId", Text, false),
            ("replyAll", Flag, false),
        ],
        "gmail.modify" => &[
            ("threadIds", Texts, true),
            ("archive", Flag, false),
            ("read", Flag, false),
            ("starred", Flag, false),
            ("addLabels", Texts, false),
            ("removeLabels", Texts, false),
        ],
        "calendar.respond" => &[
            ("eventId", Text, true),
            ("response", Text, true),
            ("comment", Text, false),
        ],
        "calendar.createEvent" => &[
            ("summary", Text, true),
            ("start", Text, true),
            ("end", Text, false),
            ("minutes", Number, false),
            ("description", Text, false),
            ("location", Text, false),
            ("attendees", Texts, false),
            ("meet", Flag, false),
            ("timeZone", Text, false),
        ],
        _ => return None,
    })
}

/// Refuse an input with fields the action does not take, or of the wrong kind.
fn check(action: &str, input: &serde_json::Map<String, Value>) -> Result<(), String> {
    if action == "gmail.modify" && input.get("trash").is_some_and(|v| !v.is_null()) {
        return Err("Moving mail to the trash is not offered; archive it instead.".into());
    }
    let Some(allowed) = fields(action) else {
        return Ok(());
    };
    for (name, value) in input {
        let Some((_, kind, _)) = allowed.iter().find(|(field, ..)| field == name) else {
            return Err(format!("{action} does not take '{name}'"));
        };
        let fits = match kind {
            _ if value.is_null() => true,
            Kind::Text => value.is_string(),
            Kind::Flag => value.is_boolean(),
            Kind::Number => value.is_number(),
            Kind::Texts => value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)),
        };
        if !fits {
            return Err(format!("{action}: '{name}' has the wrong type"));
        }
    }
    if let Some((name, ..)) = allowed
        .iter()
        .find(|(name, _, required)| *required && input.get(*name).is_none_or(Value::is_null))
    {
        return Err(format!("{action} needs '{name}'"));
    }
    if action == "gmail.modify"
        && input
            .get("addLabels")
            .unwrap_or(&Value::Null)
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|label| ["TRASH", "SPAM"].contains(&label.to_ascii_uppercase().as_str()))
    {
        return Err("Moving mail to the trash or spam is not offered.".into());
    }
    // Who a send reaches is what the owner sees: named, never left to the thread.
    if action == "gmail.send" {
        if input
            .get("to")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        {
            return Err("gmail.send needs 'to' (for a reply too)".into());
        }
        if input.get("replyAll").is_some_and(|v| v == true) {
            return Err("gmail.send does not take replyAll; name everyone in to and cc".into());
        }
    }
    if action == "calendar.respond"
        && !["accepted", "declined", "tentative"]
            .contains(&input.get("response").and_then(Value::as_str).unwrap_or(""))
    {
        return Err("response is accepted, declined or tentative".into());
    }
    Ok(())
}

/// The ask as the owner reads it before approving: everything that will be sent.
fn preview(action: &str, input: &Value) -> String {
    let text = |key: &str| input[key].as_str().unwrap_or_default();
    let list = |key: &str| {
        input[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut lines = Vec::new();
    let mut line = |label: &str, value: String| {
        if !value.is_empty() {
            lines.push(format!("{label}: {value}"));
        }
    };
    match action {
        "gmail.send" => {
            line("To", list("to"));
            line("Cc", list("cc"));
            line("Bcc", list("bcc"));
            line("Subject", text("subject").to_owned());
            line("In reply to message", text("replyToMessageId").to_owned());
            format!("Send this email?\n{}\n\n{}", lines.join("\n"), text("body"))
        }
        "calendar.respond" => {
            line("Answer", text("response").to_owned());
            line("Invitation", text("eventId").to_owned());
            line("Note", text("comment").to_owned());
            format!("Answer this invitation?\n{}", lines.join("\n"))
        }
        _ => {
            line("Title", text("summary").to_owned());
            line("Start", text("start").to_owned());
            line("End", text("end").to_owned());
            line(
                "Minutes",
                input["minutes"]
                    .as_u64()
                    .map(|m| m.to_string())
                    .unwrap_or_default(),
            );
            line("Where", text("location").to_owned());
            line("Invite", list("attendees"));
            if input["meet"] == true {
                line("Meet", "yes".into());
            }
            format!(
                "Create this event?\n{}\n\n{}",
                lines.join("\n"),
                text("description")
            )
        }
    }
}

/// One line for the audit, without the body.
fn summary(action: &str, input: &Value) -> String {
    let head = preview(action, input);
    let head = head.split("\n\n").next().unwrap_or_default();
    head.lines().skip(1).collect::<Vec<_>>().join("; ")
}

/// The event with `id` anywhere in an agenda answer.
fn find_event(value: &Value, id: &str) -> Option<Value> {
    match value {
        Value::Object(map)
            if !id.is_empty()
                && (map.get("id").and_then(Value::as_str) == Some(id)
                    || map.get("eventId").and_then(Value::as_str) == Some(id)) =>
        {
            Some(value.clone())
        }
        Value::Object(map) => map.values().find_map(|v| find_event(v, id)),
        Value::Array(items) => items.iter().find_map(|v| find_event(v, id)),
        _ => None,
    }
}

/// A gated call waiting for the owner.
struct Ask {
    id: String,
    key: String,
    action: String,
    input: Value,
    /// What the owner is shown, made when asked.
    preview: String,
    drafted: Value,
    at: Instant,
}

pub struct Mail {
    google: Google,
    engine: Arc<Engine>,
    asks: Mutex<Vec<Ask>>,
}

/// Executor's Google tools with the credential in `path`.
struct Google {
    path: PathBuf,
    http: reqwest::Client,
    /// The current access token and when it stops working; refreshes are one at a time.
    token: tokio::sync::Mutex<Option<(String, Instant)>>,
}

/// Where an outbound call failed: before anything was sent, or with its fate unknown.
enum Failure {
    NotSent(String),
    Unknown(String),
}

impl Mail {
    pub fn new(path: PathBuf, engine: Arc<Engine>) -> Self {
        Self {
            google: Google::new(path),
            engine,
            asks: Mutex::new(Vec::new()),
        }
    }

    /// Record one audit event off the async runtime.
    async fn audit(
        &self,
        key: String,
        request: Value,
        result: Value,
    ) -> anyhow::Result<Option<Value>> {
        let engine = self.engine.clone();
        Ok(tokio::task::spawn_blocking(move || {
            engine.record_external(AUDIT, &key, &request, &result)
        })
        .await??)
    }

    async fn recorded(&self, key: String) -> anyhow::Result<Option<Value>> {
        let engine = self.engine.clone();
        Ok(tokio::task::spawn_blocking(move || engine.recorded_external(AUDIT, &key)).await??)
    }

    fn asks(&self) -> std::sync::MutexGuard<'_, Vec<Ask>> {
        let mut asks = self.asks.lock().unwrap_or_else(|e| e.into_inner());
        asks.retain(|ask| ask.at.elapsed() < ASK_LIFE);
        asks
    }

    /// One `mail` tool call from the agent: `{action, input, idempotency_key?}`.
    pub async fn call(&self, args: &Value) -> Value {
        match self.call_inner(args).await {
            Ok(out) => out,
            Err(err) => refuse(
                "mail_failed",
                err.to_string(),
                "Check the server's mail connection; a gated action is never repeated blindly.",
            ),
        }
    }

    async fn call_inner(&self, args: &Value) -> anyhow::Result<Value> {
        let action = args["action"].as_str().unwrap_or_default();
        let gated = GATED.contains(&action);
        if !gated && !FREE.contains(&action) {
            return Ok(refuse(
                "invalid_arguments",
                format!("Unknown mail action '{action}'"),
                &format!("Use one of: {}, {}.", FREE.join(", "), GATED.join(", ")),
            ));
        }
        let mut input = match &args["input"] {
            Value::Null => serde_json::Map::new(),
            Value::Object(map) => map.clone(),
            _ => {
                return Ok(refuse(
                    "invalid_arguments",
                    "input must be an object",
                    "Pass the action's fields in input.",
                ));
            }
        };
        // The mailbox is the server's; whatever the agent named is dropped.
        input.remove("account");
        if let Err(message) = check(action, &input) {
            return Ok(refuse(
                "invalid_arguments",
                message,
                "Pass only the fields this action takes.",
            ));
        }
        let Some(config) = load(&self.google.path) else {
            return Ok(not_connected());
        };
        input.insert("account".into(), json!(config.account));
        let input = Value::Object(input);
        if !gated {
            return Ok(match self.google.call(&config, action, &input).await {
                Ok(value) => envelope(true, value, None),
                Err(Failure::NotSent(err) | Failure::Unknown(err)) => refuse(
                    "mail_failed",
                    err,
                    "Try again; nothing outbound was attempted.",
                ),
            });
        }

        let Some(key) = args["idempotency_key"]
            .as_str()
            .filter(|k| (1..=200).contains(&k.len()))
        else {
            return Ok(refuse(
                "invalid_arguments",
                format!("{action} needs an idempotency_key"),
                "Pass a new idempotency_key for each distinct action; repeat it only to ask about the same one.",
            ));
        };
        if let Some(prior) = self.recorded(format!("mail-outcome:{key}")).await? {
            return Ok(replayed(prior));
        }
        if self.recorded(format!("mail-begun:{key}")).await?.is_some() {
            return Ok(outcome_unknown(action));
        }
        let request = json!({"action":action,"input":input});
        let existing = self.asks().iter().find(|ask| ask.key == key).map(|ask| {
            (
                (ask.id.clone(), ask.drafted.clone(), ask.preview.clone()),
                ask.action == action && ask.input == input,
            )
        });
        let (id, drafted, shown) = match existing {
            Some((_, false)) => {
                return Ok(refuse(
                    "idempotency_conflict",
                    format!("idempotency_key '{key}' already asks for something else"),
                    "Use a new idempotency_key for a different action.",
                ));
            }
            Some((ask, true)) => ask,
            None => {
                if self.asks().len() >= MAX_ASKS {
                    return Ok(refuse(
                        "needs_owner",
                        "Too many asks are waiting for the owner; nothing was kept.",
                        "Tell the owner asks are waiting; do not ask again until they answer.",
                    ));
                }
                let drafted = if action == "gmail.send" {
                    match self.google.call(&config, "gmail.draft", &input).await {
                        Ok(draft) => draft,
                        Err(Failure::NotSent(err) | Failure::Unknown(err)) => {
                            json!({"error": err})
                        }
                    }
                } else {
                    Value::Null
                };
                let shown = self.describe(&config, action, &input).await;
                let id = uuid::Uuid::new_v4().to_string();
                self.audit(
                    format!("mail-ask:{key}"),
                    request.clone(),
                    json!({"status":"asked","summary":format!("asked: {action} {}", summary(action, &input)),
                        "ask":id,"request":request,"drafted":drafted}),
                )
                .await?;
                let mut asks = self.asks();
                if !asks.iter().any(|ask| ask.key == key) {
                    asks.push(Ask {
                        id: id.clone(),
                        key: key.to_owned(),
                        action: action.to_owned(),
                        input: input.clone(),
                        preview: shown.clone(),
                        drafted: drafted.clone(),
                        at: Instant::now(),
                    });
                }
                (id, drafted, shown)
            }
        };
        let message = if action == "gmail.send" {
            "Not sent: only the owner can send. It is saved as a draft and waits for their approval in the desktop app."
        } else {
            "Not done: only the owner can do this. It waits for their approval in the desktop app."
        };
        Ok(envelope(
            false,
            json!({"action":action,"ask":id,"drafted":drafted,"preview":shown}),
            Some((
                "needs_owner",
                message.into(),
                "Tell the owner it is ready and waits for them; do not ask again or work around it.",
            )),
        ))
    }

    /// The ask as the owner will see it. An invitation is named by the calendar, not by
    /// the agent: its title, time and organizer, looked up by its id.
    async fn describe(&self, config: &Config, action: &str, input: &Value) -> String {
        let shown = preview(action, input);
        if action != "calendar.respond" {
            return shown;
        }
        let agenda = json!({"account":config.account,"days":120});
        let event = match self.google.call(config, "calendar.agenda", &agenda).await {
            Ok(events) => find_event(&events, input["eventId"].as_str().unwrap_or_default()),
            Err(_) => None,
        };
        let about = match event {
            Some(event) => {
                let pick = |v: &Value, keys: &[&str]| {
                    keys.iter()
                        .find_map(|k| v[*k].as_str())
                        .unwrap_or_default()
                        .to_owned()
                };
                let start = &event["start"];
                format!(
                    "Event: {}\nWhen: {}\nOrganizer: {}",
                    pick(&event, &["summary", "title"]),
                    start
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| pick(start, &["dateTime", "date"])),
                    event["organizer"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| pick(&event["organizer"], &["email", "displayName"])),
                )
            }
            None => {
                "Event: not found in your calendar's next 120 days; look before answering".into()
            }
        };
        match shown.split_once('\n') {
            Some((head, rest)) => format!("{head}\n{about}\n{rest}"),
            None => format!("{shown}\n{about}"),
        }
    }

    /// One request from the owner socket: `pending`, `approve ID` or `discard ID`.
    pub async fn owner(&self, request: &Value) -> Value {
        match self.owner_inner(request).await {
            Ok(out) => out,
            Err(err) => refuse("mail_failed", err.to_string(), "Look at the server's log."),
        }
    }

    async fn owner_inner(&self, request: &Value) -> anyhow::Result<Value> {
        let op = request["op"].as_str().unwrap_or_default();
        if op == "pending" {
            let asks: Vec<Value> = self
                .asks()
                .iter()
                .map(|ask| {
                    json!({"id":ask.id,"action":ask.action,"preview":ask.preview,
                        "asked_seconds_ago":ask.at.elapsed().as_secs()})
                })
                .collect();
            return Ok(envelope(true, json!({"asks":asks}), None));
        }
        let id = request["id"].as_str().unwrap_or_default();
        let taken = {
            let mut asks = self.asks();
            asks.iter()
                .position(|ask| ask.id == id)
                .map(|at| asks.remove(at))
        };
        let Some(ask) = taken else {
            return Ok(refuse(
                "not_found",
                "No such ask is waiting (answered, expired or the server restarted).",
                "List the pending asks again.",
            ));
        };
        let (action, input, key) = (ask.action.as_str(), &ask.input, ask.key.as_str());
        let request = json!({"action":action,"input":input});
        let about = format!("{action} {}", summary(action, input));
        if op == "discard" {
            let recorded = json!({"status":"discarded","summary":format!("discarded: {about}")});
            self.audit(format!("mail-outcome:{key}"), request, recorded.clone())
                .await?;
            return Ok(envelope(true, json!({"discarded":true}), None));
        }
        let Some(config) = load(&self.google.path) else {
            return Ok(not_connected());
        };
        // Begun before the call, so a crash in between can never be retried blindly.
        if self
            .audit(
                format!("mail-begun:{key}"),
                request.clone(),
                json!({"status":"begun","summary":format!("approved, begun: {about}")}),
            )
            .await?
            .is_some()
        {
            return Ok(outcome_unknown(action));
        }
        let (status, result, error) = match self.google.call(&config, action, input).await {
            Ok(value) => ("done", value, None),
            Err(Failure::NotSent(err)) => ("not_sent", Value::Null, Some(err)),
            Err(Failure::Unknown(err)) => ("unknown", Value::Null, Some(err)),
        };
        let recorded = json!({"status":status,"summary":format!("{status}: {about}"),"result":result,"error":error});
        self.audit(format!("mail-outcome:{key}"), request, recorded.clone())
            .await?;
        Ok(match status {
            "done" => envelope(true, json!({"action":action,"result":result}), None),
            _ => replayed(recorded),
        })
    }
}

impl Google {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .expect("HTTP client"),
            token: tokio::sync::Mutex::new(None),
        }
    }

    /// Call `tools.google.ACTION` through the configured provider.
    async fn call(&self, config: &Config, action: &str, input: &Value) -> Result<Value, Failure> {
        match config.provider.as_str() {
            "dry-run" => {
                Ok(json!({"dry_run":true,"path":format!("tools.google.{action}"),"input":input}))
            }
            "executor" => self.executor(config, action, input).await,
            other => Err(Failure::NotSent(format!("Unknown mail provider '{other}'"))),
        }
    }

    async fn access_token(&self, config: &Config) -> anyhow::Result<String> {
        let mut cached = self.token.lock().await;
        if let Some((token, until)) = cached.as_ref()
            && *until > Instant::now() + Duration::from_secs(60)
        {
            return Ok(token.clone());
        }
        // Read again under the lock: another refresh may have rotated the token.
        let mut config = load(&self.path).unwrap_or_else(|| config.clone());
        let (Some(endpoint), Some(client), Some(refresh)) = (
            config.token_endpoint.clone(),
            config.client_id.clone(),
            config.refresh_token.clone(),
        ) else {
            anyhow::bail!("mail.json has no Executor credential; run jh mail connect");
        };
        let mcp = config
            .mcp_url
            .clone()
            .unwrap_or_else(|| EXECUTOR_MCP.into());
        let reply = token_request(
            &self.http,
            &endpoint,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
                ("client_id", &client),
                ("resource", &mcp),
            ],
        )
        .await?;
        let token = reply["access_token"]
            .as_str()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Executor refused the refresh ({}); run jh mail connect again",
                    reply["error"]
                )
            })?
            .to_owned();
        if let Some(rotated) = reply["refresh_token"].as_str()
            && rotated != refresh
        {
            config.refresh_token = Some(rotated.to_owned());
            save(&self.path, &config)?;
        }
        let life = Duration::from_secs(reply["expires_in"].as_u64().unwrap_or(300));
        *cached = Some((token.clone(), Instant::now() + life));
        Ok(token)
    }

    async fn executor(
        &self,
        config: &Config,
        action: &str,
        input: &Value,
    ) -> Result<Value, Failure> {
        let url = config
            .mcp_url
            .clone()
            .unwrap_or_else(|| EXECUTOR_MCP.into());
        let token = self
            .access_token(config)
            .await
            .map_err(|e| Failure::NotSent(e.to_string()))?;
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"job-harness","version":env!("CARGO_PKG_VERSION")}}});
        let (session, _) = mcp_post(&self.http, &url, &token, None, &init)
            .await
            .map_err(Failure::NotSent)?;
        let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        mcp_post(&self.http, &url, &token, session.as_deref(), &ready)
            .await
            .map_err(Failure::NotSent)?;
        let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"call",
            "arguments":{"calls":[{"path":format!("tools.google.{action}"),"input":input}]}}});
        // From here the request may have reached Google: failures are unknown outcomes.
        let (_, reply) = mcp_post(&self.http, &url, &token, session.as_deref(), &call)
            .await
            .map_err(Failure::Unknown)?;
        parse_call(&reply).map_err(|(sent, err)| {
            if sent {
                Failure::Unknown(err)
            } else {
                Failure::NotSent(err)
            }
        })
    }
}

fn not_connected() -> Value {
    refuse(
        "mail_not_connected",
        "Mail is not connected on this server.",
        "The server's owner runs `jh mail connect --account EMAIL` as the server's user.",
    )
}

fn outcome_unknown(action: &str) -> Value {
    refuse(
        "outcome_unknown",
        format!("This {action} began earlier and its outcome is unknown."),
        "Check Sent mail or the calendar before doing anything; never repeat it with a new key without checking.",
    )
}

fn replayed(prior: Value) -> Value {
    let ok = prior["status"] == "done";
    let error = (!ok).then(|| {
        (
            "mail_failed",
            format!(
                "Recorded outcome: {} ({})",
                prior["status"].as_str().unwrap_or("unknown"),
                prior["error"].as_str().unwrap_or("no detail")
            ),
            "Check Sent mail or the calendar before doing anything else.",
        )
    });
    envelope(ok, json!({"replayed":true,"recorded":prior}), error)
}

/// Executor's `call` result: `{status, execution:{ok, value:[{ok, value|error}]}}`.
/// A failure says whether the action may still happen (paused for an approval).
fn parse_call(reply: &Value) -> Result<Value, (bool, String)> {
    if let Some(error) = reply.get("error") {
        return Err((false, format!("Executor: {error}")));
    }
    let result = &reply["result"];
    let body = match result.get("structuredContent") {
        Some(body) if !body.is_null() => body.clone(),
        _ => {
            let text = result["content"][0]["text"].as_str().unwrap_or_default();
            serde_json::from_str(text).unwrap_or_else(|_| json!({"text": text}))
        }
    };
    if result["isError"] == true {
        return Err((false, format!("Executor: {body}")));
    }
    if body["status"] != "completed" {
        return Err((true, format!("Executor did not complete the call: {body}")));
    }
    let execution = &body["execution"];
    let first = match &execution["value"] {
        Value::Array(items) => items.first().cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    if execution["ok"] == false || first["ok"] == false {
        return Err((
            false,
            format!(
                "Google: {}",
                first.get("error").unwrap_or(&execution["error"])
            ),
        ));
    }
    Ok(first.get("value").cloned().unwrap_or(first))
}

/// One streamable-HTTP MCP POST: the session id the server gave, and the JSON-RPC
/// reply (from a JSON body or the first `data:` line of an event stream).
async fn mcp_post(
    http: &reqwest::Client,
    url: &str,
    token: &str,
    session: Option<&str>,
    body: &Value,
) -> Result<(Option<String>, Value), String> {
    let mut request = http
        .post(url)
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(body);
    if let Some(session) = session {
        request = request.header("mcp-session-id", session);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    let session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .or_else(|| session.map(str::to_owned));
    let text = response.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("Executor answered HTTP {status}"));
    }
    if body.get("id").is_none() {
        return Ok((session, Value::Null));
    }
    let reply = serde_json::from_str(&text).ok().or_else(|| {
        text.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .find(|msg| msg.get("id") == body.get("id"))
    });
    reply
        .map(|reply| (session, reply))
        .ok_or_else(|| "Executor sent no JSON-RPC reply".to_owned())
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse("x:/").unwrap();
    url.query_pairs_mut().extend_pairs(pairs);
    url.query().unwrap_or_default().to_owned()
}

async fn token_request(
    http: &reqwest::Client,
    endpoint: &str,
    pairs: &[(&str, &str)],
) -> anyhow::Result<Value> {
    let response = http
        .post(endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(pairs))
        .send()
        .await?;
    Ok(response.json().await?)
}

async fn get_json(http: &reqwest::Client, url: &str) -> anyhow::Result<Value> {
    let response = http.get(url).send().await?.error_for_status()?;
    Ok(response.json().await?)
}

/// `jh mail connect`: sign this server's user in to Executor with the OAuth device
/// flow (the owner approves in any browser), keep the refresh token in
/// [`config_path`], and check it by listing the account's labels. `dry_run` writes a
/// config that answers every action without calling anyone, to try the gate.
pub async fn connect(account: &str, dry_run: bool) -> anyhow::Result<Value> {
    let path = config_path()?;
    let mut config = Config {
        schema_version: 1,
        provider: if dry_run { "dry-run" } else { "executor" }.into(),
        account: account.to_owned(),
        mcp_url: None,
        token_endpoint: None,
        client_id: None,
        refresh_token: None,
    };
    if dry_run {
        save(&path, &config)?;
        return Ok(json!({"connected":true,"provider":"dry-run","account":account,"config":path}));
    }
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let mcp = reqwest::Url::parse(EXECUTOR_MCP)?;
    let origin = mcp.origin().ascii_serialization();
    let resource = get_json(
        &http,
        &format!(
            "{origin}/.well-known/oauth-protected-resource{}",
            mcp.path()
        ),
    )
    .await?;
    let issuer = reqwest::Url::parse(
        resource["authorization_servers"][0]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Executor names no authorization server"))?,
    )?;
    let server = get_json(
        &http,
        &format!(
            "{}/.well-known/oauth-authorization-server{}",
            issuer.origin().ascii_serialization(),
            issuer.path()
        ),
    )
    .await?;
    let endpoint = |name: &str| {
        // Only over TLS: the device code and the refresh token travel to these.
        server[name]
            .as_str()
            .filter(|url| url.starts_with("https://"))
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("Executor has no https {name}"))
    };
    let (register, device, token) = (
        endpoint("registration_endpoint")?,
        endpoint("device_authorization_endpoint")?,
        endpoint("token_endpoint")?,
    );
    let client: Value = http
        .post(&register)
        .json(
            &json!({"client_name":"Job Harness","token_endpoint_auth_method":"none",
            "grant_types":["urn:ietf:params:oauth:grant-type:device_code","refresh_token"],
            // Required by the registration endpoint; the device flow never redirects.
            "redirect_uris":["http://127.0.0.1/callback"]}),
        )
        .send()
        .await?
        .json()
        .await?;
    let client_id = client["client_id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Executor did not register a client: {}", client["error"]))?
        .to_owned();
    let code = token_request(
        &http,
        &device,
        &[
            ("client_id", &client_id),
            ("scope", "mcp offline_access"),
            ("resource", EXECUTOR_MCP),
        ],
    )
    .await?;
    let device_code = code["device_code"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Executor did not start sign-in: {}", code["error"]))?;
    eprintln!(
        "Open {} in a browser, sign in to Executor and approve (code {}). Waiting...",
        code["verification_uri_complete"]
            .as_str()
            .or(code["verification_uri"].as_str())
            .unwrap_or_default(),
        code["user_code"].as_str().unwrap_or_default()
    );
    let mut interval = code["interval"].as_u64().unwrap_or(5);
    let deadline = Instant::now() + Duration::from_secs(code["expires_in"].as_u64().unwrap_or(600));
    let granted = loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let reply = token_request(
            &http,
            &token,
            &[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", device_code),
                ("client_id", &client_id),
                ("resource", EXECUTOR_MCP),
            ],
        )
        .await?;
        match reply["error"].as_str() {
            None => break reply,
            Some("authorization_pending") if Instant::now() < deadline => {}
            Some("slow_down") if Instant::now() < deadline => interval += 5,
            Some(error) => anyhow::bail!("Sign-in did not finish: {error}"),
        }
    };
    config.refresh_token = Some(
        granted["refresh_token"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Executor gave no refresh token (offline_access)"))?
            .to_owned(),
    );
    config.client_id = Some(client_id);
    config.token_endpoint = Some(token);
    save(&path, &config)?;
    // Prove it: list the account's labels with the stored credential.
    let labels = Google::new(path.clone())
        .call(&config, "gmail.labels", &json!({"account": account}))
        .await
        .map_err(|(Failure::NotSent(err) | Failure::Unknown(err))| {
            anyhow::anyhow!("Signed in, but listing {account}'s labels failed: {err}")
        })?;
    let labels = labels.as_array().map_or(0, Vec::len);
    Ok(
        json!({"connected":true,"provider":"executor","account":account,"config":path,"labels":labels}),
    )
}

#[cfg(test)]
mod tests;
