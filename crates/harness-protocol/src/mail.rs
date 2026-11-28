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
/// Asks waiting for the owner, at most, and for how long (a send's draft stays).
const MAX_ASKS: usize = 20;
const ASK_LIFE: Duration = Duration::from_secs(3600);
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
        .filter(|dir| !dir.is_empty())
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
    /// One line of text: no control or direction-changing characters, 500 at most.
    Line,
    /// Free text (newlines and tabs allowed), 100,000 characters at most.
    Body,
    Flag,
    /// Minutes: a whole number from 1 to 1440.
    Minutes,
    /// Up to 50 lines.
    Lines,
    /// Up to 50 email addresses.
    Addresses,
}

/// The fields an action that writes may carry, with their kinds and whether they are
/// required; `None` for reads, which pass through. Anything else (another mailbox's
/// `from`, another calendar, HTML, `replyAll`) is refused, so what the owner approves
/// is all that is sent, as they read it.
fn fields(action: &str) -> Option<&'static [(&'static str, Kind, bool)]> {
    use Kind::*;
    Some(match action {
        "gmail.send" => &[
            ("to", Addresses, true),
            ("cc", Addresses, false),
            ("bcc", Addresses, false),
            ("subject", Line, true),
            ("body", Body, true),
            ("replyToMessageId", Line, false),
        ],
        "gmail.draft" => &[
            ("to", Addresses, false),
            ("cc", Addresses, false),
            ("bcc", Addresses, false),
            ("subject", Line, false),
            ("body", Body, true),
            ("html", Flag, false),
            ("replyToMessageId", Line, false),
            ("replyAll", Flag, false),
        ],
        "gmail.modify" => &[
            ("threadIds", Lines, true),
            ("archive", Flag, false),
            ("read", Flag, false),
            ("starred", Flag, false),
            ("addLabels", Lines, false),
            ("removeLabels", Lines, false),
        ],
        "calendar.respond" => &[
            ("eventId", Line, true),
            ("response", Line, true),
            ("comment", Body, false),
        ],
        "calendar.createEvent" => &[
            ("summary", Line, true),
            ("start", Line, true),
            ("end", Line, false),
            ("minutes", Minutes, false),
            ("description", Body, false),
            ("location", Line, false),
            ("attendees", Addresses, false),
            ("meet", Flag, false),
            ("timeZone", Line, false),
        ],
        _ => return None,
    })
}

/// Characters that could make a preview read differently from what is sent.
fn hidden(c: char, newlines: bool) -> bool {
    (c.is_control() && !(newlines && (c == '\n' || c == '\t')))
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn fits(kind: Kind, value: &Value) -> bool {
    let line = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.chars().count() <= 500 && !s.chars().any(|c| hidden(c, false)))
    };
    let lines = |v: &Value, each: &dyn Fn(&Value) -> bool| {
        v.as_array()
            .is_some_and(|items| items.len() <= 50 && items.iter().all(each))
    };
    match kind {
        Kind::Line => line(value),
        Kind::Body => value
            .as_str()
            .is_some_and(|s| s.chars().count() <= 100_000 && !s.chars().any(|c| hidden(c, true))),
        Kind::Flag => value.is_boolean(),
        Kind::Minutes => value.as_u64().is_some_and(|m| (1..=1440).contains(&m)),
        Kind::Lines => lines(value, &line),
        Kind::Addresses => lines(value, &|v| {
            line(v)
                && v.as_str()
                    .is_some_and(|s| s.contains('@') && !s.chars().any(char::is_whitespace))
        }),
    }
}

/// Refuse an input with fields the action does not take, or not as it takes them.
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
        if !value.is_null() && !fits(*kind, value) {
            return Err(format!(
                "{action}: '{name}' is not one plain line, a list of them, an address list or a whole number of minutes as it should be, or is too long"
            ));
        }
    }
    let empty = |v: &Value| v.is_null() || v.as_array().is_some_and(Vec::is_empty) || v == "";
    if let Some((name, ..)) = allowed
        .iter()
        .find(|(name, _, required)| *required && input.get(*name).is_none_or(empty))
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
            line("Time zone", text("timeZone").to_owned());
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

/// A string the mailbox or calendar gave, made safe to show: one line, 200 at most.
fn shown(text: &str) -> String {
    text.chars()
        .map(|c| if hidden(c, false) { ' ' } else { c })
        .take(200)
        .collect()
}

/// The first of `keys` that `value` has as a string, made safe to show.
fn field(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| value[*k].as_str())
        .map(shown)
        .unwrap_or_default()
}

/// `a`, or `b` when `a` is empty.
fn or(a: String, b: String) -> String {
    if a.is_empty() { b } else { a }
}

