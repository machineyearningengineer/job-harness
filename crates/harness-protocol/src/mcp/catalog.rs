use super::*;
use harness_core::contracts;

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
                    _ => anyhow::bail!("Invalid MCP filter"),
                }
            }
        }
        if let Some(s) = &self.toolsets {
            anyhow::ensure!(
                s.split(',').all(|g| matches!(
                    g,
                    "workspace" | "applications" | "runs" | "inbox" | "notes"
                )),
                "Unknown MCP toolset"
            );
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
            "Filter application history by stage or vacancy text. Omit filters for recent records."
        }
        "search_workspace" => {
            "Search indexed evidence across files. Use application history for stage filters."
        }
        "read_record" => {
            "Read source text and its hash. Follow next_offset in bytes using direct calls."
        }
        "query_batch" => {
            "Run up to 20 reads. Reference earlier results with {\"$ref\":\"step.data.field\"}. No nested batches."
        }
        "execute_batch" => {
            "Commit up to 20 writes in order. Stops at first failure without rollback. No nested batches or one-shot permits."
        }
        "prepare_application" => {
            "Freeze a packet and reserve a vacancy together. This does not start submission."
        }
        "begin_submission" => {
            "Mark an attempt submitting immediately before one external submit. Reconcile uncertainty before any retry."
        }
        "begin_mail_archive" => {
            "Issue one archive permit after human approval and fresh mailbox readback. Never retry blindly."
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
            "Read base64 and file hash. Use direct calls at next_offset (base64 characters) to concatenate pages and verify the hash."
        }
        "save_artifact" => "Store immutable bytes by content hash for later use in a packet.",
        "save_receipt" => "Copy submission evidence into the workspace.",
        _ => return None,
    })
}
pub fn project(
    specs: &Value,
    permissions: &Value,
    restricted: bool,
    filters: &Filters,
) -> anyhow::Result<serde_json::Map<String, Value>> {
    let mut catalog = serde_json::Map::new();
    for (source, spec) in specs
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Invalid catalog"))?
    {
        let read = contracts::is_read_only(source) == Some(true);
        if (filters.read_only && !read)
            || (restricted
                && !source.ends_with("_batch")
                && !crate::coordination_call(source, &json!({})))
        {
            continue;
        }
        if (source == "begin_submission"
            && permissions["auto_apply_portal"] != true
            && permissions["auto_send_first_contact_email"] != true)
            || (source == "begin_mail_archive" && permissions["auto_archive_mail"] != true)
        {
            continue;
        }
        let mut add = |name: &str, mut input: Value| {
            if group(name) != "discovery"
                && filters
                    .toolsets
                    .as_ref()
                    .is_some_and(|s| !s.split(',').any(|g| g == group(name)))
            {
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
                    | "rebuild_pipeline"
                    | "record_adapter_result"
            );
            catalog.insert(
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
