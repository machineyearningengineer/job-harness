//! Browser Relay is an optional host process. It never receives ledger settings.
use clap::{Args, ValueEnum};
use job_harness_core::HarnessError;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};

pub fn servers(ledger: Value, preference: Option<&str>, active: bool) -> Value {
    let mut config = json!({"mcpServers":{"job-harness":ledger}});
    if active && matches!(preference, None | Some("browser-relay")) {
        config["mcpServers"]["browser-relay"] = json!({"command":config["mcpServers"]["job-harness"]["command"],"args":["browser","mcp"]});
    }
    config
}

#[cfg(unix)]
pub fn available() -> bool {
    use std::os::unix::{fs::PermissionsExt, net::UnixStream};
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|p| {
        p.join("browser-relay")
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }) && UnixStream::connect(
        PathBuf::from(home)
            .join(".browser-relay")
            .join(pinned().unwrap_or_else(|| "jobs".into()))
            .join("agent.sock"),
    )
    .is_ok()
}
#[cfg(not(unix))]
pub fn available() -> bool {
    false
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub(crate) enum Action {
    Serve,
    View,
    Status,
    /// Subscribe to control changes and notify on human handoff.
    Watch,
    Mcp,
    Duplex,
    /// Pin --browser NAME for this host's agents. Without --browser, unpin.
    Pin,
}

/// Holds only a browser identity name. The browser's cookies, passkeys and profile
/// stay in its own storage on its own host.
fn pin_path() -> anyhow::Result<PathBuf> {
    Ok(crate::host::settings_path()?.with_file_name("browser"))
}
/// The identity agents on this host use, read once when an agent's browser starts.
pub fn pinned() -> Option<String> {
    let name = std::fs::read_to_string(pin_path().ok()?).ok()?;
    Some(name.trim().to_owned()).filter(|n| !n.is_empty())
}
fn identity_name(name: &str) -> anyhow::Result<&str> {
    if (1..=48).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Ok(name)
    } else {
        Err(HarnessError::new(
            "invalid_arguments",
            "Use a browser name of 1 to 48 letters, digits, underscores or hyphens, as browser-relay list shows it.",
        )
        .into())
    }
}

#[derive(Args)]
pub(crate) struct Browser {
    #[arg(value_enum)]
    action: Action,
    /// Isolate the browser under this run ID. Omit for the desktop's jobs session.
    #[arg(long)]
    run_id: Option<String>,
    /// Stable application record path. Only a digest is sent to the browser host.
    #[arg(long, conflicts_with = "run_id")]
    application: Option<String>,
    /// A named browser identity, such as `mac-chrome` from `browser-relay duplex`. MCP
    /// without --run-id or --application uses the pinned one, else the jobs session.
    #[arg(long, conflicts_with_all = ["run_id", "application"])]
    browser: Option<String>,
    /// Start dedicated local Chrome with system passkeys (serve or duplex).
    #[arg(long)]
    passkeys: bool,
    /// Open the matching viewer on each pause and keep watching (watch only).
    #[arg(long)]
    open: bool,
    /// Print a private viewer file for an embedded host (view only).
    #[arg(long)]
    no_open: bool,
    /// Browser host for view, status or MCP. For duplex, the remote agent host.
    #[arg(long)]
    ssh: Option<String>,
    #[arg(long, requires = "ssh")]
    identity: Option<PathBuf>,
    /// Directory of files available for upload, on the browser host. Default: the folder
    /// `jh mcp` copies prepared CVs into.
    #[arg(long)]
    uploads: Option<PathBuf>,
}
impl Browser {
    pub fn protocol(&self) -> bool {
        self.action == Action::Mcp
    }

