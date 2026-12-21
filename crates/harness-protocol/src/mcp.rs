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
    sync::Arc,
};

mod catalog;
pub use catalog::{Filters, project, public_name};
use harness_core::contracts;

/// Where tool calls run: this process's ledger, or a `jh serve` (remote mode).
#[derive(Clone)]
pub enum Backend {
    Local(Arc<Engine>),
    Remote(Client),
}

#[derive(Clone)]
pub struct McpServer {
    backend: Backend,
    tools: Arc<Vec<Tool>>,
    catalog: Arc<serde_json::Map<String, Value>>,
    coordination_only: bool,
    uploads: Option<PathBuf>,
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
        let engine = Backend::Local(Arc::new(Engine::open(root)?));
        Self::with_backend(engine, profile, specs, coordination_only)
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
        let mut catalog = project(
            specs,
            &boot["data"]["settings"]["permissions"],
            coordination_only,
            &filters,
        )?;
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
            backend,
            tools: Arc::new(tools),
            catalog: Arc::new(catalog),
            coordination_only,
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
        match &self.backend {
            Backend::Local(engine) => engine.call(name, arguments),
            // Callers run this on a blocking thread inside the runtime.
            Backend::Remote(client) => {
                tokio::runtime::Handle::current().block_on(client.call(name, arguments))
            }
        }
    }

    fn advertised(&self, name: &str) -> bool {
        self.tools.iter().any(|t| t.name == name)
    }
    fn inspect(&self, args: &Value) -> Value {
        let schemas = args["include_schemas"] == true;
        let mut rows = vec![];
        let names: Vec<_> = match args["names"].as_array() {
            Some(names) => names.iter().filter_map(Value::as_str).collect(),
            None if schemas => return invalid("Specify names for schemas"),
            None => self.catalog.keys().map(String::as_str).collect(),
        };
        for name in names {
            let name = public_name(name);
            let Some(spec) = self.catalog.get(name) else {
                return invalid("Unavailable operation");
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
        bounded(self.dispatch(public_name(name), arguments))
    }
    fn dispatch(&self, name: &str, arguments: &Value) -> Value {
        let Some(spec) = self.catalog.get(name) else {
            if contracts::specs().contains_key(name) || self.coordination_only {
                return crate::denied();
            }
            return json!({"schema_version":2,"ok":false,"data":null,"error":{"code":"unknown_tool","message":"Choose a listed tool."},"next":[]});
        };
        if !self.advertised(name) {
            return deferred(name);
        }
        if self.coordination_only && !crate::coordination_call(name, arguments) {
            return crate::denied();
        }
        if let Err(e) = contracts::validate(&spec["inputSchema"], arguments) {
            return invalid(&e.message);
        }
        if name == "inspect_tools" {
            return self.inspect(arguments);
        }
        let mut args = arguments.clone();
        let mut children = vec![];
        if matches!(name, "query_batch" | "execute_batch") {
            for step in args["steps"].as_array_mut().unwrap() {
                let child = public_name(step["tool"].as_str().unwrap()).to_owned();
                let Some(child_spec) = self.catalog.get(&child) else {
                    return crate::denied();
                };
                if !catalog::batchable(&child)
                    || child_spec["annotations"]["readOnlyHint"] != (name == "query_batch")
                {
                    return invalid(
                        "Use a direct call for permits and discovery. Keep reads and writes separate.",
                    );
                }
                if !valid_step(&child_spec["inputSchema"], &step["arguments"], false) {
                    return invalid("Check batch arguments against the child schema");
                }
                if matches!(child.as_str(), "read_record" | "read_artifact")
                    && step["arguments"].get("offset").is_some()
                {
                    return invalid("Use a direct file read to request an offset");
                }
                children.push(child.clone());
                step["tool"] = json!(catalog::engine_args(&child, &mut step["arguments"]));
            }
        }
        let offset = take_offset(name, &mut args);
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
        page(name, &mut envelope, offset);
        if !children.is_empty()
            && let Some(rows) = envelope
                .get_mut("data")
                .and_then(|d| d.get_mut("results"))
                .and_then(Value::as_array_mut)
        {
            for (row, child) in rows.iter_mut().zip(children) {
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
fn invalid(message: &str) -> Value {
    json!({"schema_version":2,"ok":false,"data":null,"error":{"code":"invalid_arguments","message":message,"retryable":false},"next":[]})
}
// Resolve references in the engine only. Never let a reference replace the entire argument map.
fn valid_step(schema: &Value, value: &Value, allow_ref: bool) -> bool {
    if allow_ref && value.get("$ref").is_some() {
        return value["$ref"].is_string() && value.as_object().unwrap().len() == 1;
    }
    if !value.to_string().contains(r#""$ref""#) {
        return contracts::validate(schema, value).is_ok();
    }
    if let Some(branches) = schema["anyOf"].as_array() {
        return branches.iter().any(|b| valid_step(b, value, allow_ref));
    }
    match value {
        Value::Object(map) => {
            schema["type"] == "object"
                && schema["required"]
                    .as_array()
                    .is_none_or(|keys| keys.iter().all(|k| map.contains_key(k.as_str().unwrap())))
                && map.iter().all(|(k, v)| match schema["properties"].get(k) {
                    Some(child) => valid_step(child, v, true),
                    None => schema["additionalProperties"] != false,
                })
        }
        Value::Array(items) => {
            schema["type"] == "array" && items.iter().all(|v| valid_step(&schema["items"], v, true))
        }
        _ => false,
    }
}
fn take_offset(name: &str, args: &mut Value) -> u64 {
    if matches!(name, "read_record" | "read_artifact") {
        return args
            .as_object_mut()
            .unwrap()
            .remove("offset")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
    }
    0
}
fn page(name: &str, out: &mut Value, offset: u64) {
    let key = match name {
        "read_record" => "text",
        "read_artifact" => "content_base64",
        _ => return,
    };
    let Some(text) = out["data"][key].as_str() else {
        return;
    };
    let start = offset as usize;
    if !text.is_char_boundary(start) {
        *out = invalid("Use the previous next_offset");
        return;
    }
    let mut end = text.len().min(start + 24576);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    // Escaping control characters may take six bytes per byte of source.
    while json!(&text[start..end]).to_string().len() > 28000 {
        end = start + (end - start) / 2;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
    }
    let more = end < text.len();
    out["data"][key] = json!(&text[start..end]);
    if more {
        out["data"]["next_offset"] = json!(end);
    }
}
fn bounded(mut out: Value) -> Value {
    if out.to_string().len() <= 32768 {
        return out;
    }
    // The engine bounds the permits themselves at 40,000 encoded bytes before
    // committing. A replay intentionally cannot reissue them.
    if out["data"]["ready_for_single_archive"] == true {
        out["data"] = json!({"permits":out["data"]["permits"],"ready_for_single_archive":true,"plan_id":out["data"]["plan_id"]});
        out["next"] = json!([]);
        return out;
    }
    if out["data"]["ready_for_single_submit"] == true {
        out["data"] = json!({"attempt_id":out["data"]["attempt_id"],"ready_for_single_submit":true,"packet_id":out["data"]["packet"]["packet_id"],"status":"submitting"});
        out["next"] = json!([]);
        return out;
    }
    if out["error"]["code"] == "invalid_arguments" {
        return invalid("Invalid arguments. Check the input schema.");
    }
    let mut data = json!({"truncated":true,"message":"Result exceeds 32 KiB. Read files individually, narrow queries or inspect saved state. Never repeat a write or external action based on this response."});
    for key in [
        "completed",
        "failed_step",
        "run_id",
        "plan_id",
        "attempt_id",
        "packet_id",
    ] {
        if let Some(value) = out["data"]
            .get(key)
            .filter(|v| !v.is_null() && v.to_string().len() < 512)
        {
            data[key] = value.clone();
        }
    }
    json!({"schema_version":2,"ok":out["ok"],"data":data,"error":if out["ok"]==true{Value::Null}else{json!({"code":"result_too_large","message":"Check saved state before continuing.","retryable":false})},"next":[]})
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
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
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
            tools: self.tools.as_ref().clone(),
            ..Default::default()
        })
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools.iter().find(|tool| tool.name == name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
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
        Ok(if envelope["ok"] == true {
            CallToolResult::structured(envelope)
        } else {
            CallToolResult::structured_error(envelope)
        }
        .into())
    }
}

pub async fn serve(
    backend: Backend,
    profile: &str,
    specs: &Value,
    coordination_only: bool,
    uploads: Option<PathBuf>,
    filters: Filters,
) -> anyhow::Result<()> {
    let filters = filters.parse()?;
    let boot = match &backend {
        Backend::Local(engine) => engine.call("bootstrap", &json!({})),
        Backend::Remote(client) => client.call("bootstrap", &json!({})).await,
    };
    let mut available = specs.clone();
    if let Backend::Remote(client) = &backend {
        let remote = client.call("inspect_tools", &json!({})).await;
        let rows = remote["data"]["tools"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Remote tool discovery failed"))?;
        available
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("Invalid catalog"))?
            .retain(|name, _| {
                rows.iter().any(|row| {
                    row["name"] == *name
                        && row["read_only"] == contracts::is_read_only(name).unwrap_or(false)
                })
            });
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_one_shot_and_paged_reads() {
        let permits = json!([{"id":"x".repeat(39000)}]);
        let out = bounded(
            json!({"ok":true,"data":{"ready_for_single_archive":true,"permits":permits,"archive_actions":"a".repeat(50000)}}),
        );
        assert_eq!(out["data"]["permits"], permits);
        assert_eq!(out["data"]["ready_for_single_archive"], true);
        assert!(out.to_string().len() < 41000);
        for (name, key, text) in [
            ("read_record", "text", "𐐀\n\0é".repeat(10000)),
            ("read_artifact", "content_base64", "abcd".repeat(20000)),
        ] {
            let mut offset = 0;
            let mut joined = String::new();
            loop {
                let mut out = json!({"ok":true,"data":{(key):text,"sha256":"hash"}});
                page(name, &mut out, offset);
                let result = bounded(out);
                assert_eq!(result["data"]["sha256"], "hash");
                joined.push_str(result["data"][key].as_str().unwrap());
                let Some(next) = result["data"]["next_offset"].as_u64() else {
                    break;
                };
                assert!(next > offset);
                offset = next;
            }
            assert_eq!(joined, text);
        }
    }
}
