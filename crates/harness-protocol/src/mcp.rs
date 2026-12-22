//! Official Rust MCP SDK over local stdio, with compact version 2 envelopes.
use crate::{FOCUSED_TOOLS, deferred, remote::Client};
use harness_core::Engine;
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

mod catalog;
mod fit;
use catalog::Scope;
pub use catalog::{Filters, project, public_name};
use harness_core::{contracts, engine::resolve_refs};

/// Where tool calls run: this process's ledger, or a `jh serve` (remote mode).
#[derive(Clone)]
pub enum Backend {
    Local(Arc<Engine>),
    Remote(Client),
}

#[derive(Clone)]
pub struct McpServer {
    backend: Backend,
    profile: Arc<str>,
    specs: Arc<Value>,
    view: Arc<RwLock<Arc<View>>>,
    /// The advertised tools changed and the client has not been told yet.
    relist: Arc<AtomicBool>,
    uploads: Option<PathBuf>,
}

/// What the session offers under the workspace permissions last read.
struct View {
    tools: Vec<Tool>,
    catalog: serde_json::Map<String, Value>,
    scope: Scope,
}

impl View {
    fn new(scope: Scope, profile: &str, specs: &Value) -> anyhow::Result<Self> {
        let filters = &scope.filters;
        let mut catalog = scope.project(specs)?;
        if profile == "focused" && filters.toolsets.is_none() {
            let inspect = catalog.contains_key("inspect_tools");
            let reads = inspect && catalog.contains_key("query_batch");
            let writes = inspect && catalog.contains_key("execute_batch");
            catalog.retain(|name, spec| {
                FOCUSED_TOOLS.contains(&name.as_str())
                    || if spec["annotations"]["readOnlyHint"] == true {
                        reads
                    } else {
                        writes
                    }
            });
        }
        let tools = catalog
            .iter()
            .filter(|(name, _)| {
                profile == "full"
                    || filters.toolsets.is_some()
                    || FOCUSED_TOOLS.contains(&name.as_str())
            })
            .map(|(_, spec)| serde_json::from_value(spec.clone()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            tools,
            catalog,
            scope,
        })
    }
}