    fn command(&self) -> anyhow::Result<Command> {
        let invalid = |s| HarnessError::new("invalid_arguments", s);
        // Only an agent's own route follows the pin. Serving or watching a pinned
        // name from this host would start or observe the wrong browser.
        let chosen = self.browser.clone().or_else(|| {
            (self.action == Action::Mcp
                && self.ssh.is_none()
                && self.run_id.is_none()
                && self.application.is_none())
            .then(pinned)
            .flatten()
        });
        let name = match &self.run_id {
            _ if chosen.is_some() => identity_name(chosen.as_deref().unwrap())?.to_owned(),
            None if self.application.is_some() => {
                let record = self.application.as_deref().unwrap();
                if !record.starts_with("applications/")
                    || !record.ends_with(".md")
                    || record.contains('\\')
                    || record.split('/').any(|s| matches!(s, "" | "." | ".."))
                {
                    return Err(
                        invalid("Use the workspace-relative applications/record.md path.").into(),
                    );
                }
                format!(
                    "jobs-app-{}",
                    &job_harness_core::domain::digest(record.as_bytes())[..24]
                )
            }
            None => "jobs".into(),
            // Relay's grants cover only sessions named in lower case, digits
            // and hyphens (SEAM's Identity names), so run IDs keep to those.
            // Ledger-generated run IDs are lower-case UUIDs.
            Some(id) if browser_run_id(id) => format!("jobs-{id}"),
            Some(id)
                if (1..=43).contains(&id.len())
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
            {
                // Suggest a form only when it is itself accepted.
                let fit = id.to_ascii_lowercase().replace('_', "-");
                let fit = fit.trim_start_matches('-');
                let example = if browser_run_id(fit) {
                    format!(", such as {fit} if no session of that name exists yet")
                } else {
                    String::new()
                };
                return Err(HarnessError::new(
                    "invalid_arguments",
                    format!(
                        "Use a run ID of lower-case letters, digits and hyphens{example}. Browser Relay grants cover only sessions named that way. Pick a name no other run uses, so each run keeps its own browser. A browser profile already made for jobs-{id} stays in Relay's folder, untouched."
                    ),
                )
                .into());
            }
            _ => {
                return Err(invalid(
                    "Use a run ID of 1 to 43 lower-case letters, digits or hyphens.",
                )
                .into());
            }
        };
        if (self.action == Action::Serve && self.ssh.is_some())
            || (self.action == Action::Duplex && self.ssh.is_none())
            || (self.action != Action::Serve && self.uploads.is_some())
        {
            return Err(invalid("Run serve on the browser host. Only serve accepts --uploads. Duplex requires --ssh.").into());
        }
        if (self.passkeys && !matches!(self.action, Action::Serve | Action::Duplex))
            || (self.open && self.action != Action::Watch)
            || (self.no_open && self.action != Action::View)
        {
            return Err(invalid(
                "Use --passkeys with serve or duplex, --open with watch and --no-open with view.",
            )
            .into());
        }
        let action = if self.action == Action::Watch {
            Action::Mcp
        } else {
            self.action
        };
        let mut cmd = Command::new("browser-relay");
        cmd.arg(action.to_possible_value().unwrap().get_name())
            .args(["--session", &name]);
        // The agent this route speaks for, as `browser-relay grant --agent NAME`
        // names it on the browser host: a name, not a credential. Watch and
        // status only observe, so they share a name a person can grant
        // `--observe`. A name already set is kept. Relays without grants
        // ignore the variable.
        if std::env::var_os(RELAY_AGENT).is_none() {
            match self.action {
                Action::Mcp => cmd.env(RELAY_AGENT, MCP_AGENT),
                Action::Watch | Action::Status => cmd.env(RELAY_AGENT, WATCH_AGENT),
                _ => &mut cmd,
            };
        }
        if let Some(ssh) = &self.ssh {
            cmd.arg("--ssh").arg(ssh);
        }
        if let Some(identity) = &self.identity {
            cmd.arg("--identity").arg(identity);
        }
        if let Some(uploads) = &self.uploads {
            cmd.arg("--uploads").arg(uploads);
        }
        if self.passkeys {
            cmd.arg("--passkeys");
        }
        if self.no_open {
            cmd.arg("--no-open");
        }
        Ok(cmd)
    }
    pub fn run(mut self) -> anyhow::Result<()> {
        if self.action == Action::Serve && self.uploads.is_none() {
            self.uploads = crate::host::uploads_dir();
            if let Some(dir) = &self.uploads {
                std::fs::create_dir_all(dir)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
                }
            }
        }
        if self.action == Action::Pin {
            if self.ssh.is_some() || self.run_id.is_some() || self.application.is_some() {
                return Err(HarnessError::new(
                    "invalid_arguments",
                    "Pin with --browser NAME only, on the agent host.",
                )
                .into());
            }
            let path = pin_path()?;
            match &self.browser {
                Some(name) => {
                    identity_name(name)?;
                    std::fs::create_dir_all(path.parent().unwrap())?;
                    std::fs::write(&path, format!("{name}\n"))?;
                }
                None => match std::fs::remove_file(&path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                },
            }
            println!("{}", json!({"pinned": self.browser}));
            return Ok(());
        }
        let mut cmd = self.command()?;
        if self.action == Action::Mcp {
            return mcp(cmd);
        }
        if self.action == Action::Watch {
            let open = std::mem::take(&mut self.open);
            self.action = Action::View;
            let mut viewer: Option<std::process::Child> = None;
            let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
            let mut input = child.stdin.take().unwrap();
            let result = watch(
                BufReader::new(child.stdout.take().unwrap()),
                &mut input,
                |message| {
                    notify(message);
                    // One viewer at a time; a pause after it closes opens a new one.
                    let showing = viewer
                        .as_mut()
                        .is_some_and(|v| matches!(v.try_wait(), Ok(None)));
                    if open && !showing {
                        viewer = self
                            .command()
                            .ok()
                            .and_then(|mut view| view.arg("--exit-on-close").spawn().ok());
                    }
                },
            );
            drop(input);
            child.wait()?;
            return result;
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let err = cmd.exec();
            Err(HarnessError::new(
                "missing_resource",
                format!("Could not launch browser-relay ({err}). Install Browser Relay on PATH."),
            )
            .into())
        }
        #[cfg(not(unix))]
        {
            let _ = &mut cmd;
            anyhow::bail!("Browser Relay requires macOS or Linux.")
        }
    }
}
const SET_ASIDE: &str = "Not handed off. A run never solves or waits on a CAPTCHA or other verification: a pause would hold this browser from every later role. Set the role aside: if begin_submission ran for it, call finish_submission with outcome outcome_unknown first. Then call update_application with tracking {\"blocked\":\"captcha\",\"blocked_url\":\"<this page's URL>\",\"next_action\":\"Clear the CAPTCHA, then reconcile and apply\"}, which frees its reservation and queues it for later. Then go on to the next role in this browser.";

