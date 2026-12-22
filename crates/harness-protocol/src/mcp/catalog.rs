use super::*;
use harness_core::{HarnessError, contracts};

pub fn public_name(name: &str) -> &str {
    match name {
        "bootstrap" => "get_workspace",
        "context_pack" => "build_context",
        "daily_check" => "check_inbox",
        "workflow_check" => "check_workflow",
        "intake_note" => "save_note",
        _ => name,
    }
}
const MAIL: &[(&str, &str, &[&str])] = &[
    (
        "record_mail_review",
        "record_review",
        &["mail_observations_path", "expected_source_sha256"],
    ),
    (
        "approve_archive",
        "approve_archive",
        &["selected_action_ids", "approved_by", "approval_evidence"],
    ),
    (
        "withdraw_archive",
        "withdraw_archive",
        &[
            "selected_action_ids",
            "approved_by",
            "approval_evidence",
            "reason",
        ],
    ),
    (
        "record_archive_outcome",
        "record_archive_outcome",
        &["results"],
    ),
    ("reconcile_archive", "reconcile_archive", &["results"]),
];
pub fn engine_args(name: &str, args: &mut Value) -> String {
    if let Some((_, action, _)) = MAIL.iter().find(|m| m.0 == name) {
        args["action"] = json!(action);
        return "daily_update".into();
    }
    contracts::specs()
        .keys()
        .find(|n| public_name(n) == name)
        .cloned()
        .unwrap_or_else(|| name.to_owned())
}