impl McpServer {
    pub fn new(root: &Path, profile: &str, specs: &Value) -> anyhow::Result<Self> {
        Self::with_policy(root, profile, specs, false)
    }
    pub fn with_policy(
        root: &Path,
        profile: &str,
        specs: &Value,
        coordination_only: bool,
    ) -> anyhow::Result<Self> {
        Self::with_filters(root, profile, specs, coordination_only, Filters::default())
    }
    pub fn with_filters(
        root: &Path,
        profile: &str,
        specs: &Value,
        coordination_only: bool,
        filters: Filters,
    ) -> anyhow::Result<Self> {
        let engine = Engine::open(root)?;
        let boot = engine.call("bootstrap", &json!({}));
        let backend = Backend::Local(Arc::new(engine));
        Self::configured(
            backend,
            profile,
            specs,
            coordination_only,
            &boot,
            filters.parse()?,
        )
    }
    pub fn with_backend(
        backend: Backend,
        profile: &str,
        specs: &Value,
        coordination_only: bool,
    ) -> anyhow::Result<Self> {
        let boot = match &backend {
            Backend::Local(engine) => engine.call("bootstrap", &json!({})),
            Backend::Remote(_) => Value::Null,
        };
        Self::configured(
            backend,
            profile,
            specs,
            coordination_only,
            &boot,
            Filters::default(),
        )
    }
    fn configured(
        backend: Backend,
        profile: &str,
        specs: &Value,
        coordination_only: bool,
        boot: &Value,
        filters: Filters,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(matches!(profile, "focused" | "full"), "Invalid profile");
        let scope = Scope {
            permissions: catalog::permissions(boot),
            restricted: coordination_only,
            filters,
        };
        Ok(Self {
            backend,
            profile: profile.into(),
            specs: Arc::new(specs.clone()),
            view: Arc::new(RwLock::new(Arc::new(View::new(scope, profile, specs)?))),
            relist: Arc::default(),
            uploads: None,
        })
    }
    /// The jobs browser's upload folder on this host. Each prepared packet's frozen CV is
    /// copied there so the browser uploads exactly those bytes.
    pub fn with_uploads(mut self, dir: Option<PathBuf>) -> Self {
        self.uploads = dir.filter(|dir| dir.is_dir());
        self
    }
    fn backend(&self, name: &str, arguments: &Value) -> Value {
        let out = match &self.backend {
            Backend::Local(engine) => engine.call(name, arguments),
            // Callers run this on a blocking thread inside the runtime.
            Backend::Remote(client) => {
                tokio::runtime::Handle::current().block_on(client.call(name, arguments))
            }
        };
        if name == "bootstrap" {
            self.adopt(&out);
        }
        out
    }
    fn view(&self) -> Arc<View> {
        self.view
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    /// Follow the permissions in a workspace read, so a changed setting needs no restart.
    fn adopt(&self, boot: &Value) {
        let permissions = catalog::permissions(boot);
        let mut view = self.view.write().unwrap_or_else(PoisonError::into_inner);
        if permissions.is_null() || permissions == view.scope.permissions {
            return;
        }
        let mut scope = view.scope.clone();
        scope.permissions = permissions;
        if let Ok(next) = View::new(scope, &self.profile, &self.specs) {
            let names = |view: &View| {
                view.tools
                    .iter()
                    .map(|t| t.name.clone())
                    .collect::<Vec<_>>()
            };
            if names(&view) != names(&next) {
                self.relist.store(true, Ordering::Relaxed);
            }
            *view = Arc::new(next);
        }
    }
    /// Read the workspace again before refusing a tool its permissions switched off.
    /// Returns the read's own error, because the setting is then unknown.
    fn recheck(&self, name: &str) -> Option<Value> {
        let scope = &self.view().scope;
        if scope.restricted || scope.filtered(name).is_some() || !scope.unpermitted(name) {
            return None;
        }
        let mut boot = self.backend("bootstrap", &json!({}));
        self.clean(&mut boot);
        (boot["ok"] != true).then_some(boot)
    }

    fn advertised(&self, name: &str) -> bool {
        self.view().tools.iter().any(|t| t.name == name)
    }
    fn inspect(&self, args: &Value) -> Value {
        let schemas = args["include_schemas"] == true;
        for name in args["names"].as_array().into_iter().flatten() {
            if let Some(failed) = self.recheck(public_name(name.as_str().unwrap_or_default())) {
                return failed;
            }
        }
        let view = self.view();
        let mut rows = vec![];
        let names: Vec<_> = match args["names"].as_array() {
            Some(names) => names.iter().filter_map(Value::as_str).collect(),
            None if schemas => return invalid("Specify names for schemas"),
            None => view.catalog.keys().map(String::as_str).collect(),
        };
        for name in names {
            let name = public_name(name);
            let Some(spec) = view.catalog.get(name) else {
                return self.unavailable(name);
            };
            let read = spec["annotations"]["readOnlyHint"] == true;
            let mut row = json!({"name":name,"description":spec["description"],"read_only":read});
            if !self.advertised(name) {
                row["via"] = json!(if read { "query_batch" } else { "execute_batch" });
            }
            if schemas {
                row["inputSchema"] = spec["inputSchema"].clone();
            }
            rows.push(row);
        }
        json!({"schema_version":2,"ok":true,"data":{"tools":rows},"error":null,"next":[]})
    }
    pub fn invoke(&self, name: &str, arguments: &Value) -> Value {
        let name = public_name(name);
        let mut children = vec![];
        let out = self.dispatch(name, arguments, &mut children);
        if out.to_string().len() <= fit::LIMIT {
            return out;
        }
        let results = out["data"]["results"].clone();
        let reread = |step: Option<usize>, limit: u64| {
            let mut args = match step {
                None => arguments.clone(),
                Some(i) => {
                    let done = results.as_array()?.iter().map(|row| {
                        let id = row["id"].as_str().unwrap_or_default();
                        (id.to_owned(), row["result"].clone())
                    });
                    resolve_refs(&arguments["steps"][i]["arguments"], &done.collect()).ok()?
                }
            };
            args["limit"] = json!(limit);
            Some(self.inbox(&args))
        };
        fit::bounded(name, &children, out, &reread)
    }
    /// Say why a tool is missing, so the agent asks for the right change.
    fn unavailable(&self, name: &str) -> Value {
        let scope = &self.view().scope;
        if scope.restricted
            && !crate::coordination_call(&catalog::engine_args(name, &mut json!({})), &json!({}))
        {
            return crate::denied();
        }
        let Some(reason) = scope.excluded(name) else {
            let known = catalog::known(name);
            return refusal(
                if known { "tool_denied" } else { "unknown_tool" },
                if known {
                    "The connected Job Harness server or this session's batches cannot run this tool."
                } else {
                    "Choose a listed tool."
                },
                "Call inspect_tools for the operations this session can run.",
            );
        };
        refusal("tool_denied", &reason.0, reason.1)
    }
    /// Name the step, tool and field, and offer that tool's schema.
    fn bad_step(&self, step: &Value, tool: &str, message: &str) -> Value {
        let id = step["id"].as_str().unwrap_or_default();
        let mut out = invalid(&format!("Step {id} ({tool}): {message}"));
        if self.advertised("inspect_tools") {
            out["next"] = json!([{"tool":"inspect_tools","arguments":{"names":[tool],"include_schemas":true},"reason":"Correct this step, then send the whole batch again. No step has run."}]);
        }
        out
    }
    /// Read a smaller inbox page. The caller has already been allowed this read.
    fn inbox(&self, args: &Value) -> Value {
        let mut out = self.backend("daily_check", args);
        self.clean(&mut out);
        out
    }
    fn dispatch(&self, name: &str, arguments: &Value, children: &mut Vec<String>) -> Value {
        if let Some(failed) = self.recheck(name) {
            return failed;
        }
        let view = self.view();
        let Some(spec) = view.catalog.get(name) else {
            return self.unavailable(name);
        };
        if !self.advertised(name) {
            return deferred(name);
        }
        if view.scope.restricted && !crate::coordination_call(name, arguments) {
            return crate::denied();
        }
        if let Err(e) = contracts::validate(&spec["inputSchema"], arguments) {
            return invalid(&e.message);
        }
        if name == "inspect_tools" {
            return self.inspect(arguments);
        }
        let mut args = arguments.clone();
        if matches!(name, "query_batch" | "execute_batch") {
            let mut seen = vec![];
            for step in args["steps"].as_array_mut().unwrap() {
                let child = public_name(step["tool"].as_str().unwrap()).to_owned();
                if let Some(failed) = self.recheck(&child) {
                    return failed;
                }
                let view = self.view();
                let Some(child_spec) = view.catalog.get(&child) else {
                    let mut out = self.unavailable(&child);
                    let id = step["id"].as_str().unwrap_or_default();
                    let reason = out["error"]["message"].as_str().unwrap_or_default();
                    let reason: String = reason.chars().take(400).collect();
                    out["error"]["message"] = json!(format!("Step {id} ({child}): {reason}"));
                    return out;
                };
                if !catalog::batchable(&child) {
                    return self.bad_step(step, &child, "call this tool directly, not in a batch");
                }
                let read = child_spec["annotations"]["readOnlyHint"] == true;
                if read != (name == "query_batch") {
                    return self.bad_step(
                        step,
                        &child,
                        if read {
                            "this is a read; send it in query_batch"
                        } else {
                            "this is a write; send it in execute_batch"
                        },
                    );
                }
                if let Err(message) = valid_step(
                    &child_spec["inputSchema"],
                    &step["arguments"],
                    "arguments",
                    false,
                ) {
                    return self.bad_step(step, &child, &message);
                }
                if let Some(missing) = unknown_ref(&step["arguments"], &seen) {
                    return self.bad_step(
                        step,
                        &child,
                        &format!(
                            "$ref {missing} must name an earlier step's result field, as step.data.field"
                        ),
                    );
                }
                seen.push(step["id"].as_str().unwrap_or_default().to_owned());
                if let Some(key) = catalog::page_arg(&child)
                    && step["arguments"].get(key).is_some()
                {
                    return self.bad_step(
                        step,
                        &child,
                        &format!("call this tool directly to use {key}"),
                    );
                }
                children.push(child.clone());
                step["tool"] = json!(catalog::engine_args(&child, &mut step["arguments"]));
            }
        }
        let offset = catalog::page_arg(name)
            .and_then(|key| args.as_object_mut().unwrap().remove(key))
            .and_then(|v| v.as_u64());
        let engine_name = catalog::engine_args(name, &mut args);
        let mut envelope = self.backend(&engine_name, &args);
        if let (Some(dir), "prepare_application", true) =
            (&self.uploads, name, envelope["ok"] == true)
        {
            let cv = envelope["data"]["packet"]["cv"].clone();
            let read = self.backend("read_artifact", &json!({"path":cv["path"]}));
            match stage_upload(dir, &cv, &read["data"]) {
                Ok(file) => envelope["data"]["upload_file"] = json!(file),
                Err(e) => eprintln!("job-harness: CV not staged for upload: {e}"),
            }
        }
        if name == "get_run" {
            if let Some(offset) = offset {
                fit::page_checkpoint(&mut envelope, offset, 20_000);
            }
        } else {
            fit::page(name, &mut envelope, offset.unwrap_or(0), 28_000);
        }
        if !children.is_empty()
            && let Some(rows) = envelope
                .get_mut("data")
                .and_then(|d| d.get_mut("results"))
                .and_then(Value::as_array_mut)
        {
            for (row, child) in rows.iter_mut().zip(children.iter()) {
                if child == "get_workspace" {
                    self.adopt(&row["result"]);
                }
                row["tool"] = json!(child);
            }
        }
        self.clean(&mut envelope);
        envelope
    }
    fn clean(&self, out: &mut Value) {
        if let Some(data) = out.get_mut("data").and_then(Value::as_object_mut) {
            data.remove("cli_fallback");
            data.remove("ledger");
            data.retain(|_, v| !v.is_null());
            if let Some(rows) = data.get_mut("results").and_then(Value::as_array_mut) {
                for row in rows {
                    if row.get("result").is_some() {
                        self.clean(&mut row["result"]);
                    }
                }
            }
        }
        if let Some(next) = out.get_mut("next").and_then(Value::as_array_mut) {
            next.retain_mut(|hint| {
                let Some(tool) = hint["tool"].as_str() else {
                    return false;
                };
                let name = public_name(tool).to_owned();
                if !self.advertised(&name) || name.ends_with("_batch") || name == "inspect_tools" {
                    return false;
                }
                hint["tool"] = json!(name);
                true
            });
        }
    }
}
fn refusal(code: &str, message: &str, recovery: &str) -> Value {
    json!({"schema_version":2,"ok":false,"data":null,"error":{"code":code,"message":message,"retryable":false,"recovery":recovery},"next":[]})
}
fn invalid(message: &str) -> Value {
    // Messages can echo argument names of any length.
    let message: String = message.chars().take(400).collect();
    json!({"schema_version":2,"ok":false,"data":null,"error":{"code":"invalid_arguments","message":message,"retryable":false},"next":[]})
}
// Resolve references in the engine only. Never let a reference replace the entire argument map.
fn valid_step(schema: &Value, value: &Value, path: &str, allow_ref: bool) -> Result<(), String> {
    if allow_ref && value.get("$ref").is_some() {
        return if value["$ref"].is_string() && value.as_object().unwrap().len() == 1 {
            Ok(())
        } else {
            Err(format!(
                "{path}: use exactly {{\"$ref\":\"step.data.field\"}}"
            ))
        };
    }
    if !has_ref(value) {
        return contracts::validate(schema, value)
            .map_err(|e| e.message.replacen("arguments", path, 1));
    }
    if let Some(branches) = schema["anyOf"].as_array() {
        return if branches
            .iter()
            .any(|b| valid_step(b, value, path, allow_ref).is_ok())
        {
            Ok(())
        } else {
            Err(format!("{path}: no matching schema"))
        };
    }
    match value {
        Value::Object(map) if schema["type"] == "object" => {
            for key in schema["required"].as_array().into_iter().flatten() {
                let key = key.as_str().unwrap();
                if !map.contains_key(key) {
                    return Err(format!("{path}: missing {key}"));
                }
            }
            for (key, child) in map {
                match schema["properties"].get(key) {
                    Some(schema) => valid_step(schema, child, &format!("{path}.{key}"), true)?,
                    None if schema["additionalProperties"] == false => {
                        return Err(format!("{path}: unknown fields: {key}"));
                    }
                    None => {}
                }
            }
            Ok(())
        }
        Value::Array(items) if schema["type"] == "array" => {
            let count = items.len() as u64;
            if schema["minItems"].as_u64().is_some_and(|min| count < min)
                || schema["maxItems"].as_u64().is_some_and(|max| count > max)
            {
                return Err(format!("{path}: item count out of range"));
            }
            items
                .iter()
                .try_for_each(|item| valid_step(&schema["items"], item, path, true))
        }
        _ => Err(format!(
            "{path}: expected {}",
            schema["type"].as_str().unwrap_or("value")
        )),
    }
}

fn has_ref(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.contains_key("$ref") || map.values().any(has_ref),
        Value::Array(items) => items.iter().any(has_ref),
        _ => false,
    }
}