const NO_WORKFLOW: &str = "Not run. This Browser Relay has not shown that it limits what a workflow may pause for, so a script could hold this browser on a CAPTCHA. Use the individual browser tools instead, and hand_off (browser_handoff on an older Relay) with purpose authentication or question for a human step. Updating Browser Relay on this host and reconnecting makes run_workflow available.";

const UNREADABLE: &str =
    "Not sent: send one JSON-RPC object per line, as JSON this proxy can read.";

/// Relay's tool names by version: browser_handoff before Relay #59 renamed its tools,
/// hand_off after, and either behind a gateway such as latch as <route>__hand_off. Compare
/// letters and digits only, so a spelling not listed here still matches.
fn relay_tool(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}
fn is_workflow(name: &str) -> bool {
    let name = relay_tool(name);
    name.ends_with("runworkflow") || name.ends_with("browserrun")
}

enum Screened {
    Blank,
    Forward(Value),
    Refuse(Value),
}

/// Owen's policy, on every agent's only route to the browser: a verification handoff
/// never reaches Relay, so nothing pauses or parks. A workflow script can hand off too,
/// and can build that call at run time, so only Relay can judge it: a workflow goes
/// through once Relay has shown it holds scripts to `HANDOFFS` (`limited`). Relay gets the value judged here, re-encoded, never
/// the agent's bytes, so a line the two parsers read differently cannot slip past; a
/// line this side cannot read, or that is not one object, goes no further.
fn screen(line: &[u8], limited: bool) -> Screened {
    if line.iter().all(u8::is_ascii_whitespace) {
        return Screened::Blank;
    }
    let msg = match serde_json::from_slice(line) {
        Ok(msg @ Value::Object(_)) => msg,
        _ => {
            return Screened::Refuse(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":UNREADABLE}}),
            );
        }
    };
    if msg["method"] != "tools/call" {
        return Screened::Forward(msg);
    }
    let name = msg["params"]["name"].as_str().unwrap_or_default();
    let text = if relay_tool(name).ends_with("handoff")
        && msg["params"]["arguments"]["purpose"] == "verification"
    {
        SET_ASIDE
    } else if is_workflow(name) && !limited {
        NO_WORKFLOW
    } else {
        return Screened::Forward(msg);
    };
    // A notification gets no answer, as Relay gives none.
    if msg.get("id").is_none() {
        return Screened::Blank;
    }
    Screened::Refuse(
        json!({"jsonrpc":"2.0","id":msg["id"],"result":{"resultType":"complete","isError":true,"content":[{"type":"text","text":text}]}}),
    )
}

