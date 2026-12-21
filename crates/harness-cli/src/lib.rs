//! Native CLI: compact JSON for piping; help and progress never contaminate MCP.
mod browser;
mod context;
mod daily;
mod development;
pub mod host;
mod onboarding;
mod presentation;
mod server;
use clap::{Parser, Subcommand, ValueEnum};
use job_harness_core::{Engine, HarnessError, contracts};
use serde_json::{Value, json};
use std::{
    fs,
    io::{IsTerminal, Read},
    path::PathBuf,
    time::Duration,
};

#[derive(Parser)]
#[command(version = job_harness_protocol::BUILD, about="A durable career workspace. Clear tools for any agent.", long_about=None)]
struct Cli {
    /// Private workspace selected by the host. Overrides env and host settings.
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Clone, Copy, ValueEnum)]
enum Profile {
    Focused,
    Full,
}
impl Profile {
    fn name(self) -> &'static str {
        match self {
            Self::Focused => "focused",
            Self::Full => "full",
        }
    }
}
#[derive(Subcommand)]
enum Command {
    /// Host, watch or connect an agent to a persistent Browser Relay session.
    Browser(browser::Browser),
    /// Create a searchable fictional workspace; refuses existing data and performs no external actions.
    Demo {
        #[arg(long)]
        workspace: PathBuf,
    },
    /// See the included toolkit and optional capabilities, requirements and next commands.
    Capabilities {
        #[arg(long)]
        json: bool,
    },
    /// Set up a private workspace and choose optional capabilities; never downloads them silently.
    Setup {
        /// Default: ~/Career/workspace.
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        capability: Vec<String>,
        /// Print the plan without creating a workspace or saving host settings.
        #[arg(long)]
        plan: bool,
        #[arg(long)]
        json: bool,
    },
    /// A small read-only human workspace view; --json returns its compact versioned envelope.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Check daily recruiting progress or record reviewed local updates; no applications or implicit mail actions.
    Daily {
        #[command(subcommand)]
        action: daily::DailyCommand,
    },
    /// Explicit supplied-file preservation; never imports career facts automatically.
    Source {
        #[command(subcommand)]
        action: presentation::SourceCommand,
    },
    /// Templates and selected cited documents, with no automatic CV promotion.
    Document {
        #[command(subcommand)]
        action: presentation::DocumentCommand,
    },
    /// Create an empty workspace outside the software checkout.
    Init,
    /// Rebuild derived pipeline files, or check their exact bytes without events.
    Pipeline {
        #[arg(long)]
        check: bool,
    },
    /// Select a default workspace in owner-only host settings, or a `jh serve` that
    /// `jh call` and `jh mcp` use instead of opening files (remote mode).
    Configure {
        #[arg(long, required_unless_present = "remote", conflicts_with = "remote")]
        workspace: Option<PathBuf>,
        /// A `jh serve` to send calls to: unix:PATH, its socket.
        #[arg(long)]
        remote: Option<String>,
    },
    /// Invoke one typed tool. JSON from stdin or --input; compact JSON to stdout.
    Call {
        tool: String,
        #[arg(long)]
        input: Option<PathBuf>,
    },
    /// Inspect the complete tool catalog or a single input/output schema.
    Schemas { tool: Option<String> },
    /// Inspect a workspace/workflow configuration schema.
    ConfigSchema {
        #[arg(value_parser=["ledger","workflows"])]
        kind: String,
    },
    /// Run local MCP over stdio. stdout belongs exclusively to the protocol.
    Mcp {
        #[arg(long, value_enum, default_value = "focused")]
        tool_profile: Profile,
        /// Restrict tools to coordination without submission boundaries or tracking corrections.
        #[arg(long)]
        deny_external_actions: bool,
        #[command(flatten)]
        filters: job_harness_protocol::mcp::Filters,
    },
    /// Print host launch configuration. Contains paths, never credentials.
    Connect {
        #[arg(value_parser=["mcp"])]
        target: String,
        /// Print a combined MCP config, including the active local Relay when preferred.
        #[arg(long)]
        servers: bool,
        #[arg(long, value_enum, default_value = "focused")]
        tool_profile: Profile,
    },
    /// Private transfer, index and search operations.
    Workspace {
        #[command(subcommand)]
        action: Workspace,
    },
    /// Validate, prepare or build an evidence-backed Typst CV.
    Cv {
        #[command(subcommand)]
        action: Cv,
    },
    /// Serve typed workspace JSON-RPC and live change events for remote GPUI clients (SSH/Tailscale).
    Serve {
        /// unix:PATH; the socket's file permissions decide who may call.
        #[arg(long)]
        bind: String,
        /// The owner's login (user name or uid): only it, on --owner-socket, may
        /// relay what the owner typed in chat or approve the `mail` tool's asks (send,
        /// answer an invitation, book).
        #[arg(long, requires = "owner_socket")]
        owner: Option<String>,
        #[arg(long, requires = "owner")]
        owner_socket: Option<PathBuf>,
    },
    /// Gmail and Calendar for `jh serve`'s `mail` tool, through Executor.
    Mail {
        #[command(subcommand)]
        action: MailCmd,
    },
    /// The owner login's SSH forced command: relay `pending`, `approve ID`, `discard ID`
    /// or `said SESSION BASE64` (from SSH_ORIGINAL_COMMAND, else the arguments) to `jh
    /// serve`'s owner socket.
    Presence {
        #[arg(long)]
        socket: PathBuf,
        words: Vec<String>,
    },
    /// Run a bounded local-tool loop with a local or remote compatible model.
    Agent {
        #[command(subcommand)]
        action: Agent,
    },
    /// Inspect and explicitly resolve a conflicting local journal.
    Recover {
        #[command(subcommand)]
        action: Recover,
    },
    /// Preserve supplied notes and review sourced proposals before accepting them.
    Notes {
        #[command(subcommand)]
        action: Notes,
    },
    /// Optional semantic retrieval, model context and supplied audio adapters.
    Context {
        #[command(subcommand)]
        action: context::ContextCommand,
    },
    /// Ephemeral, owner-only (0600), self-destructing secret handoff (never stored in workspace or chat).
    Secret {
        #[command(subcommand)]
        action: SecretCmd,
    },
    /// Back the workspace up to git: checkpoint SQLite, commit any change and push.
    Sync {
        /// First time only: an empty private git repository to back up to.
        #[arg(long)]
        remote: Option<String>,
        /// Continue here after using the workspace on another computer: take its
        /// newer copy (never overwrites changes made only here).
        #[arg(long)]
        pull: bool,
        /// When both copies changed: keep `this` one or the `backup`. The other is saved as a branch.
        #[arg(long, value_parser = ["this", "backup"])]
        keep: Option<String>,
    },
    /// Run this workspace on a Linux server as systemd user units (`jh serve` plus a 15-minute `jh sync`).
    Service {
        #[command(subcommand)]
        action: server::ServiceCommand,
    },
    /// Open the desktop app on a server, one window each: it keeps its own SSH connection there.
    Open {
        /// SSH destination, for example user@server. Default: reopen every recent server.
        #[arg(long)]
        ssh: Option<String>,
        #[arg(long)]
        identity: Option<PathBuf>,
        /// The server's `jh serve` socket (default: the one `jh service install` makes).
        #[arg(long)]
        socket: Option<String>,
        /// The server's `jh agent-host` socket for chat (default: the one
        /// `jh service install-agents` makes).
        #[arg(long)]
        agents_socket: Option<String>,
        /// The owner's login on the server (owner@server), through the app's own key:
        /// what you type there lets a send, invitation answer or booking you asked for
        /// run; anything else is shown as an ask that runs only when you approve it.
        #[arg(long)]
        owner: Option<String>,
    },
    /// Connect an ACP client over stdio to one configured agent on this host.
    Acp {
        /// Name registered with agent-host.
        #[arg(long)]
        agent: String,
        /// Default: $XDG_RUNTIME_DIR/job-harness-agents.sock.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Fixed agent directory on this machine (defaults to the host user's home).
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Trusted JSON array of stdio MCP servers on the agent machine.
        #[arg(long)]
        mcp_config: Option<PathBuf>,
    },
    /// Keep ACP agents (Agent Client Protocol on stdio) running for the desktop app's
    /// chat, on a Unix socket only this user can reach. Turns go on while no app is
    /// attached and are replayed when it comes back.
    AgentHost {
        /// Default: $XDG_RUNTIME_DIR/job-harness-agents.sock.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// NAME=COMMAND, e.g. `hermes=hermes acp` or `gemini=gemini --experimental-acp`;
        /// repeatable.
        #[arg(long = "agent", required = true)]
        agents: Vec<String>,
    },
}
#[derive(Subcommand)]
enum MailCmd {
    /// Run as the server's user: sign in to Executor in a browser (device code) and
    /// keep the credential in ~/.config/job-harness/mail.json, owner-only.
    Connect {
        /// The one mailbox the tool may use.
        #[arg(long)]
        account: String,
        /// Answer every action without calling anyone, to try the gate.
        #[arg(long)]
        dry_run: bool,
    },
}
#[derive(Subcommand)]
enum SecretCmd {
    /// Request a short-lived secret from the user (pops Desktop Secret Modal or terminal fulfill).
    Request {
        #[arg(long)]
        label: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        url: Option<String>,
        /// Field spec as `name:Label:secret` or `name:Label:text` (repeatable).
        #[arg(long = "field")]
        fields: Vec<String>,
        #[arg(long, default_value_t = 300)]
        ttl: u64,
        #[arg(long, default_value_t = 1)]
        max_uses: u32,
    },
    /// List active and recently resolved ephemeral secret requests (metadata only).
    List,
    /// Privately fulfill a pending secret request from the terminal (hidden input, zero history).
    Fulfill {
        id: String,
        #[arg(long)]
        ttl: Option<u64>,
    },
    /// Read one field once; automatically zero-overwrites and deletes on final use.
    Read { id: String, field: String },
    /// Return 0600 file paths for command-line `$(cat <file>)` delivery without echoing values.
    Paths { id: String },
    /// Immediately zero-overwrite and destroy a secret request.
    Revoke { id: String },
    /// Sweep and shred any expired secret payloads.
    Sweep,
}
#[derive(Subcommand)]
enum Notes {
    Import(Box<NotesImport>),
    List {
        #[arg(long, default_value = "0")]
        offset: usize,
        #[arg(long, default_value = "20")]
        limit: usize,
        #[arg(long)]
        include_archived: bool,
    },
    Review {
        note_id: String,
        #[arg(long)]
        proposal_id: Option<String>,
        #[arg(long)]
        include_original: bool,
    },
    Propose {
        #[arg(long)]
        input: PathBuf,
    },
    Accept {
        #[arg(long)]
        input: PathBuf,
    },
    Archive {
        #[arg(long)]
        input: PathBuf,
    },
}
#[derive(clap::Args)]
struct NotesImport {
    #[arg(long)]
    input: PathBuf,
    #[arg(long,value_parser=["personal_notes","transcript","provider_summary","generated_summary"],default_value="personal_notes")]
    kind: String,
    #[arg(long)]
    source_label: Option<String>,
    #[arg(long)]
    occurred_at: Option<String>,
    #[arg(long)]
    occurred_period: Option<String>,
    #[arg(long)]
    valid_from: Option<String>,
    #[arg(long)]
    valid_to: Option<String>,
    #[arg(long)]
    supersedes: Option<String>,
    #[arg(long)]
    source_group: Option<String>,
    #[arg(long)]
    source_uri: Option<String>,
    #[arg(long)]
    link_application: Vec<String>,
    #[arg(long)]
    link_project: Vec<String>,
    #[arg(long)]
    key: String,
}