/// A message header (`from`, `subject`) anywhere in a message: as a key, or as a
/// `{name, value}` pair.
fn header(value: &Value, name: &str) -> Option<String> {
    match value {
        Value::Object(map) => map
            .iter()
            .find_map(|(k, v)| {
                (k.eq_ignore_ascii_case(name))
                    .then(|| v.as_str().map(shown))
                    .flatten()
            })
            .or_else(|| {
                (map.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(name)))
                .then(|| map.get("value").and_then(Value::as_str).map(shown))
                .flatten()
            })
            .or_else(|| map.values().find_map(|v| header(v, name))),
        Value::Array(items) => items.iter().find_map(|v| header(v, name)),
        _ => None,
    }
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
    /// Why it did not run straight from the chat.
    reason: String,
    drafted: Value,
    at: Instant,
}

impl Ask {
    /// What the agent is told about its ask.
    fn answer(&self) -> Value {
        json!({"action":self.action,"ask":self.id,"drafted":self.drafted,"preview":self.preview,"why_ask":self.reason})
    }
}

/// The ask's headers on one line, for the audit (the body is in its request).
fn headline(preview: &str) -> String {
    let head = preview.split("\n\n").next().unwrap_or_default();
    head.lines().skip(1).collect::<Vec<_>>().join("; ")
}