/// One JSON-RPC line. serde_json writes U+2028 and U+2029 raw inside strings, and
/// some Node line readers split on them, so escape both.
fn encode(msg: &Value) -> String {
    msg.to_string()
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Whether Relay lists this workflow tool as held to `HANDOFFS` or fewer. A Relay
/// that ignores the setting lists no such limit.
fn is_limited(tool: &Value) -> bool {
    tool["_meta"][HANDOFFS_META]
        .as_array()
        .is_some_and(|purposes| {
            purposes.iter().all(|p| {
                p.as_str()
                    .is_some_and(|p| HANDOFFS.split(',').any(|h| h == p))
            })
        })
}

/// Read Relay's tool list for `limited`, and leave refused workflows out of
/// discovery. Other lines pass unchanged.
fn hide_workflows(line: &[u8], limited: &AtomicBool) -> Option<Vec<u8>> {
    if !line.windows(7).any(|w| w == b"\"tools\"") {
        return None;
    }
    let mut msg: Value = serde_json::from_slice(line).ok()?;
    let tools = msg.get_mut("result")?.get_mut("tools")?.as_array_mut()?;
    let workflow = |t: &Value| is_workflow(t["name"].as_str().unwrap_or_default());
    let mut listed = tools.iter().filter(|t| workflow(t)).peekable();
    let held = listed.peek().is_some() && listed.all(is_limited);
    limited.store(held, Ordering::SeqCst);
    if held {
        return None;
    }
    let before = tools.len();
    tools.retain(|t| !workflow(t));
    (tools.len() != before).then(|| {
        let mut out = encode(&msg).into_bytes();
        out.push(b'\n');
        out
    })
}

/// A run ID `jh browser` accepts: one whose `jobs-` session Relay's grants
/// can cover, and not an application session's reserved form.
fn browser_run_id(id: &str) -> bool {
    (1..=43).contains(&id.len())
        && !id.starts_with('-')
        && !(id.starts_with("app-") && id.len() == 28)
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Browser Relay's variable naming the agent a client speaks for.
const RELAY_AGENT: &str = "BROWSER_RELAY_AGENT";
const MCP_AGENT: &str = "job-harness";
const WATCH_AGENT: &str = "job-harness-watch";

/// Browser Relay's variable for the purposes a workflow script may pause for, and the
/// key it lists them under on the workflow tool. Never verification: see `screen`.
const RELAY_HANDOFFS: &str = "BROWSER_RELAY_WORKFLOW_HANDOFFS";
const HANDOFFS: &str = "authentication,question";
const HANDOFFS_META: &str = "browser-relay/workflow-handoffs";

fn mcp(mut cmd: Command) -> anyhow::Result<()> {
    // Always this limit, whatever the caller has set: it is policy, not a preference.
    let mut child = cmd
        .env(RELAY_HANDOFFS, HANDOFFS)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|err| {
            HarnessError::new(
                "missing_resource",
                format!("Could not launch browser-relay ({err}). Install Browser Relay on PATH."),
            )
        })?;
    let out = std::sync::Arc::new(std::sync::Mutex::new(std::io::stdout()));
    let relay = BufReader::new(child.stdout.take().unwrap());
    let limited = std::sync::Arc::new(AtomicBool::new(false));
    let (to_agent, seen) = (out.clone(), limited.clone());
    let pump = std::thread::spawn(move || relay_lines(relay, &to_agent, &seen));
    let mut to_relay = child.stdin.take().unwrap();
    let result = filter(std::io::stdin().lock(), &mut to_relay, &out, &limited);
    drop(to_relay);
    let status = child.wait()?;
    let _ = pump.join();
    result?;
    std::process::exit(status.code().unwrap_or(1))
}

fn relay_lines(
    mut from: impl BufRead,
    to: &std::sync::Mutex<impl Write>,
    limited: &AtomicBool,
) -> std::io::Result<()> {
    let mut line = Vec::new();
    while from.read_until(b'\n', &mut line)? > 0 {
        let shown = hide_workflows(&line, limited);
        let mut to = to.lock().unwrap();
        to.write_all(shown.as_deref().unwrap_or(&line))?;
        to.flush()?;
        line.clear();
    }
    Ok(())
}

fn filter(
    mut from: impl BufRead,
    relay: &mut impl Write,
    agent: &std::sync::Mutex<impl Write>,
    limited: &AtomicBool,
) -> std::io::Result<()> {
    let mut line = Vec::new();
    while from.read_until(b'\n', &mut line)? > 0 {
        match screen(&line, limited.load(Ordering::SeqCst)) {
            Screened::Blank => {}
            Screened::Forward(msg) => {
                writeln!(relay, "{}", encode(&msg))?;
                relay.flush()?;
            }
            Screened::Refuse(reply) => {
                let mut agent = agent.lock().unwrap();
                writeln!(agent, "{reply}")?;
                agent.flush()?;
            }
        }
        line.clear();
    }
    Ok(())
}

// Start the subscription before taking the status snapshot. This also catches
// sessions already paused when a laptop connects or wakes up.
fn watch(
    reader: impl BufRead,
    input: &mut impl Write,
    mut alert: impl FnMut(&str),
) -> anyhow::Result<()> {
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"events/stream","params":{"name":"browser.control","cursor":null}})
    )?;
    // Relay renamed browser_status to get_status. Ask by the new name, then the old.
    let status = |id: u8, name: &str| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":{}}});
    let mut paused = false;
    for line in reader.lines() {
        let msg: Value = serde_json::from_str(&line?)?;
        if msg.get("error").is_some() || msg["result"]["isError"] == true {
            if msg["id"] == 2 {
                writeln!(input, "{}", status(3, "browser_status"))?;
                continue;
            }
            anyhow::bail!("Browser Relay events unavailable. Check the session and Relay version.")
        }
        let data = match msg["method"].as_str() {
            Some("notifications/events/active") => {
                writeln!(input, "{}", status(2, "get_status"))?;
                continue;
            }
            Some("notifications/events/event") if msg["params"]["name"] == "browser.control" => {
                msg["params"]["data"].clone()
            }
            None if msg["id"] == 2 || msg["id"] == 3 => serde_json::from_str(
                msg["result"]["content"][0]["text"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("Missing browser status"))?,
            )?,
            None if msg["id"] == 1 => break,
            _ => continue,
        };
        let next = data["mode"] == "paused";
        if next && !paused {
            alert(match data["purpose"].as_str() {
                Some("authentication") => "Sign-in requested",
                Some("verification") => "Verification requested",
                Some("question") => "An answer is needed",
                _ if data["reason"] == "disconnect" => "Controller disconnected",
                _ => "Browser paused for review",
            });
        }
        paused = next;
    }
    anyhow::bail!("Browser watch disconnected. Reconnect and check status before acting.")
}