#[derive(Subcommand)]
enum Recover {
    Inspect,
    Resolve {
        #[arg(long,value_parser=["journal","current"])]
        keep: String,
        #[arg(long)]
        expected_sha256: String,
        #[arg(long, required = true)]
        evidence: Vec<String>,
        #[arg(long)]
        key: String,
    },
}
#[derive(Subcommand)]
enum Agent {
    Run {
        /// OpenAI-compatible base URL (/v1) or full chat-completions endpoint.
        #[arg(long)]
        endpoint: String,
        #[arg(long)]
        model: String,
        /// Name of an injected environment variable. Never pass the key itself.
        #[arg(long)]
        api_key_env: Option<String>,
        #[arg(long)]
        prompt: String,
        #[arg(long, default_value = "8")]
        max_steps: usize,
        #[arg(long, default_value = "32")]
        max_tool_calls: usize,
        /// Opt in to local workspace mutations. No external actions are provided.
        #[arg(long)]
        allow_local_writes: bool,
        #[arg(long, default_value = "300")]
        timeout_seconds: u64,
    },
}
#[derive(Subcommand)]
enum Workspace {
    Export {
        #[arg(long)]
        output: PathBuf,
        #[arg(long,value_parser=["workspace","profile"],default_value="workspace")]
        kind: String,
        #[arg(long)]
        drop_history: bool,
    },
    Import {
        #[arg(long)]
        input: PathBuf,
    },
    /// Rebuild the disposable SQLite search view from canonical source records.
    Index,
    /// Search the disposable index, preserving canonical record references.
    Search {
        query: String,
        #[arg(long, default_value = "20")]
        limit: usize,
    },
    /// Read indexed counts and status.
    Overview,
    /// Descriptive recorded counts, with separate supplied discovery/ATS attribution.
    Outcomes,
}
#[derive(Subcommand)]
enum Cv {
    Validate {
        #[arg(long)]
        input: PathBuf,
    },
    Prepare {
        #[arg(long, default_value = "content/selection.json")]
        content: String,
        #[arg(long, default_value = "output/cv-preview.pdf")]
        output: String,
    },
    Build {
        #[arg(long, default_value = "content/selection.json")]
        content: String,
        #[arg(long, default_value = "output/cv-preview.pdf")]
        output: String,
    },
}