pub struct Mail {
    google: Google,
    engine: Arc<Engine>,
    asks: Mutex<Vec<Ask>>,
    /// What the owner typed in the desktop chat lately, from the owner login.
    said: Mutex<Vec<said::Said>>,
    gate: tokio::sync::Mutex<()>,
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
            said: Mutex::new(Vec::new()),
            gate: tokio::sync::Mutex::new(()),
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
            let out = self.google.call(&config, action, &input).await;
            // What the agent changed in the mailbox itself is on record too.
            if matches!(action, "gmail.draft" | "gmail.modify") && out.is_ok() {
                let mut about = input.clone();
                if let Some(fields) = about.as_object_mut() {
                    fields.remove("body");
                    fields.remove("account");
                }
                self.audit(
                    format!("mail-{}", uuid::Uuid::new_v4()),
                    json!({"action":action,"input":input}),
                    json!({"status":"done","summary":format!("{action}: {about}")}),
                )
                .await?;
            }
            return Ok(match out {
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
        // One gated step at a time: asking, approving and discarding never interleave.
        let _gate = self.gate.lock().await;
        if let Some(prior) = self.recorded(format!("mail-outcome:{key}")).await? {
            return Ok(replayed(prior));
        }
        if self.recorded(format!("mail-begun:{key}")).await?.is_some() {
            return Ok(outcome_unknown(action));
        }
        let session = args["session"].as_str().unwrap_or_default();
        let request = json!({"action":action,"input":input});
        let existing = self
            .asks()
            .iter()
            .find(|ask| ask.key == key)
            .map(|ask| (ask.action == action && ask.input == input).then(|| ask.answer()));
        let answer = match existing {
            Some(Some(answer)) => answer,
            Some(None) => {
                return Ok(refuse(
                    "idempotency_conflict",
                    format!("idempotency_key '{key}' already asks for something else"),
                    "Use a new idempotency_key for a different action.",
                ));
            }
            None => {
                // Asked for plainly in the owner's own words: it runs, no click.
                let reason = match self.by_chat(&config, action, &input, session).await {
                    Ok(said) => {
                        let how = format!("asked in chat: \"{}\"", said::excerpt(&said.text));
                        return self.run(&config, key, action, &input, &how).await;
                    }
                    Err(reason) => reason,
                };
                if self.asks().len() >= MAX_ASKS {
                    return Ok(refuse(
                        "needs_owner",
                        "Too many asks are waiting for the owner; nothing was kept.",
                        "Tell the owner asks are waiting; do not ask again until they answer.",
                    ));
                }
                let shown = match self.describe(&config, action, &input).await {
                    Ok(shown) => shown,
                    Err(why) => {
                        return Ok(refuse(
                            "invalid_arguments",
                            why,
                            "Check the id with calendar.agenda.",
                        ));
                    }
                };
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
                let ask = Ask {
                    id: uuid::Uuid::new_v4().to_string(),
                    key: key.to_owned(),
                    action: action.to_owned(),
                    input: input.clone(),
                    preview: shown,
                    reason,
                    drafted,
                    at: Instant::now(),
                };
                // A key asked before (then lost to a restart or expiry) for something
                // else is refused by the ledger.
                self.audit(
                    format!("mail-ask:{key}"),
                    request.clone(),
                    json!({"status":"asked","summary":format!("asked: {action} {}", headline(&ask.preview)),
                        "ask":ask.id,"request":request,"drafted":ask.drafted}),
                )
                .await?;
                let answer = ask.answer();
                self.asks().push(ask);
                answer
            }
        };
        let why = answer["why_ask"].as_str().unwrap_or_default();
        let message = if action == "gmail.send" {
            format!(
                "Not sent ({why}). It is saved as a draft and waits for the owner's click in the desktop app."
            )
        } else {
            format!("Not done ({why}). It waits for the owner's click in the desktop app.")
        };
        Ok(envelope(
            false,
            answer,
            Some((
                "needs_owner",
                message,
                "Tell the owner it is ready and waits for their click, and why; do not ask again or work around it.",
            )),
        ))
    }

    /// The ask as the owner will see it. What it answers or replies to is named by the
    /// mailbox and the calendar, not by the agent: an invitation's title, time and
    /// organizer, a reply's original sender and subject. An invitation that cannot be
    /// found is refused.
    async fn describe(
        &self,
        config: &Config,
        action: &str,
        input: &Value,
    ) -> Result<String, String> {
        let shown = preview(action, input);
        let (head, rest) = shown.split_once('\n').unwrap_or((&shown, ""));
        let about = match action {
            "calendar.respond" => {
                let agenda = json!({"account":config.account,"days":120});
                let id = input["eventId"].as_str().unwrap_or_default();
                let event = match self.google.call(config, "calendar.agenda", &agenda).await {
                    Ok(events) => find_event(&events, id),
                    Err(_) => None,
                }
                .ok_or("That invitation is not in the calendar's next 120 days.")?;
                format!(
                    "Event: {}\nWhen: {}\nOrganizer: {}",
                    field(&event, &["summary", "title"]),
                    or(
                        field(&event["start"], &["dateTime", "date"]),
                        field(&event, &["start"])
                    ),
                    or(
                        field(&event["organizer"], &["email", "displayName"]),
                        field(&event, &["organizer"])
                    ),
                )
            }
            "gmail.send" if input["replyToMessageId"].is_string() => {
                let read = json!({"account":config.account,"messageId":input["replyToMessageId"]});
                match self.google.call(config, "gmail.readMessage", &read).await {
                    Ok(message) => format!(
                        "Replying to: {} ({})",
                        header(&message, "from").unwrap_or_else(|| "an unknown sender".into()),
                        header(&message, "subject").unwrap_or_default()
                    ),
                    Err(_) => {
                        "Replying to: a message the mailbox could not show; look before sending"
                            .into()
                    }
                }
            }
            _ => return Ok(shown),
        };
        Ok(format!("{head}\n{about}\n{rest}"))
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
            // Newest first: the one just asked for in the chat is the one shown.
            let asks: Vec<Value> = self
                .asks()
                .iter()
                .rev()
                .map(|ask| {
                    json!({"id":ask.id,"action":ask.action,"preview":ask.preview,"reason":ask.reason,
                        "asked_seconds_ago":ask.at.elapsed().as_secs()})
                })
                .collect();
            return Ok(envelope(true, json!({"asks":asks}), None));
        }
        if op == "said" {
            let mut said = self.said.lock().unwrap_or_else(|e| e.into_inner());
            said.retain(|s| s.at.elapsed() < said::SAID_LIFE);
            if said.len() >= said::MAX_SAID {
                said.remove(0);
            }
            said.push(said::Said {
                session: request["session"].as_str().unwrap_or_default().to_owned(),
                text: request["text"].as_str().unwrap_or_default().to_owned(),
                at: Instant::now(),
            });
            return Ok(envelope(true, json!({"heard":true}), None));
        }
        let _gate = self.gate.lock().await;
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
        let about = format!("{action} {}", headline(&ask.preview));
        let outcome = format!("mail-outcome:{key}");
        if let Some(prior) = self.recorded(outcome.clone()).await? {
            return Ok(replayed(prior));
        }
        if op == "discard" {
            let recorded = json!({"status":"discarded","summary":format!("discarded: {about}")});
            self.audit(outcome, request, recorded).await?;
            return Ok(envelope(true, json!({"discarded":true}), None));
        }
        let Some(config) = load(&self.google.path) else {
            return Ok(not_connected());
        };
        self.run(&config, key, action, input, "approved").await
    }