fn notify(message: &str) {
    println!("{message}");
    #[cfg(target_os = "macos")]
    let _ = Command::new("osascript")
        .args([
            "-e",
            &format!(r#"display notification "{message}" with title "Job Harness""#),
        ])
        .status();
    #[cfg(target_os = "linux")]
    let _ = Command::new("notify-send")
        .args(["Job Harness", message])
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_browser_is_independent_of_ledger_and_agent() {
        let mut b = Browser {
            action: Action::Mcp,
            run_id: Some("batch-123".into()),
            ssh: Some("user@host".into()),
            identity: Some("a key".into()),
            uploads: None,
            application: None,
            browser: None,
            passkeys: false,
            open: false,
            no_open: false,
        };
        assert_eq!(
            b.command().unwrap().get_args().collect::<Vec<_>>(),
            [
                "mcp",
                "--session",
                "jobs-batch-123",
                "--ssh",
                "user@host",
                "--identity",
                "a key"
            ]
        );
        // Run IDs keep to names Relay's grants cover; the ledger's are UUIDs.
        b.run_id = Some("0b5a3c1e-7f2d-4e8a-9c61-2d4f8e0a7b13".into());
        assert!(b.command().is_ok());
        for id in ["Batch_1", "batch_1", "Batch-1"] {
            b.run_id = Some(id.into());
            let err = b.command().unwrap_err().to_string();
            assert!(
                err.contains("such as batch-1 ") && err.contains("untouched"),
                "{err}"
            );
            // The suggestion is accepted when retried.
            b.run_id = Some("batch-1".into());
            assert!(b.command().is_ok());
        }
        // Never a suggestion that would itself be refused.
        for (id, fit) in [
            ("APP-0123456789abcdef01234567", None),
            ("_trial", Some("trial")),
            ("__", None),
        ] {
            b.run_id = Some(id.into());
            let err = b.command().unwrap_err().to_string();
            match fit {
                Some(fit) => assert!(err.contains(&format!("such as {fit} ")), "{err}"),
                None => assert!(!err.contains("such as"), "{err}"),
            }
        }
        b.run_id = Some("-trial".into());
        assert!(b.command().is_err());
        b.run_id = Some("../other".into());
        assert!(b.command().is_err());
        b.run_id = None;
        b.action = Action::Serve;
        assert!(b.command().is_err());
        b.ssh = None;
        b.identity = None;
        assert_eq!(b.command().unwrap().get_args().last().unwrap(), "jobs");
        b.passkeys = true;
        b.application = Some("applications/acme.md".into());
        let first = b.command().unwrap();
        let session = first.get_args().nth(2).unwrap();
        assert!(first.get_args().any(|v| v == "--passkeys"));
        assert!(!session.to_string_lossy().contains("acme"));
        b.action = Action::Watch;
        assert!(b.command().is_err());
        b.passkeys = false;
        assert_eq!(session, b.command().unwrap().get_args().nth(2).unwrap());
        b.application = Some("applications/another.md".into());
        assert_ne!(session, b.command().unwrap().get_args().nth(2).unwrap());
        b.application = Some("applications/../escape.md".into());
        assert!(b.command().is_err());
        b.application = None;
        b.action = Action::Duplex;
        assert!(b.command().is_err());
    }

    #[test]
    fn relay_choice_respects_legacy_clients_and_explicit_preferences() {
        let ledger = json!({"command":"/opt/jh","args":["--root","private","mcp"]});
        for (preference, active, selected) in [
            (None, true, true),
            (None, false, false),
            (Some("playwright"), true, false),
            (Some("browser-relay"), true, true),
        ] {
            let result = servers(ledger.clone(), preference, active);
            assert_eq!(
                result["mcpServers"].get("browser-relay").is_some(),
                selected
            );
            if selected {
                assert_eq!(
                    result["mcpServers"]["browser-relay"]["args"],
                    json!(["browser", "mcp"])
                );
            }
        }
    }
    #[test]
    fn verification_handoff_is_set_aside_and_never_reaches_relay() {
        let call = |name: &str, args: Value| {
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":args,"_meta":{"org.job-harness/acp-session":"t"}}}).to_string()
        };
        // Relay before and after #59, and both behind a latch route.
        let names = [
            "browser_handoff",
            "hand_off",
            "relay__hand_off",
            "relay__browser_handoff",
        ];
        let mut lines = vec![];
        for name in names {
            lines.push(call(
                name,
                json!({"epoch":"e","purpose":"verification","wait":true}),
            ));
            lines.push(call(name, json!({"epoch":"e","purpose":"verification"})));
            lines.push(call(
                name,
                json!({"epoch":"e","purpose":"authentication","wait":true}),
            ));
        }
        for name in [
            "run_workflow",
            "browser_run",
            "relay__run_workflow",
            "relay__browser_run",
        ] {
            lines.push(call(
                name,
                json!({"source":"browser(\"inspect\") return browser(\"hand\"..\"off\")"}),
            ));
        }
        for name in ["browser_click", "click_element"] {
            lines.push(json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":name,"arguments":{"purpose":"verification"}}}).to_string());
        }
        let lines = lines.join("\n") + "\n";
        let mut relay = Vec::new();
        let agent = std::sync::Mutex::new(Vec::new());
        filter(
            lines.as_bytes(),
            &mut relay,
            &agent,
            &AtomicBool::new(false),
        )
        .unwrap();
        let replies: Vec<Value> = String::from_utf8(agent.into_inner().unwrap())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 2 * names.len() + 4);
        assert!(
            replies
                .iter()
                .all(|r| r["id"] == 7 && r["result"]["isError"] == true)
        );
        let text = |r: &Value| {
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert!(
            replies[..2 * names.len()]
                .iter()
                .all(|r| text(r) == SET_ASIDE)
        );
        assert!(text(&replies[0]).contains("\"blocked\":\"captcha\""));
        assert!(
            replies[2 * names.len()..]
                .iter()
                .all(|r| text(r) == NO_WORKFLOW)
        );
        let passed: Vec<Value> = String::from_utf8(relay)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let passed_names: Vec<&str> = passed
            .iter()
            .map(|m| m["params"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            passed_names,
            [names.as_slice(), &["browser_click", "click_element"]].concat()
        );
        assert!(
            passed[..names.len()]
                .iter()
                .all(|m| m["params"]["arguments"]["purpose"] == "authentication"
                    && m["params"]["_meta"]["org.job-harness/acp-session"] == "t")
        );
    }
    #[test]
    fn a_line_this_side_cannot_read_never_reaches_relay() {
        let handoff = r#""method":"tools/call","params":{"name":"hand_off","arguments":{"epoch":"e","purpose":"verification"}}"#;
        let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
        let lines = [
            // Valid for Node's JSON.parse, beyond what serde_json reads here.
            format!(r#"{{"jsonrpc":"2.0","id":1,{handoff},"pad":{deep}}}"#),
            format!(r#"{{"jsonrpc":"2.0","id":2,{handoff},"pad":"\ud800"}}"#),
            format!(r#"{{"jsonrpc":"2.0","id":3,{handoff},"pad":1e400}}"#),
            // Two requests where Relay's line reader would split on a bare CR.
            format!("{{\"id\":4,\"method\":\"ping\"}}\r{{\"jsonrpc\":\"2.0\",\"id\":5,{handoff}}}"),
            format!(r#"[{{"jsonrpc":"2.0","id":6,{handoff}}}]"#),
            "not json".into(),
            "   ".into(),
        ];
        let mut input = lines.join("\n").into_bytes();
        input.extend_from_slice(
            b"\n{\"id\":7,\"x\":\"\xff\"}\n{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"ping\"}\n",
        );
        let mut relay = Vec::new();
        let agent = std::sync::Mutex::new(Vec::new());
        filter(
            input.as_slice(),
            &mut relay,
            &agent,
            &AtomicBool::new(false),
        )
        .unwrap();
        let replies: Vec<Value> = String::from_utf8(agent.into_inner().unwrap())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 7);
        assert!(
            replies
                .iter()
                .all(|r| r["error"]["code"] == -32700 && r["id"].is_null())
        );
        // Only the readable ping, re-encoded from the value judged here.
        assert_eq!(
            String::from_utf8(relay).unwrap(),
            "{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"ping\"}\n"
        );
    }
    #[test]
    fn forwarded_lines_keep_line_separators_escaped() {
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"type_text\",\"arguments\":{\"text\":\"a\\u2028b\\u2029c\"}}}\n\
            {\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"params\":{\"name\":\"run_workflow\",\"arguments\":{}}}\n";
        let mut relay = Vec::new();
        let agent = std::sync::Mutex::new(Vec::new());
        filter(
            input.as_bytes(),
            &mut relay,
            &agent,
            &AtomicBool::new(false),
        )
        .unwrap();
        let sent = String::from_utf8(relay).unwrap();
        assert!(!sent.contains('\u{2028}') && !sent.contains('\u{2029}'));
        assert_eq!(sent.lines().count(), 1);
        let msg: Value = serde_json::from_str(&sent).unwrap();
        assert_eq!(msg["params"]["arguments"]["text"], "a\u{2028}b\u{2029}c");
        // A refused notification is dropped without an answer.
        assert!(agent.into_inner().unwrap().is_empty());
    }
    #[test]
    fn discovery_leaves_out_refused_workflows() {
        let list = json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"get_status"},{"name":"run_workflow"},{"name":"browser_run"},{"name":"hand_off"}]}});
        let other = json!({"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"{\"tools\":[{\"name\":\"run_workflow\"}]}"}]}});
        let input = format!("{list}\n{other}\n");
        let out = std::sync::Mutex::new(Vec::new());
        relay_lines(input.as_bytes(), &out, &AtomicBool::new(false)).unwrap();
        let out = String::from_utf8(out.into_inner().unwrap()).unwrap();
        let mut lines = out.lines();
        let shown: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(
            shown["result"]["tools"],
            json!([{"name":"get_status"},{"name":"hand_off"}])
        );
        assert_eq!(lines.next().unwrap(), other.to_string());
    }
    #[test]
    fn a_workflow_runs_only_while_relay_shows_the_handoff_limit() {
        let limited = AtomicBool::new(false);
        // Whether the workflow stays listed and then reaches Relay.
        let after = |tools: Value| {
            let list = format!("{}\n", json!({"id":1,"result":{"tools":tools}}));
            let out = std::sync::Mutex::new(Vec::new());
            relay_lines(list.as_bytes(), &out, &limited).unwrap();
            let shown = String::from_utf8(out.into_inner().unwrap()).unwrap();
            let call = "{\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"run_workflow\",\"arguments\":{}}}\n";
            let (mut relay, agent) = (Vec::new(), std::sync::Mutex::new(Vec::new()));
            filter(call.as_bytes(), &mut relay, &agent, &limited).unwrap();
            assert_ne!(relay.is_empty(), agent.into_inner().unwrap().is_empty());
            assert_eq!(shown.contains("run_workflow"), !relay.is_empty());
            !relay.is_empty()
        };
        let run = |handoffs: Value| json!({"name":"run_workflow","_meta":{HANDOFFS_META:handoffs}});
        assert!(after(json!([run(json!(["authentication", "question"]))])));
        assert!(after(json!([run(json!([]))])));
        // An older Relay, a wider limit, an unreadable one, or no workflow at all.
        assert!(!after(json!([{"name":"run_workflow"}])));
        for wide in [
            json!(["authentication", "question", "verification"]),
            json!(["authentication,question"]),
            json!([1]),
            json!("question"),
            json!(null),
        ] {
            assert!(after(json!([run(json!(["question"]))])));
            assert!(!after(json!([run(wide.clone())])), "{wide}");
        }
        assert!(!after(json!([run(json!([])), {"name":"browser_run"}])));
        assert!(!after(json!([])));
        // A limit a page or script prints in a result is not Relay's list.
        let page = json!({"id":3,"result":{"content":[{"type":"text","text":json!({"tools":[run(json!([]))]}).to_string()}]}});
        let out = std::sync::Mutex::new(Vec::new());
        relay_lines(format!("{page}\n").as_bytes(), &out, &limited).unwrap();
        assert!(!limited.load(Ordering::SeqCst));
    }
    #[test]
    fn watch_reads_status_by_new_then_old_name() {
        for (replies, asked) in [
            (
                vec![
                    json!({"id":2,"result":{"content":[{"text":"{\"mode\":\"paused\",\"purpose\":\"question\"}"}]}}),
                ],
                vec!["get_status"],
            ),
            (
                vec![
                    json!({"id":2,"result":{"isError":true,"content":[{"text":"Invalid tool or arguments"}]}}),
                    json!({"id":3,"result":{"content":[{"text":"{\"mode\":\"paused\",\"purpose\":\"question\"}"}]}}),
                ],
                vec!["get_status", "browser_status"],
            ),
        ] {
            let lines = std::iter::once(json!({"method":"notifications/events/active"}))
                .chain(replies)
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            let (mut sent, mut messages) = (Vec::new(), vec![]);
            assert!(watch(lines.as_bytes(), &mut sent, |s| messages.push(s.to_owned())).is_err());
            assert_eq!(messages, ["An answer is needed"]);
            let calls: Vec<String> = String::from_utf8(sent)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .filter(|m| m["method"] == "tools/call")
                .map(|m| m["params"]["name"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(calls, asked);
        }
        // Neither name: the watcher stops rather than watch blind.
        let lines = [
            json!({"method":"notifications/events/active"}),
            json!({"id":2,"result":{"isError":true}}),
            json!({"id":3,"result":{"isError":true}}),
        ]
        .map(|v| v.to_string())
        .join("\n");
        let err = watch(lines.as_bytes(), &mut Vec::new(), |_| {}).unwrap_err();
        assert!(err.to_string().contains("events unavailable"));
    }
    #[test]
    fn notify_once_per_pause_without_page_data() {
        let event = |data: Value| {
            json!({"method":"notifications/events/event","params":{"name":"browser.control","data":data}}).to_string()
        };
        let lines=[json!({"method":"notifications/events/active"}).to_string(),json!({"id":2,"result":{"content":[{"text":"{\"mode\":\"paused\",\"purpose\":\"question\"}"}]}}).to_string(),event(json!({"mode":"paused"})),event(json!({"mode":"agent"})),event(json!({"mode":"paused","purpose":"private"}))].join("\n");
        let mut messages = vec![];
        assert!(
            watch(lines.as_bytes(), &mut Vec::new(), |s| messages
                .push(s.to_owned()))
            .is_err()
        );
        assert_eq!(
            messages,
            ["An answer is needed", "Browser paused for review"]
        );
    }
}