fn group(name: &str) -> &'static str {
    match name {
        "get_workspace"
        | "list_operations"
        | "plan_workflow"
        | "check_workflow"
        | "build_context"
        | "read_record"
        | "search_workspace"
        | "get_approved_answer"
        | "save_artifact"
        | "read_artifact" => "workspace",
        "start_run" | "get_run" | "finish_run" | "pause_run" | "resume_run" | "checkpoint_run"
        | "record_event" | "list_events" => "runs",
        "check_inbox" | "begin_mail_archive" | "suggest_meeting_times" => "inbox",
        n if MAIL.iter().any(|m| m.0 == n) => "inbox",
        n if n.ends_with("_note") || n == "list_notes" => "notes",
        "inspect_tools" | "query_batch" | "execute_batch" => "discovery",
        _ => "applications",
    }
}
/// Listed with any toolset whose tools require a run_id.
const RUN_LIFECYCLE: &[&str] = &["start_run", "get_run", "finish_run"];
#[derive(Default, Clone, Debug, clap::Args)]
pub struct Filters {
    /// Only expose operations that cannot change the ledger.
    #[arg(long)]
    pub read_only: bool,
    /// Comma-separated workspace, applications, runs, inbox or notes.
    #[arg(long)]
    pub toolsets: Option<String>,
    /// Stdio equivalent of URL filters, e.g. '?read_only=true&toolsets=runs'.
    #[arg(long)]
    pub query: Option<String>,
}
impl Filters {
    pub fn parse(mut self) -> anyhow::Result<Self> {
        if let Some(query) = self.query.take() {
            for pair in query.trim_start_matches('?').split('&') {
                match pair.split_once('=') {
                    Some(("read_only", "true")) => self.read_only = true,
                    Some(("read_only", "false")) => {}
                    Some(("toolsets", s)) if self.toolsets.is_none() => {
                        self.toolsets = Some(s.into())
                    }
                    _ => {
                        return Err(HarnessError::validation(format!(
                            "Invalid MCP filter {pair:?}. Use read_only=true, read_only=false or one toolsets=workspace,runs"
                        ))
                        .into());
                    }
                }
            }
        }
        if let Some(s) = &self.toolsets {
            const TOOLSETS: [&str; 5] = ["workspace", "applications", "runs", "inbox", "notes"];
            if let Some(unknown) = s.split(',').find(|g| !TOOLSETS.contains(g)) {
                return Err(HarnessError::validation(format!(
                    "Unknown MCP toolset {unknown:?}. Choose from {}",
                    TOOLSETS.join(", ")
                ))
                .into());
            }
        }
        Ok(self)
    }
}
fn description(name: &str) -> Option<&'static str> {
    Some(match name {
        "get_workspace" => "Start once per session for settings, routing and unfinished work.",
        "inspect_tools" => {
            "List available operations or fetch up to ten named input schemas. Use the indicated batch for indirect operations."
        }
        "find_application" => {
            "Filter tracked applications by stage or vacancy text. Omit filters to page every record in path order."
        }
        "search_workspace" => {
            "Search indexed evidence across files. Use find_application to filter tracked vacancies by stage."
        }
        "read_record" => {
            "Read Markdown or JSON source text and its hash. Follow next_offset in bytes using direct calls."
        }
        "query_batch" => {
            "Run up to 20 reads. Reference earlier results with {\"$ref\":\"step.data.field\"}. No nested batches."
        }
        "execute_batch" => {
            "Commit up to 20 writes in order. Stops at first failure without rollback. No nested batches or one-shot permits."
        }
        "prepare_application" => {
            "Freeze a packet and reserve its vacancy in one call. Prefer this to prepare_packet then reserve_submission. This does not start submission."
        }
        "begin_submission" => {
            "Mark an attempt submitting immediately before one external submit. Reconcile uncertainty before any retry."
        }
        "begin_mail_archive" => {
            "Issue one archive permit after human approval and fresh mailbox readback. Never retry blindly."
        }
        "start_run" => {
            "Start a logged run and get the run_id that writes require. Records the request; grants no permission."
        }
        "get_run" => {
            "Read a run's attempts, saved work and recovery state. Follow checkpoint_page.next_offset with checkpoint_offset in direct calls."
        }
        "prepare_packet" => {
            "Freeze the exact CV, answers and vacancy without reserving. Use prepare_application to do both."
        }
        "pause_run" => {
            "Keep reservations while waiting for a human answer. Paused runs cannot begin submissions."
        }
        "update_application" => {
            "Change tracking with evidence and rebuild the pipeline. Supply the reviewed hash to prevent stale edits."
        }
        "suggest_meeting_times" => {
            "Rank interview slots against scheduling rules and supplied busy times. Does not book meetings."
        }
        "review_queue" => "Page unresolved attempts, interviews and pending reviews across runs.",
        "preview_packet" => "Compare frozen and current hashes before using a packet.",
        "build_context" => "Gather cited evidence for a task across selected sources.",
        "check_workflow" => "Validate up to 20 host observations against workflow rules.",
        "check_inbox" => {
            "Review saved or supplied mail observations without contacting the mailbox."
        }
        "record_mail_review" => "Freeze reviewed mailbox evidence and create an archive plan.",
        "approve_archive" => "Queue explicitly approved targets. This does not issue a permit.",
        "withdraw_archive" => "Withdraw queued targets before archiving starts.",
        "record_archive_outcome" => {
            "Save evidence after an archive attempt, including uncertain outcomes."
        }
        "reconcile_archive" => "Resolve a previously uncertain archive using fresh evidence.",
        "read_artifact" => {
            "Read a PDF, image or other saved file as base64; use read_record for text. Concatenate direct calls at next_offset, then verify the hash."
        }
        "save_artifact" => "Store immutable bytes by content hash for later use in a packet.",
        "save_receipt" => "Copy submission evidence into the workspace.",
        _ => return None,
    })
}
/// What this session was launched with and the permissions last read. The catalog and every refusal come from here.
#[derive(Clone)]
pub(super) struct Scope {
    /// The workspace's own flags, or null until they can be read.
    pub permissions: Value,
    pub restricted: bool,
    pub filters: Filters,
}
/// The permissions in a workspace read: null if it failed, all off if it has no such block.
pub(super) fn permissions(boot: &Value) -> Value {
    let settings = &boot["data"]["settings"];
    match &settings["permissions"] {
        Value::Null if boot["ok"] == true && settings.is_object() => json!({}),
        found => found.clone(),
    }
}
/// A one-shot tool and the permission flags of which it needs one.
fn permits(name: &str) -> &'static [&'static str] {
    match name {
        "begin_submission" => &["auto_apply_portal", "auto_send_first_contact_email"],
        "begin_mail_archive" => &["auto_archive_mail"],
        _ => &[],
    }
}
fn writes(name: &str) -> bool {
    contracts::is_read_only(&engine_args(name, &mut json!({}))) == Some(false)
}
pub(super) fn known(name: &str) -> bool {
    contracts::specs().contains_key(&engine_args(name, &mut json!({})))
}
/// The MCP-only argument that continues a long result. The engine never sees it.
pub(super) fn page_arg(name: &str) -> Option<&'static str> {
    match name {
        "read_record" | "read_artifact" => Some("offset"),
        "get_run" => Some("checkpoint_offset"),
        _ => None,
    }
}
impl Scope {
    /// Whether the workspace switches off this one-shot tool. Unknown permissions do not:
    /// the engine checks them again on every call.
    pub fn unpermitted(&self, name: &str) -> bool {
        let flags = permits(name);
        !flags.is_empty()
            && !self.permissions.is_null()
            && !flags.iter().any(|flag| self.permissions[flag] == true)
    }
    /// Why this session's launch options leave a tool out, and what would change that.
    pub fn filtered(&self, name: &str) -> Option<(String, &'static str)> {
        if name == "daily_update" {
            return Some((
                "daily_update is a CLI name.".into(),
                "Use record_mail_review, approve_archive, withdraw_archive, begin_mail_archive, record_archive_outcome or reconcile_archive.",
            ));
        }
        if !known(name) {
            return None;
        }
        if self.filters.read_only && writes(name) {
            return Some((
                "This session is read-only.".into(),
                "Report what you found. To make changes, the user restarts the MCP server without the read-only filter.",
            ));
        }
        if let Some(chosen) = &self.filters.toolsets
            && group(name) != "discovery"
            && !chosen.split(',').any(|g| g == group(name))
        {
            return Some((
                format!(
                    "{name} is in the {} toolset. This session has {chosen}.",
                    group(name)
                ),
                "To use it, the user adds that toolset to the MCP server's launch options and restarts it.",
            ));
        }
        None
    }
    /// Why this session leaves a tool out, and what would change that.
    pub fn excluded(&self, name: &str) -> Option<(String, &'static str)> {
        if let Some(reason) = self.filtered(name) {
            return Some(reason);
        }
        if self.unpermitted(name) {
            return Some((
                format!(
                    "{name} is not permitted: config permissions.{} is not true.",
                    permits(name).join(" or permissions.")
                ),
                "Leave the prepared work for the candidate. Only they can change this setting. Call get_workspace once they have; no restart is needed.",
            ));
        }
        None
    }
}
/// The catalog for a workspace with `permissions`; null means they are unknown.
pub fn project(
    specs: &Value,
    permissions: &Value,
    restricted: bool,
    filters: &Filters,
) -> anyhow::Result<serde_json::Map<String, Value>> {
    Scope {
        permissions: permissions.clone(),
        restricted,
        filters: filters.clone(),
    }
    .project(specs)
}
impl Scope {
    pub fn project(&self, specs: &Value) -> anyhow::Result<serde_json::Map<String, Value>> {
        let restricted = self.restricted;
        let mut catalog = serde_json::Map::new();
        // Tools a chosen toolset cannot work without, such as start_run for application writes.
        let mut lifecycle = serde_json::Map::new();
        for (source, spec) in specs
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("Invalid catalog"))?
        {
            let read = contracts::is_read_only(source) == Some(true);
            if restricted
                && !source.ends_with("_batch")
                && !crate::coordination_call(source, &json!({}))
            {
                continue;
            }
            let mut add = |name: &str, mut input: Value| {
                let needed = RUN_LIFECYCLE.contains(&name)
                    && self.filters.toolsets.is_some()
                    && !(self.filters.read_only && !read);
                let left_out = self.excluded(name).is_some();
                if left_out && !needed {
                    return;
                }
                if restricted && name == "record_event" {
                    for key in ["tracking", "correction_reason"] {
                        input["properties"].as_object_mut().unwrap().remove(key);
                    }
                }
                if matches!(name, "read_artifact" | "read_record") {
                    input["properties"]["offset"] =
                        json!({"type":"integer","minimum":0,"maximum":14000000});
                }
                if name.ends_with("_batch") {
                    // Every result repeats its step's id, so twenty must fit in one response.
                    input["properties"]["steps"]["items"]["properties"]["id"]["maxLength"] =
                        json!(100);
                }
                if name == "get_run" {
                    input["properties"]["checkpoint_offset"] =
                        json!({"type":"integer","minimum":0,"maximum":1040});
                }
                let destructive = matches!(
                    name,
                    "execute_batch"
                        | "update_application"
                        | "record_event"
                        | "save_company_research"
                        | "checkpoint_run"
                        | "begin_submission"
                        | "begin_mail_archive"
                        | "finish_submission"
                        | "record_adapter_result"
                );
                let target = if left_out {
                    &mut lifecycle
                } else {
                    &mut catalog
                };
                target.insert(
                    name.into(),
                    json!({
                        "name":name,
                        "description":description(name).or_else(||spec["description"].as_str()),
                        "inputSchema":input,
                        "annotations":{
                            "readOnlyHint":read,
                            "destructiveHint":destructive,
                            "openWorldHint":false,
                            "idempotentHint":name!="execute_batch"
                        }
                    }),
                );
            };
            if source == "daily_update" {
                for &(name, _, fields) in MAIL {
                    let mut input = spec["inputSchema"].clone();
                    let mut keys = vec!["run_id", "idempotency_key"];
                    if name != "record_mail_review" {
                        keys.extend(["plan_id", "expected_plan_sha256"])
                    }
                    keys.extend(fields);
                    input["properties"]
                        .as_object_mut()
                        .unwrap()
                        .retain(|k, _| keys.contains(&k.as_str()));
                    input["required"] = json!(keys);
                    add(name, input);
                }
            } else {
                add(public_name(source), spec["inputSchema"].clone())
            }
        }
        let needs_run = |spec: &Value| {
            spec["inputSchema"]["required"]
                .as_array()
                .is_some_and(|keys| keys.iter().any(|key| key == "run_id"))
        };
        if catalog.values().any(needs_run) {
            catalog.append(&mut lifecycle);
        }
        for (batch, read) in [("query_batch", true), ("execute_batch", false)] {
            if !catalog
                .iter()
                .any(|(n, s)| batchable(n) && s["annotations"]["readOnlyHint"] == read)
            {
                catalog.remove(batch);
            }
        }
        Ok(catalog)
    }
}

pub(super) fn batchable(name: &str) -> bool {
    !matches!(
        name,
        "inspect_tools"
            | "query_batch"
            | "execute_batch"
            | "begin_submission"
            | "begin_mail_archive"
    )
}