    /// Run a gated action once: `begun` before the call (so a crash in between is
    /// never retried blindly), its outcome after.
    async fn run(
        &self,
        config: &Config,
        key: &str,
        action: &str,
        input: &Value,
        how: &str,
    ) -> anyhow::Result<Value> {
        let request = json!({"action":action,"input":input});
        let about = format!("{action} {}", headline(&preview(action, input)));
        if self
            .audit(
                format!("mail-begun:{key}"),
                request.clone(),
                json!({"status":"begun","summary":format!("{how}, begun: {about}")}),
            )
            .await?
            .is_some()
        {
            return Ok(outcome_unknown(action));
        }
        let (status, result, error) = match self.google.call(config, action, input).await {
            Ok(value) => ("done", value, None),
            Err(Failure::NotSent(err)) => ("not_sent", Value::Null, Some(err)),
            Err(Failure::Unknown(err)) => ("unknown", Value::Null, Some(err)),
        };
        let recorded = json!({"status":status,"summary":format!("{status}: {about}"),"how":how,"result":result,"error":error});
        self.audit(format!("mail-outcome:{key}"), request, recorded.clone())
            .await?;
        Ok(match status {
            "done" => envelope(
                true,
                json!({"action":action,"how":how,"result":result}),
                None,
            ),
            _ => replayed(recorded),
        })
    }

    /// The owner's latest message in `session` if it plainly asks for this action and
    /// names everyone it reaches; it is used up. Otherwise why a click is needed.
    async fn by_chat(
        &self,
        config: &Config,
        action: &str,
        input: &Value,
        session: &str,
    ) -> Result<said::Said, String> {
        let latest = {
            let said = self.said.lock().unwrap_or_else(|e| e.into_inner());
            said.iter()
                .rev()
                .find(|s| s.session == session && s.at.elapsed() < said::SAID_LIFE)
                .map(|s| (s.text.clone(), s.at))
        };
        let (text, at) =
            latest.ok_or("not asked for in a desktop chat message in the last 10 minutes")?;
        let words = said::words(&text);
        said::intent(
            action,
            input["response"].as_str().unwrap_or_default(),
            &words,
        )?;
        let list = |key: &str| -> Vec<String> {
            input[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        let unnamed = |who: &String| format!("{who} is not named in your message");
        match action {
            "gmail.send" => {
                // A reply may go to its sender named by name or company; anyone else
                // must be named by address.
                let sender = match input["replyToMessageId"].as_str() {
                    Some(id) => {
                        let read = json!({"account":config.account,"messageId":id});
                        match self.google.call(config, "gmail.readMessage", &read).await {
                            Ok(message) => header(&message, "from"),
                            Err(_) => None,
                        }
                    }
                    None => None,
                };
                for who in list("to") {
                    let is_sender = sender
                        .as_deref()
                        .is_some_and(|s| said::address(s) == said::address(&who));
                    let named = if is_sender {
                        said::names_person(&text, &words, sender.as_deref().unwrap_or_default())
                    } else {
                        said::names_address(&text, &who)
                    };
                    if !named {
                        return Err(unnamed(&who));
                    }
                }
                if let Some(who) = list("cc")
                    .iter()
                    .chain(&list("bcc"))
                    .find(|w| !said::names_address(&text, w))
                {
                    return Err(unnamed(who));
                }
            }
            "calendar.respond" => {
                let agenda = json!({"account":config.account,"days":120});
                let id = input["eventId"].as_str().unwrap_or_default();
                let event = match self.google.call(config, "calendar.agenda", &agenda).await {
                    Ok(events) => find_event(&events, id),
                    Err(_) => None,
                }
                .ok_or("the invitation is not in the calendar")?;
                let organizer = or(
                    field(&event["organizer"], &["email"]),
                    field(&event, &["organizer"]),
                );
                let organizer = match field(&event["organizer"], &["displayName"]) {
                    name if !name.is_empty() => format!("{name} <{organizer}>"),
                    _ => organizer,
                };
                let title = said::words(&field(&event, &["summary", "title"]));
                let named = said::names_person(&text, &words, &organizer)
                    || title.iter().any(|w| {
                        w.chars().count() >= 4
                            && !said::GENERIC.contains(&w.as_str())
                            && words.contains(w)
                    });
                if !named {
                    return Err(
                        "your message does not name this invitation's organizer or event".into(),
                    );
                }
            }
            _ => {
                if let Some(who) = list("attendees")
                    .iter()
                    .find(|w| !said::names_address(&text, w))
                {
                    return Err(unnamed(who));
                }
            }
        }
        // One action per message.
        let mut said = self.said.lock().unwrap_or_else(|e| e.into_inner());
        let at = said
            .iter()
            .position(|s| s.session == session && s.at == at)
            .ok_or("your message was already used for another action")?;
        Ok(said.remove(at))
    }
}

impl Google {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            http: reqwest::Client::builder()
                .https_only(true)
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
        .https_only(true)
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
            .filter(|url| url.starts_with("https://"))
            .ok_or_else(|| anyhow::anyhow!("Executor names no https authorization server"))?,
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

mod said;
#[cfg(test)]
mod tests;