fn success(data: Value) -> Value {
    json!({"schema_version":2,"ok":true,"data":data,"error":null,"next":[]})
}
fn error(error: anyhow::Error) -> Value {
    let (code, message) = error.downcast_ref::<HarnessError>().map(|e|(e.code.as_str(),e.message.as_str()))
        .unwrap_or(("command_failed","Command failed. Check input, selected workspace and host configuration; preserve unfinished external work before retrying."));
    json!({"schema_version":2,"ok":false,"data":null,"error":{"code":code,"message":message,"retryable":false,
        "recovery":"Inspect the workspace and command help; never repeat an unresolved submission."},"next":[]})
}
fn input(path: Option<PathBuf>) -> anyhow::Result<Value> {
    let mut raw = Vec::new();
    if let Some(path) = path {
        if let Some(inline) = path.to_str().map(str::trim).filter(|s| s.starts_with('{')) {
            raw.extend_from_slice(inline.as_bytes());
        } else {
            fs::File::open(path)?
                .take(8 * 1024 * 1024 + 1)
                .read_to_end(&mut raw)?;
        }
    } else if !std::io::stdin().is_terminal() {
        std::io::stdin()
            .take(8 * 1024 * 1024 + 1)
            .read_to_end(&mut raw)?;
    }
    if raw.len() > 8 * 1024 * 1024 {
        return Err(HarnessError::new("invalid_arguments", "JSON input exceeds 8 MiB.").into());
    }
    let value = if raw.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&raw)
            .map_err(|_| HarnessError::new("invalid_arguments", "Input must be a JSON object."))?
    };
    if !value.is_object() {
        return Err(HarnessError::new("invalid_arguments", "Input must be a JSON object.").into());
    }
    Ok(value)
}