/// The first reference that is malformed or that no earlier step can satisfy.
fn unknown_ref(value: &Value, seen: &[String]) -> Option<String> {
    match value {
        Value::Object(map) => match map.get("$ref") {
            Some(reference) => {
                let mut parts = reference.as_str().unwrap_or_default().split('.');
                let step = parts.next().unwrap_or_default();
                let mut fields = parts.peekable();
                let valid = map.len() == 1
                    && seen.iter().any(|id| id == step)
                    && fields.peek().is_some()
                    && fields.all(|field| !field.is_empty());
                (!valid).then(|| reference.to_string())
            }
            None => map.values().find_map(|v| unknown_ref(v, seen)),
        },
        Value::Array(items) => items.iter().find_map(|v| unknown_ref(v, seen)),
        _ => None,
    }
}

/// Copy a frozen packet CV to `<uploads>/<sha256>/<its source file name>`: the employer
/// sees the usual name, and no two packets share a file. Returns the path relative to
/// `uploads`, for the browser's upload action.
pub fn stage_upload(uploads: &Path, cv: &Value, read: &Value) -> anyhow::Result<String> {
    use base64::Engine as _;
    let sha = cv["sha256"].as_str().unwrap_or_default();
    let name = Path::new(cv["original_path"].as_str().unwrap_or_default())
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.starts_with('.') && !n.contains('\\'))
        .ok_or_else(|| anyhow::anyhow!("the packet CV has no usable file name"))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(read["content_base64"].as_str().unwrap_or_default())?;
    anyhow::ensure!(
        sha.len() == 64 && read["sha256"] == sha && harness_core::domain::digest(&bytes) == sha,
        "the frozen CV bytes do not match the packet"
    );
    let folder = uploads.join(sha);
    std::fs::create_dir_all(&folder)?;
    let target = folder.join(name);
    if std::fs::read(&target).ok().as_deref() != Some(&bytes[..]) {
        let part = folder.join(format!(".{name}.part"));
        let mut file = std::fs::OpenOptions::new();
        file.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            file.mode(0o600);
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))?;
        }
        std::io::Write::write_all(&mut file.open(&part)?, &bytes)?;
        std::fs::rename(part, &target)?;
    }
    Ok(format!("{sha}/{name}"))
}

