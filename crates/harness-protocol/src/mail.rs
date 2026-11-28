//! The `mail` tool of `jh serve`: Gmail and Google Calendar through Executor
//! (<https://executor.sh>), with outbound actions gated by owner presence.
//!
//! The credential (an Executor OAuth refresh token) belongs to the server's user, in
//! `~/.config/job-harness/mail.json` (0600), never in the ledger and never reachable
//! by an agent that only calls the socket. Reading, drafting and archiving always run.
//! Sending, answering an invitation and creating an event run only inside an owner
//! window for the caller's chat session ([`crate::owner`]); otherwise a send is saved
//! as a draft and the answer is `needs_owner`. Every gated attempt is recorded in the
//! ledger's event log. Without `mail.json` nothing changes: the tool answers
//! `mail_not_connected`.
use crate::owner::Windows;
use harness_core::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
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
/// Actions that reach other people: only inside an owner window.
const GATED: &[&str] = &["gmail.send", "calendar.respond", "calendar.createEvent"];
/// The audit events' tool name in the ledger.
const AUDIT: &str = "mail_gate";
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

/// What the audit says about an action, without its body.
fn summary(action: &str, input: &Value) -> String {
    let list = |key: &str| {
        input[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    match action {
        "gmail.send" => format!(
            "{action} to [{}] cc [{}] bcc [{}] subject {:?} reply_to {}",
            list("to"),
            list("cc"),
            list("bcc"),
            input["subject"].as_str().unwrap_or_default(),
            input["replyToMessageId"].as_str().unwrap_or("-")
        ),
        "calendar.respond" => format!(
            "{action} {} event {}",
            input["response"].as_str().unwrap_or_default(),
            input["eventId"].as_str().unwrap_or_default()
        ),
        _ => format!(
            "{action} {:?} at {} with [{}]",
            input["summary"].as_str().unwrap_or_default(),
            input["start"].as_str().unwrap_or_default(),
            list("attendees")
        ),
    }
}

pub struct Mail {
    google: Google,
    engine: Arc<Engine>,
    windows: Windows,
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
    pub fn new(path: PathBuf, engine: Arc<Engine>, windows: Windows) -> Self {
        Self {
            google: Google::new(path),
            engine,
            windows,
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

    /// One `mail` tool call: `{action, input, session?, idempotency_key?}`.
    pub async fn call(&self, args: &Value) -> Value {
        match self.call_inner(args).await {
            Ok(out) => out,
            Err(err) => refuse(
                "mail_failed",
                err.to_string(),
                "Check the server's mail connection; a gated action with an idempotency_key is never repeated blindly.",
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
            Value::Null => json!({}),
            Value::Object(_) => args["input"].clone(),
            _ => {
                return Ok(refuse(
                    "invalid_arguments",
                    "input must be an object",
                    "Pass the action's fields in input.",
                ));
            }
        };
        if action == "gmail.modify" && input["trash"] == true {
            return Ok(refuse(
                "tool_denied",
                "Moving mail to the trash is not offered.",
                "Archive it instead (archive: true).",
            ));
        }
        let config = load(&self.google.path);
        if let Some(config) = &config {
            input["account"] = json!(config.account);
        }
        if !gated {
            let Some(config) = config else {
                return Ok(not_connected());
            };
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
                "Pass a new idempotency_key for each distinct action; repeat it only to retry the same one.",
            ));
        };
        let session = args["session"].as_str().unwrap_or_default();
        let request = json!({"action":action,"input":input,"session":session});
        let about = summary(action, &input);
        let (begun, outcome) = (format!("mail:{key}"), format!("mail:{key}:outcome"));
        if let Some(prior) = self.recorded(outcome.clone()).await? {
            return Ok(replayed(prior));
        }
        if self.recorded(begun.clone()).await?.is_some() {
            return Ok(outcome_unknown(action));
        }
        let Some(left) = self.windows.remaining(session) else {
            let mut drafted = Value::Null;
            if action == "gmail.send"
                && let Some(config) = &config
            {
                drafted = match self.google.call(config, "gmail.draft", &input).await {
                    Ok(draft) => draft,
                    Err(Failure::NotSent(err) | Failure::Unknown(err)) => json!({"error": err}),
                };
            }
            let reason = if session.is_empty() {
                "no chat session was given"
            } else {
                "the owner is not in this chat session now"
            };
            self.audit(
                format!("mail-refused:{}", uuid::Uuid::new_v4()),
                request,
                json!({"status":"refused","summary":format!("refused {about}"),"session":session,"reason":reason,"idempotency_key":key,"drafted":!drafted.is_null()}),
            )
            .await?;
            let message = if action == "gmail.send" && config.is_some() {
                format!(
                    "Not sent: {reason}. Saved as a draft instead; the owner has to send it or ask for it in the desktop chat."
                )
            } else {
                format!(
                    "Not done: {reason}. Only the owner, in the desktop chat, can have this done."
                )
            };
            return Ok(envelope(
                false,
                json!({"drafted": drafted, "action": action}),
                Some((
                    "needs_owner",
                    message,
                    "Tell the owner what is ready and that it needs them; do not retry.",
                )),
            ));
        };
        let Some(config) = config else {
            return Ok(not_connected());
        };
        // Begun before the call, so a crash in between can never be retried blindly.
        if self
            .audit(
                begun,
                request.clone(),
                json!({"status":"begun","summary":format!("begun: {about}"),"session":session,"window_seconds_left":left.as_secs()}),
            )
            .await?
            .is_some()
        {
            return Ok(outcome_unknown(action));
        }
        let (status, result, error) = match self.google.call(&config, action, &input).await {
            Ok(value) => ("done", value, None),
            Err(Failure::NotSent(err)) => ("not_sent", Value::Null, Some(err)),
            Err(Failure::Unknown(err)) => ("unknown", Value::Null, Some(err)),
        };
        let recorded = json!({"status":status,"summary":format!("{status}: {about}"),"session":session,"result":result,"error":error});
        self.audit(outcome, request, recorded.clone()).await?;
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
        server[name]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("Executor has no {name}"))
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