#[cfg(unix)]
fn agent_socket(socket: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    Ok(match socket {
        Some(socket) => socket,
        None => std::env::var_os("XDG_RUNTIME_DIR")
            .map(|dir| PathBuf::from(dir).join(server::AGENTS_SOCKET))
            .ok_or_else(|| anyhow::anyhow!("XDG_RUNTIME_DIR is not set; pass --socket"))?,
    })
}

async fn execute(cli: Cli) -> anyhow::Result<Option<Value>> {
    // Agent-facing tool calls go to the configured jh serve unless --root picks a ledger.
    let remote = match &cli.command {
        Command::Call { .. } | Command::Mcp { .. } if cli.root.is_none() => host::remote()?,
        _ => None,
    };
    if let Some(client) = remote {
        return match cli.command {
            Command::Call { tool, input: path } => {
                Ok(Some(client.call(&tool, &input(path)?).await))
            }
            Command::Mcp {
                tool_profile,
                deny_external_actions,
                filters,
            } => {
                job_harness_protocol::mcp::serve(
                    job_harness_protocol::mcp::Backend::Remote(client),
                    tool_profile.name(),
                    &Value::Object(contracts::specs().clone()),
                    deny_external_actions,
                    host::uploads_dir(),
                    filters,
                )
                .await?;
                Ok(None)
            }
            _ => unreachable!(),
        };
    }
    match cli.command {
        Command::Browser(browser) => {
            browser.run()?;
            return Ok(None);
        }
        Command::Demo { workspace } => return Ok(Some(success(onboarding::demo(&workspace)?))),
        Command::Capabilities { json } => {
            let data = onboarding::catalog();
            if json {
                return Ok(Some(success(data)));
            }
            emit(&onboarding::text(&data));
            return Ok(None);
        }
        Command::Setup {
            workspace,
            mut capability,
            plan,
            json,
        } => {
            if capability.is_empty() && !json && !plan && std::io::stdin().is_terminal() {
                capability = onboarding::prompt()?;
            }
            let workspace = workspace
                .or_else(host::development_workspace)
                .or_else(|| std::env::home_dir().map(|home| home.join("Career/workspace")))
                .ok_or_else(|| HarnessError::new("invalid_arguments", "Pass --workspace PATH."))?;
            let data = onboarding::setup(&workspace, &capability, plan)?;
            if json {
                return Ok(Some(success(data)));
            }
            emit(&onboarding::text(&data));
            return Ok(None);
        }
        Command::Document {
            action: presentation::DocumentCommand::Template { kind },
        } => {
            return Ok(Some(job_harness_core::presentation::document_template(
                &kind,
            )?));
        }
        Command::Schemas { tool } => {
            let data = match tool {
                Some(name) => contracts::specs().get(&name).cloned().ok_or_else(|| {
                    HarnessError::new(
                        "unknown_tool",
                        "Unknown tool; run job-harness schemas for the catalog.",
                    )
                })?,
                None => Value::Object(contracts::specs().clone()),
            };
            return Ok(Some(data));
        }
        Command::ConfigSchema { kind } => {
            return Ok(Some(if kind == "ledger" {
                contracts::ledger_schema().clone()
            } else {
                contracts::workflow_schema().clone()
            }));
        }
        Command::Configure { workspace, remote } => {
            return Ok(Some(success(match (workspace, remote) {
                (Some(workspace), _) => host::configure(&workspace)?,
                (None, Some(url)) => host::configure_remote(&url).await?,
                _ => unreachable!("clap requires a workspace or a remote"),
            })));
        }
        Command::Service { action } => {
            return Ok(Some(success(server::service(
                || host::resolve(cli.root),
                action,
            )?)));
        }
        Command::Open {
            ssh,
            identity,
            socket,
            agents_socket,
            owner,
        } => {
            return Ok(Some(success(server::open(
                ssh.as_deref(),
                identity.as_deref(),
                socket.as_deref(),
                agents_socket.as_deref(),
                owner.as_deref(),
            )?)));
        }
        Command::Mail {
            action: MailCmd::Connect { account, dry_run },
        } => {
            let connected = job_harness_protocol::mail::connect(&account, dry_run)
                .await
                .map_err(|err| HarnessError::new("mail_connect_failed", err.to_string()))?;
            return Ok(Some(success(connected)));
        }
        #[cfg(unix)]
        Command::Presence { socket, words } => {
            let words = std::env::var("SSH_ORIGINAL_COMMAND").unwrap_or_else(|_| words.join(" "));
            let reply = job_harness_protocol::owner::relay(&socket, &words)
                .map_err(|err| HarnessError::new("owner_refused", err.to_string()))?;
            if reply["ok"] != true {
                let error = &reply["error"];
                let code = error["code"].as_str().unwrap_or("owner_refused");
                let why = error["message"]
                    .as_str()
                    .or(error.as_str())
                    .unwrap_or("refused");
                return Err(HarnessError::new(code, why).into());
            }
            return Ok(Some(success(reply["data"].clone())));
        }
        #[cfg(not(unix))]
        Command::Presence { .. } => anyhow::bail!("jh presence needs Unix sockets"),
        #[cfg(unix)]
        Command::Acp {
            agent,
            socket,
            cwd,
            mcp_config,
        } => {
            job_harness_protocol::acp::serve(
                &agent_socket(socket)?,
                &agent,
                cwd.as_deref(),
                mcp_config.as_deref(),
            )
            .await?;
            return Ok(None);
        }
        #[cfg(not(unix))]
        Command::Acp { .. } => anyhow::bail!("jh acp needs Unix sockets"),
        #[cfg(unix)]
        Command::AgentHost { socket, agents } => {
            let agents = job_harness_protocol::agent_host::parse_agents(&agents)?;
            let socket = agent_socket(socket)?;
            job_harness_protocol::agent_host::run(&socket, agents).await?;
            // A new build was installed: the service manager starts it.
            std::process::exit(job_harness_protocol::agent_host::SWITCH_EXIT);
        }
        #[cfg(not(unix))]
        Command::AgentHost { .. } => anyhow::bail!("jh agent-host needs Unix sockets"),
        Command::Context { action }
            if matches!(
                &action,
                context::ContextCommand::Models
                    | context::ContextCommand::Transcribe { .. }
                    | context::ContextCommand::Triage { .. }
            ) =>
        {
            return Ok(Some(success(
                context::execute(std::path::Path::new("."), action).await?,
            )));
        }
        Command::Cv {
            action: Cv::Validate { input: path },
        } => {
            let data: Value = serde_json::from_slice(&fs::read(path)?)?;
            return Ok(Some(success(job_harness_core::cv::validate(&data)?)));
        }
        _ => {}
    }
    let root = host::resolve(cli.root)?;
    let data = match cli.command {
        Command::Capabilities { .. } | Command::Setup { .. } | Command::Demo { .. } => {
            unreachable!()
        }
        Command::Status { json } => {
            let snapshot = job_harness_core::presentation::status_snapshot(&root)?;
            if json || snapshot["ok"] != true {
                return Ok(Some(snapshot));
            }
            emit(&job_harness_core::presentation::status_text(&snapshot)?);
            return Ok(None);
        }
        Command::Source { action } => presentation::source(&root, action)?,
        Command::Daily { action } => return Ok(Some(daily::execute(&root, action)?)),
        Command::Document { action } => presentation::document(&root, action)?,
        Command::Init => job_harness_core::workspace::initialize(&root)?,
        Command::Pipeline { check } => {
            let root = root.canonicalize()?;
            let _guard = job_harness_core::storage::WorkspaceLock::acquire(&root, !check)?;
            if check {
                let pipeline = job_harness_core::pipeline::build(&root)?;
                let stale = fs::read(root.join("applications/pipeline.md"))
                    .ok()
                    .as_deref()
                    != Some(pipeline.markdown.as_bytes())
                    || fs::read(root.join("applications/pipeline.json"))
                        .ok()
                        .as_deref()
                        != Some(
                            job_harness_core::pipeline::json_bytes(&pipeline.records)?.as_slice(),
                        );
                if stale {
                    return Ok(Some(
                        json!({"schema_version":2,"ok":false,"data":{"stale":true,"records":pipeline.records.len()},"error":{"code":"stale_view","message":"Derived pipeline files are stale.","retryable":false,"recovery":"Run job-harness pipeline to rebuild the views; canonical records are preserved."},"next":[]}),
                    ));
                }
                json!({"stale":false,"records":pipeline.records.len()})
            } else {
                job_harness_core::pipeline::write(&root)?
            }
        }
        Command::Call { tool, input: path } => {
            return Ok(Some(Engine::open(&root)?.call(&tool, &input(path)?)));
        }
        Command::Mcp {
            tool_profile,
            deny_external_actions,
            filters,
        } => {
            job_harness_protocol::mcp::serve(
                job_harness_protocol::mcp::Backend::Local(std::sync::Arc::new(Engine::open(
                    &root,
                )?)),
                tool_profile.name(),
                &Value::Object(contracts::specs().clone()),
                deny_external_actions,
                host::uploads_dir(),
                filters,
            )
            .await?;
            return Ok(None);
        }
        Command::Connect {
            target: _,
            servers,
            tool_profile,
        } => {
            let root = root.canonicalize()?;
            Engine::open(&root)?;
            let executable = std::env::current_exe()?;
            let ledger =
                job_harness_protocol::mcp_connection(&executable, &root, tool_profile.name());
            if servers {
                let settings = job_harness_core::workspace::settings(&root)?;
                browser::servers(
                    ledger,
                    settings["preferred_browser"].as_str(),
                    browser::available(),
                )
            } else {
                ledger
            }
        }
        Command::Workspace { action } => match action {
            Workspace::Export {
                output,
                kind,
                drop_history,
            } => job_harness_core::bundle::export_bundle_with_options(
                &root,
                &output,
                &kind,
                drop_history,
            )?,
            Workspace::Import { input } => job_harness_core::bundle::import_bundle(&root, &input)?,
            Workspace::Index => job_harness_core::index::refresh(&root)?,
            Workspace::Search { query, limit } => {
                job_harness_core::index::search(&root, &query, limit)?
            }
            Workspace::Overview => job_harness_core::index::overview(&root)?,
            Workspace::Outcomes => job_harness_core::presentation::outcomes(&root)?,
        },
        Command::Cv { action } => match action {
            Cv::Prepare { content, output } => {
                job_harness_core::cv::prepare(&root, &content, &output)?
            }
            Cv::Build { content, output } => job_harness_core::cv::build(&root, &content, &output)?,
            Cv::Validate { .. } => unreachable!(),
        },
        Command::Serve {
            bind,
            owner,
            owner_socket,
        } => {
            let owner = owner
                .zip(owner_socket)
                .map(|(user, socket)| job_harness_protocol::remote::Owner { user, socket });
            job_harness_protocol::remote::serve(&root, &bind, owner).await?;
            return Ok(None);
        }
        Command::Agent {
            action:
                Agent::Run {
                    endpoint,
                    model,
                    api_key_env,
                    prompt,
                    max_steps,
                    max_tool_calls,
                    allow_local_writes,
                    timeout_seconds,
                },
        } => {
            job_harness_protocol::provider::run(
                &root,
                job_harness_protocol::provider::Options {
                    endpoint,
                    model,
                    api_key_env,
                    prompt,
                    max_steps,
                    max_tool_calls,
                    allow_local_writes,
                    timeout: Duration::from_secs(timeout_seconds),
                },
            )
            .await?
        }
        Command::Recover { action } => match action {
            Recover::Inspect => Engine::open(&root)?.pending_transaction()?,
            Recover::Resolve {
                keep,
                expected_sha256,
                evidence,
                key,
            } => Engine::open(&root)?.resolve_pending(&keep, &evidence, &key, &expected_sha256)?,
        },
        Command::Notes { action } => {
            let (tool, args) = match action {
                Notes::Import(options) => {
                    let NotesImport {
                        input: path,
                        kind,
                        source_label,
                        occurred_at,
                        occurred_period,
                        valid_from,
                        valid_to,
                        supersedes,
                        source_group,
                        source_uri,
                        link_application,
                        link_project,
                        key,
                    } = *options;
                    let mut bytes = Vec::new();
                    fs::File::open(path)?
                        .take(1024 * 1024 + 1)
                        .read_to_end(&mut bytes)?;
                    if bytes.len() > 1024 * 1024 {
                        return Err(HarnessError::new(
                            "invalid_arguments",
                            "Supplied notes exceed 1 MiB.",
                        )
                        .into());
                    }
                    let text=String::from_utf8(bytes).map_err(|_|HarnessError::new("invalid_arguments","Supply UTF-8 text; transcribe an audio file through the optional context adapter first."))?;
                    let mut args = json!({"text":text,"source_kind":kind,"idempotency_key":key,"links":link_application.into_iter().map(|path|json!({"kind":"application","path":path})).chain(link_project.into_iter().map(|path|json!({"kind":"project","path":path}))).collect::<Vec<_>>()});
                    if let Some(label) = source_label {
                        args["source_label"] = json!(label);
                    }
                    if let Some(value) = occurred_at {
                        args["occurred_at"] = json!(value);
                    }
                    for (field, value) in [
                        ("occurred_period", occurred_period),
                        ("valid_from", valid_from),
                        ("valid_to", valid_to),
                        ("supersedes", supersedes),
                        ("source_group", source_group),
                    ] {
                        if let Some(value) = value {
                            args[field] = json!(value);
                        }
                    }
                    if let Some(value) = source_uri {
                        args["source_uri"] = json!(value);
                    }
                    ("intake_note", args)
                }
                Notes::List {
                    offset,
                    limit,
                    include_archived,
                } => (
                    "list_notes",
                    json!({"offset":offset,"limit":limit,"include_archived":include_archived}),
                ),
                Notes::Review {
                    note_id,
                    proposal_id,
                    include_original,
                } => {
                    let mut args = json!({"note_id":note_id,"include_original":include_original});
                    if let Some(id) = proposal_id {
                        args["proposal_id"] = json!(id);
                    }
                    ("review_note", args)
                }
                Notes::Propose { input: path } => ("propose_note", input(Some(path))?),
                Notes::Accept { input: path } => ("accept_note", input(Some(path))?),
                Notes::Archive { input: path } => ("archive_note", input(Some(path))?),
            };
            return Ok(Some(Engine::open(&root)?.call(tool, &args)));
        }
        Command::Context { action } => context::execute(&root, action).await?,
        Command::Secret { action } => handle_secret_cmd(action)?,
        Command::Sync { remote, pull, keep } => {
            server::sync(&root, remote.as_deref(), pull, keep.as_deref())?
        }
        Command::Browser(_)
        | Command::Schemas { .. }
        | Command::ConfigSchema { .. }
        | Command::Configure { .. }
        | Command::Open { .. }
        | Command::Mail { .. }
        | Command::Presence { .. }
        | Command::Acp { .. }
        | Command::AgentHost { .. }
        | Command::Service { .. } => {
            unreachable!()
        }
    };
    Ok(Some(success(data)))
}