impl ServerHandler for McpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
            .with_server_info(Implementation::new(
                "job-harness",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions({
                let mut text = String::from("Use sourced facts. Credentials and external actions stay with the host. Never repeat an uncertain action.");
                for (name, hint) in [
                    ("get_workspace", "Start with get_workspace once."),
                    ("inspect_tools", "Use inspect_tools for available schemas."),
                    ("query_batch", "Group reads in query_batch."),
                    ("execute_batch", "Use execute_batch for ordered writes."),
                    ("begin_submission", "Call begin_submission once immediately before submitting."),
                ] {
                    if self.advertised(name) {
                        text.push(' ');
                        text.push_str(hint);
                    }
                }
                text
            })
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult {
            tools: self.view().tools.clone(),
            ..Default::default()
        })
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.view()
            .tools
            .iter()
            .find(|tool| tool.name == name)
            .cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request
            .arguments
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));
        let server = self.clone();
        let envelope =
            tokio::task::spawn_blocking(move || server.invoke(&request.name, &arguments))
                .await
                .map_err(|_| {
                    ErrorData::internal_error(
                        "Local tool task stopped; inspect unfinished work before retrying.",
                        None,
                    )
                })?;
        // A client that ignores this still gets the right answer when it calls the tool.
        if self.relist.swap(false, Ordering::Relaxed) {
            let _ = context.peer.notify_tool_list_changed().await;
        }
        Ok(if envelope["ok"] == true {
            CallToolResult::structured(envelope)
        } else {
            CallToolResult::structured_error(envelope)
        }
        .into())
    }
}