fn handle_secret_cmd(action: SecretCmd) -> anyhow::Result<Value> {
    use job_harness_core::secrets::{self, SecretFieldSpec};
    use std::collections::BTreeMap;
    match action {
        SecretCmd::Request {
            label,
            reason,
            url,
            fields,
            ttl,
            max_uses,
        } => {
            let parsed_fields: Vec<SecretFieldSpec> = fields
                .into_iter()
                .map(|raw| {
                    let parts: Vec<&str> = raw.split(':').collect();
                    let name = parts.first().copied().unwrap_or("value").trim().to_owned();
                    let flabel = parts
                        .get(1)
                        .copied()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&name)
                        .to_owned();
                    let is_secret = parts
                        .get(2)
                        .map(|s| !s.eq_ignore_ascii_case("text"))
                        .unwrap_or(true);
                    SecretFieldSpec {
                        name,
                        label: flabel,
                        placeholder: None,
                        secret: is_secret,
                    }
                })
                .collect();
            let req = secrets::create_request(label, reason, url, parsed_fields, ttl, max_uses)?;
            Ok(json!({
                "request": req,
                "fulfill_command": format!("jh secret fulfill {}", req.id),
                "note": "Desktop GUI auto-opens a focused Secret Modal if running; otherwise run fulfill_command in your terminal."
            }))
        }
        SecretCmd::List => {
            let items = secrets::sweep_expired()?;
            Ok(json!({ "requests": items }))
        }
        SecretCmd::Fulfill { id, ttl } => {
            let req = secrets::load_request(&id)?;
            let mut values = BTreeMap::new();
            for field in &req.fields {
                eprint!(
                    "{}{}: ",
                    field.label,
                    if field.secret { " (hidden)" } else { "" }
                );
                let val = read_secret_line(field.secret)?;
                if field.secret {
                    eprintln!();
                }
                values.insert(field.name.clone(), val);
            }
            let updated = secrets::fulfill_request(&id, &values, ttl)?;
            Ok(json!({
                "request": updated,
                "note": "Secret armed (0600 temp storage, auto-shreds after use or expiry)."
            }))
        }
        SecretCmd::Read { id, field } => {
            let (value, req) = secrets::consume_field(&id, &field)?;
            Ok(json!({
                "value": value,
                "status": req.status,
                "uses_remaining": req.uses_remaining,
            }))
        }
        SecretCmd::Paths { id } => {
            let paths = secrets::deliver_file_paths(&id)?;
            Ok(json!({
                "id": id,
                "files": paths,
                "note": "Read directly inside commands via $(cat <path>); run `jh secret revoke <id>` immediately after."
            }))
        }
        SecretCmd::Revoke { id } => {
            let req = secrets::revoke_request(&id)?;
            Ok(json!({ "request": req, "destroyed": true }))
        }
        SecretCmd::Sweep => {
            let items = secrets::sweep_expired()?;
            Ok(json!({ "remaining": items.len() }))
        }
    }
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn read_secret_line(hidden: bool) -> anyhow::Result<String> {
    let mut line = String::new();
    #[cfg(not(unix))]
    let _ = hidden;
    #[cfg(unix)]
    let toggled = if hidden && std::io::stdin().is_terminal() {
        std::process::Command::new("stty")
            .arg("-echo")
            .status()
            .is_ok()
    } else {
        false
    };
    let read_res = std::io::stdin().read_line(&mut line);
    #[cfg(unix)]
    if toggled {
        let _ = std::process::Command::new("stty").arg("echo").status();
    }
    read_res?;
    Ok(line.trim_end_matches(&['\r', '\n'][..]).to_owned())
}

/// Writes to stdout. A reader that has gone (`jh status --json | head -c 0`) is not an error.
fn emit(text: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(err) if err.kind() != std::io::ErrorKind::BrokenPipe => {
            eprintln!("job-harness: cannot write output: {err}");
            std::process::exit(1);
        }
        _ => {}
    }
}

pub async fn run() {
    let cli = Cli::parse();
    let protocol = matches!(&cli.command, Command::Mcp { .. } | Command::Acp { .. })
        || matches!(&cli.command,Command::Browser(b) if b.protocol());
    let result = match execute(cli).await {
        Ok(None) => return,
        Ok(Some(value)) => value,
        Err(err) => error(err),
    };
    if protocol {
        eprintln!("{result}");
    } else {
        emit(&format!("{result}\n"));
    }
    if result.get("ok") == Some(&Value::Bool(false)) {
        std::process::exit(1);
    }
}