/// How long startup waits for a remote server before listing its tools unscoped.
const STARTUP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

pub async fn serve(
    backend: Backend,
    profile: &str,
    specs: &Value,
    coordination_only: bool,
    uploads: Option<PathBuf>,
    filters: Filters,
) -> anyhow::Result<()> {
    let filters = filters.parse()?;
    let mut available = specs.clone();
    let boot = match &backend {
        Backend::Local(engine) => engine.call("bootstrap", &json!({})),
        Backend::Remote(client) => {
            let discovery = async {
                let none = json!({});
                tokio::join!(
                    client.call("bootstrap", &none),
                    client.call("inspect_tools", &none)
                )
            };
            // A server that is down must not keep the host's MCP startup waiting. Its tools
            // stay listed, and each call reports the outage until it returns.
            match tokio::time::timeout(STARTUP_WAIT, discovery).await {
                Ok((boot, remote)) => {
                    if let (Some(rows), Some(specs)) = (
                        remote["data"]["tools"].as_array(),
                        available.as_object_mut(),
                    ) {
                        specs.retain(|name, _| {
                            rows.iter().any(|row| {
                                row["name"] == *name
                                    && row["read_only"]
                                        == contracts::is_read_only(name).unwrap_or(false)
                            })
                        });
                    }
                    boot
                }
                Err(_) => Value::Null,
            }
        }
    };
    let service = McpServer::configured(
        backend,
        profile,
        &available,
        coordination_only,
        &boot,
        filters,
    )?
    .with_uploads(uploads)
    .serve(rmcp::transport::stdio())
    .await?;
    service.waiting().await?;
    Ok(())
}
