//! Results, refusals and scopes an agent sees, on synthetic workspaces.
use harness_core::{contracts, workspace};
use job_harness_protocol::mcp::{Filters, McpServer, project};
use rmcp::ServerHandler;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const MAX: usize = 32_768;

fn specs() -> Value {
    Value::Object(contracts::specs().clone())
}
fn ledger(permissions: Value) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    workspace::initialize(dir.path()).unwrap();
    let file = dir.path().join("config/career-ledger.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    config["permissions"] = permissions;
    std::fs::write(file, config.to_string()).unwrap();
    dir
}
fn open(dir: &Path, filters: Filters) -> McpServer {
    McpServer::with_filters(dir, "full", &specs(), false, filters).unwrap()
}
fn ok(server: &McpServer, name: &str, args: Value) -> Value {
    let out = server.invoke(name, &args);
    assert_eq!(out["ok"], true, "{name}: {out}");
    assert!(out.to_string().len() <= MAX, "{name}");
    out["data"].clone()
}
fn start(server: &McpServer, key: &str) -> Value {
    let args = json!({"operation":"daily_update","scope":{},"user_request":"Synthetic","idempotency_key":key});
    ok(server, "start_run", args)["run_id"].clone()
}
fn toolsets(names: &str) -> Filters {
    Filters {
        toolsets: Some(names.into()),
        ..Default::default()
    }
}

#[test]
fn large_batches_return_every_step() {
    let dir = ledger(json!({}));
    let server = open(dir.path(), Filters::default());
    std::fs::create_dir_all(dir.path().join("context/companies")).unwrap();
    let text = "synthetic line\n".repeat(900);
    let steps: Vec<_> = (0..3)
        .map(|i| {
            let path = format!("context/companies/big{i}.md");
            std::fs::write(dir.path().join(&path), &text).unwrap();
            json!({"id":format!("s{i}"),"tool":"read_record","arguments":{"path":path}})
        })
        .collect();
    let data = ok(&server, "query_batch", json!({"steps":steps}));
    assert_eq!(data["completed"], 3);
    let mut whole = 0;
    for (i, row) in data["results"].as_array().unwrap().iter().enumerate() {
        let page = &row["result"]["data"];
        let mut read = page["text"].as_str().unwrap().to_owned();
        whole += usize::from(read == text);
        // A cut step continues exactly where it stopped.
        if let Some(next) = page["next_offset"].as_u64() {
            let path = format!("context/companies/big{i}.md");
            let rest = ok(&server, "read_record", json!({"path":path,"offset":next}));
            read.push_str(rest["text"].as_str().unwrap());
        }
        assert_eq!(read, text);
    }
    assert!(whole >= 1, "steps that fit stay whole");
}

/// Follow next_offset to the end, as an agent does.
fn walk(read: &dyn Fn(u64) -> Value, limit: usize, list: &str, id: &str) -> Vec<String> {
    let (mut seen, mut offset) = (vec![], 0);
    loop {
        let data = read(offset);
        let rows = data[list].as_array().unwrap();
        seen.extend(rows.iter().map(|r| r[id].as_str().unwrap().to_owned()));
        if offset == 0 {
            assert!(
                rows.len() < limit,
                "{list}: {} bytes",
                data.to_string().len()
            );
        }
        match data["page"]["next_offset"].as_u64() {
            Some(next) => {
                assert!(next > offset);
                offset = next;
            }
            None => return seen,
        }
    }
}

#[test]
fn shortened_pages_continue_without_losing_rows() {
    let dir = ledger(json!({}));
    let server = open(dir.path(), Filters::default());
    for i in 0..60 {
        let tracking = json!({"company":format!("Fictional {i}"),"stage":"saved","next_action":"Review","checked":"2026-10-12","vacancy_url":format!("https://jobs.example.test/{i}/{}","x".repeat(700))});
        let text = format!("# Fictional {i} — Engineer\n\n<!-- tracking\n{tracking}\n-->\n");
        std::fs::write(dir.path().join(format!("applications/r{i:02}.md")), text).unwrap();
    }
    let direct = |offset: u64| {
        ok(
            &server,
            "find_application",
            json!({"limit":50,"offset":offset}),
        )
    };
    let batched = |offset: u64| {
        let step = |id: &str| json!({"id":id,"tool":"find_application","arguments":{"limit":50,"offset":offset}});
        let out = ok(
            &server,
            "query_batch",
            json!({"steps":[step("a"),step("b"),step("c")]}),
        );
        if offset == 0 {
            assert_eq!(out["truncated"], true);
        }
        out["results"][1]["result"]["data"].clone()
    };
    for read in [&direct as &dyn Fn(u64) -> Value, &batched] {
        let seen = walk(read, 50, "matches", "record_path");
        assert_eq!(seen.len(), 60);
        assert_eq!(seen.iter().collect::<BTreeSet<_>>().len(), 60);
    }

    // The inbox also keeps archive targets matched to the messages it displays.
    let ids: Vec<_> = (0..30)
        .map(|i| format!("m{i:02}-{}", "x".repeat(300)))
        .collect();
    let (path, _) = mail(dir.path(), "inbox", &ids);
    let args = |offset: u64| json!({"mail_observations_path":path,"limit":25,"offset":offset});
    let check = |data: Value| {
        let shown = data["communications"].as_array().unwrap();
        for action in data["archive_plan"]["actions"].as_array().unwrap() {
            let id = &action["message_ids"][0];
            assert!(shown.iter().any(|row| row["message_id"] == *id));
        }
        data
    };
    let direct = |offset: u64| check(ok(&server, "check_inbox", args(offset)));
    let batched = |offset: u64| {
        let steps = json!([{"id":"a","tool":"check_inbox","arguments":args(offset)},{"id":"b","tool":"get_workspace","arguments":{}}]);
        let out = ok(&server, "query_batch", json!({"steps":steps}));
        check(out["results"][0]["result"]["data"].clone())
    };
    for read in [&direct as &dyn Fn(u64) -> Value, &batched] {
        let seen = walk(read, 25, "communications", "message_id");
        assert_eq!(seen.len(), 30);
        assert_eq!(seen.iter().collect::<BTreeSet<_>>().len(), 30);
    }
}

#[test]
fn a_small_share_never_skips_a_row() {
    for bytes in [100, 300, 900, 2500] {
        let dir = ledger(json!({}));
        let server = open(dir.path(), Filters::default());
        for i in 0..12 {
            let tracking = json!({"company":format!("Fictional {i}"),"stage":"saved","next_action":"Review","checked":"2026-10-12","vacancy_url":format!("https://jobs.example.test/{i}/{}","x".repeat(bytes))});
            let text = format!("# Fictional {i} — Engineer\n\n<!-- tracking\n{tracking}\n-->\n");
            std::fs::write(dir.path().join(format!("applications/r{i:02}.md")), text).unwrap();
        }
        let read = |id: String, offset: u64| json!({"id":id,"tool":"find_application","arguments":{"limit":10,"offset":offset}});
        let steps: Vec<_> = (0..20).map(|i| read(format!("s{i}"), 0)).collect();
        let data = ok(&server, "query_batch", json!({"steps":steps}));
        for row in data["results"].as_array().unwrap() {
            let mut page = row["result"]["data"].clone();
            let mut seen = vec![];
            loop {
                for found in page["matches"].as_array().into_iter().flatten() {
                    seen.push(found["record_path"].as_str().unwrap().to_owned());
                }
                let Some(next) = page["page"]["next_offset"].as_u64() else {
                    break;
                };
                assert_eq!(next, seen.len() as u64, "{bytes}: {page}");
                page = ok(
                    &server,
                    "find_application",
                    json!({"limit":10,"offset":next}),
                );
            }
            assert_eq!(seen.len(), 12, "{bytes}");
        }
    }
}

#[test]
fn shortened_note_pages_say_there_is_more() {
    let dir = ledger(json!({}));
    let server = open(dir.path(), Filters::default());
    for i in 0..60 {
        let args = json!({"text":format!("Synthetic {i}"),"source_kind":"personal_notes","source_label":format!("{i} {}","x".repeat(240)),"idempotency_key":format!("n{i}")});
        ok(&server, "save_note", args);
    }
    let data = ok(&server, "list_notes", json!({"limit":100}));
    let shown = data["notes"].as_array().unwrap().len();
    assert!(shown < 60);
    assert_eq!(data["page"]["has_more"], true, "{}", data["page"]);
    assert_eq!(data["page"]["next_offset"], shown);
}

#[test]
fn twenty_large_reads_each_return_a_page() {
    let dir = ledger(json!({}));
    let server = open(dir.path(), Filters::default());
    std::fs::create_dir_all(dir.path().join("context/companies")).unwrap();
    let path = "context/companies/big.md";
    std::fs::write(dir.path().join(path), "synthetic line\n".repeat(500)).unwrap();
    let steps: Vec<_> = (0..20)
        .map(|i| json!({"id":format!("s{i}"),"tool":"read_record","arguments":{"path":path}}))
        .collect();
    let data = ok(&server, "query_batch", json!({"steps":steps}));
    assert!(data.to_string().len() > 28_000, "the space is used");
    for row in data["results"].as_array().unwrap() {
        let page = &row["result"]["data"];
        let read = page["text"].as_str().unwrap().len();
        assert!(read > 500);
        assert_eq!(page["next_offset"].as_u64().unwrap_or(7500), read as u64);
    }
    let offset =
        json!({"steps":[{"id":"a","tool":"read_record","arguments":{"path":path,"offset":5}}]});
    let out = server.invoke("query_batch", &offset);
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("directly")
    );
}

#[test]
fn one_enormous_run_never_hides_the_workspace_or_its_question() {
    let dir = ledger(json!({}));
    let server = open(dir.path(), Filters::default());
    let long = |c: &str| c.repeat(19_000);
    let run = ok(
        &server,
        "start_run",
        json!({"operation":"reconcile","scope":{"query":long("q"),"company":long("c")},"user_request":"Synthetic","idempotency_key":"r"}),
    )["run_id"]
        .clone();
    ok(
        &server,
        "pause_run",
        json!({"run_id":run,"question":format!("Which office? {}",long("w")),"context":long("x"),"idempotency_key":"p"}),
    );
    let home = ok(&server, "get_workspace", json!({}));
    assert!(home["settings"]["permissions"].is_object());
    assert_eq!(home["health"]["unfinished_run_count"], 1);
    assert!(!home["omitted"].as_object().unwrap().is_empty());
    let data = ok(&server, "get_run", json!({"run_id":run}));
    assert_eq!(data["run"]["run_id"], run);
    assert_eq!(data["resume_state"], "waiting");
    assert!(data.to_string().contains("Which office?"));
    assert!(!data["omitted"].as_object().unwrap().is_empty());
}

#[test]
fn large_batches_keep_the_failure_and_its_recovery() {
    let dir = ledger(json!({}));
    let server = open(dir.path(), Filters::default());
    std::fs::create_dir_all(dir.path().join("context/companies")).unwrap();
    let path = "context/companies/big.md";
    std::fs::write(dir.path().join(path), "x".repeat(20_000)).unwrap();
    let read =
        |id: &str, path: &str| json!({"id":id,"tool":"read_record","arguments":{"path":path}});
    let out = server.invoke(
        "query_batch",
        &json!({"steps":[read("a",path),read("b",path),read("bad","../x.md"),read("later",path)]}),
    );
    assert!(out.to_string().len() <= MAX);
    assert_eq!(out["error"]["code"], "batch_failed");
    assert_eq!(out["data"]["failed_step"], "bad");
    assert_eq!(out["data"]["skipped"], json!(["later"]));
    let failure = &out["data"]["results"][2]["result"]["error"];
    assert_eq!(failure["code"], "path_denied");
    assert!(failure["recovery"].is_string());
}

#[test]
fn large_checkpoints_can_be_read_back() {
    let dir = ledger(json!({}));
    let server = open(dir.path(), Filters::default());
    let run = start(&server, "run");
    let urls = |kind: &str| -> Vec<String> {
        (0..300)
            .map(|i| {
                format!(
                    "https://jobs.example.test/{kind}/{i:04}/{}",
                    "x".repeat(150)
                )
            })
            .collect()
    };
    let saved =
        json!({"completed":urls("done"),"remaining":urls("todo"),"cursors":[],"evidence":[]});
    ok(
        &server,
        "checkpoint_run",
        json!({"run_id":run,"expected_revision":0,"checkpoint":saved,"idempotency_key":"save"}),
    );
    let mut joined = json!({"completed":[],"remaining":[],"cursors":[],"evidence":[]});
    let mut args = json!({"run_id":run});
    loop {
        let data = ok(&server, "get_run", args.clone());
        assert_eq!(data["resume_state"], "continue");
        for (list, rows) in joined.as_object_mut().unwrap() {
            let page = data["checkpoint"][list].as_array().unwrap().clone();
            rows.as_array_mut().unwrap().extend(page);
        }
        let next = &data["checkpoint_page"]["next_offset"];
        if next.is_null() {
            break;
        }
        args["checkpoint_offset"] = next.clone();
    }
    assert_eq!(joined, saved);
}

fn digest(value: &Value) -> String {
    harness_core::domain::digest(value.to_string().as_bytes())
}
fn mail(dir: &Path, name: &str, ids: &[String]) -> (String, String) {
    let now = harness_core::domain::now();
    let items: Vec<_> = ids
        .iter()
        .map(|id| {
            let text = format!("Synthetic rejection {id}.");
            json!({"message_id":id,"thread_id":format!("t-{id}"),"thread_message_ids":[id],"latest_message_id":id,"source_sha256":harness_core::domain::digest(text.as_bytes()),"text":text,"category":"rejection","needs_reply":false,"request_message_ids":[],"replied_to_message_ids":[],"full_read":true,"thread_complete":true,"labels":["INBOX","READ"],"inbox_label":"INBOX","supports_message_archive":true,"subject":"Synthetic","company":"Fictional"})
        })
        .collect();
    let value = json!({"schema_version":1,"provider":"fictional","mailbox_id":"fictional","observed_at":now,"coverage":{"source":"fictional","observed_at":now,"requested_period":"synthetic","pages_read":1,"pagination_exhausted":true,"failed_reads":[],"exclusions":[],"checkpoint":null},"items":items});
    let path = format!("applications/evidence/{name}.json");
    std::fs::create_dir_all(dir.join("applications/evidence")).unwrap();
    std::fs::write(dir.join(&path), value.to_string()).unwrap();
    (path, digest(&value))
}
/// Review `ids`, returning the run plus the plan identity every later step repeats.
fn review(server: &McpServer, dir: &Path, key: &str, ids: &[String]) -> (Value, Value) {
    let run = start(server, &format!("{key}-run"));
    let (path, hash) = mail(dir, key, ids);
    let plan = ok(
        server,
        "record_mail_review",
        json!({"run_id":run,"mail_observations_path":path,"expected_source_sha256":hash,"idempotency_key":key}),
    );
    let base =
        json!({"run_id":run,"plan_id":plan["plan_id"],"expected_plan_sha256":plan["plan_sha256"]});
    (base, plan["archive_plan"]["actions"].clone())
}
fn with(base: &Value, extra: Value) -> Value {
    let mut out = base.clone();
    out.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    out
}
fn approval(key: &str, ids: &[Value]) -> Value {
    json!({"selected_action_ids":ids,"approved_by":"fictional human","approval_evidence":"Synthetic explicit approval","idempotency_key":key})
}

#[test]
fn mail_tools_run_their_own_action() {
    let dir = ledger(json!({"auto_archive_mail":true}));
    let server = open(dir.path(), Filters::default());
    let (base, actions) = review(&server, dir.path(), "one", &["m1".into(), "m2".into()]);
    let (first, second) = (
        actions[0]["action_id"].clone(),
        actions[1]["action_id"].clone(),
    );
    let status = |out: &Value, id: &Value| {
        let rows = out["archive_actions"].as_array().unwrap();
        rows.iter().find(|r| r["action_id"] == *id).unwrap()["status"].clone()
    };
    let both = [first.clone(), second.clone()];
    let out = ok(
        &server,
        "approve_archive",
        with(&base, approval("approve", &both)),
    );
    assert_eq!(status(&out, &first), "queued");
    let mut withdrawal = with(&base, approval("withdraw", std::slice::from_ref(&second)));
    withdrawal["reason"] = json!("Synthetic change of mind");
    let out = ok(&server, "withdraw_archive", withdrawal);
    assert_eq!(status(&out, &second), "withdrawn");
    // Only the thread still queued can begin, and only once.
    let (path, hash) = mail(dir.path(), "fresh", &["m1".into(), "m2".into()]);
    let begin = with(
        &base,
        json!({"selected_action_ids":[first],"mail_observations_path":path,"expected_source_sha256":hash,"idempotency_key":"begin"}),
    );
    let begun = ok(&server, "begin_mail_archive", begin.clone());
    assert_eq!(begun["ready_for_single_archive"], true);
    assert_eq!(begun["permits"].as_array().unwrap().len(), 1);
    let replay = ok(&server, "begin_mail_archive", begin);
    assert_eq!(replay["ready_for_single_archive"], false);
    let unknown = with(
        &base,
        json!({"results":[{"action_id":first,"outcome":"outcome_unknown"}],"idempotency_key":"unknown"}),
    );
    let out = ok(&server, "record_archive_outcome", unknown);
    assert_eq!(status(&out, &first), "outcome_unknown");
    let thread = actions[0]["thread_id"].clone();
    let message = thread.as_str().unwrap().trim_start_matches("t-").to_owned();
    let proof = json!({"schema_version":1,"action_id":first,"provider":"fictional","mailbox_id":"fictional","thread_id":thread,"observed_at":harness_core::domain::now(),"observed_message_ids":[message],"observed_labels":{(message.clone()):["READ"]}});
    let readback = "applications/evidence/readback.json";
    std::fs::write(dir.path().join(readback), proof.to_string()).unwrap();
    let resolved = with(
        &base,
        json!({"results":[{"action_id":first,"outcome":"archived","observed_message_ids":[message],"observed_labels":{(message.clone()):["READ"]},"evidence":[readback],"readback_source_path":readback,"readback_source_sha256":digest(&proof)}],"idempotency_key":"resolve"}),
    );
    let out = ok(&server, "reconcile_archive", resolved);
    assert_eq!(status(&out, &first), "archived");
}

#[test]
fn a_long_archive_queue_never_hides_the_workspace() {
    let dir = ledger(json!({"auto_archive_mail":true}));
    let server = open(dir.path(), Filters::default());
    let mut run = Value::Null;
    for batch in 0..4 {
        let ids: Vec<_> = (0..20).map(|i| format!("m{batch}-{i}")).collect();
        let (base, actions) = review(&server, dir.path(), &format!("b{batch}"), &ids);
        let ids: Vec<_> = actions
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["action_id"].clone())
            .collect();
        assert_eq!(ids.len(), 20);
        ok(
            &server,
            "approve_archive",
            with(&base, approval(&format!("ok{batch}"), &ids)),
        );
        run = base["run_id"].clone();
    }
    let home = ok(&server, "get_workspace", json!({}));
    assert_eq!(home["settings"]["permissions"]["auto_archive_mail"], true);
    assert_eq!(home["health"]["pending_mail_action_count"], 80);
    assert_eq!(home["truncated"], true);
    assert!(
        !home["health"]["pending_mail_actions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(home["omitted"]["/health/pending_mail_actions"]["total"], 50);
    assert_eq!(
        ok(&server, "get_run", json!({"run_id":run}))["resume_state"],
        "continue"
    );
    ok(&server, "check_inbox", json!({}));
    let queue = ok(&server, "review_queue", json!({"limit":50,"offset":50}));
    assert_eq!(queue["items"].as_array().unwrap().len(), 30);
    assert_eq!(queue["counts"]["pending_mail_actions"], 80);
}

#[test]
fn refusals_name_the_real_cause() {
    let dir = ledger(json!({}));
    let message = |server: &McpServer, tool: &str| {
        let out = server.invoke(tool, &json!({}));
        assert_eq!(out["error"]["code"], "tool_denied", "{tool}: {out}");
        let batched = server.invoke(
            "query_batch",
            &json!({"steps":[{"id":"a","tool":tool,"arguments":{}}]}),
        );
        let reason = out["error"]["message"].as_str().unwrap();
        assert_eq!(
            batched["error"]["message"],
            format!("Step a ({tool}): {reason}")
        );
        format!("{} {}", out["error"]["message"], out["error"]["recovery"])
    };
    let server = open(dir.path(), Filters::default());
    assert!(message(&server, "begin_submission").contains("permissions.auto_apply_portal"));
    assert!(message(&server, "begin_mail_archive").contains("permissions.auto_archive_mail"));
    assert!(message(&server, "daily_update").contains("record_mail_review"));
    let reader = open(
        dir.path(),
        Filters {
            read_only: true,
            ..Default::default()
        },
    );
    assert!(message(&reader, "save_note").contains("read-only"));
    let notes = open(dir.path(), toolsets("notes"));
    let text = message(&notes, "find_application");
    assert!(text.contains("applications toolset") && text.contains("has notes"));
    let restricted = McpServer::with_policy(dir.path(), "full", &specs(), true).unwrap();
    assert!(message(&restricted, "approve_archive").contains("local coordination only"));
}

#[test]
fn batch_errors_name_the_step_tool_and_field() {
    let dir = ledger(json!({}));
    let server = open(dir.path(), Filters::default());
    let run = json!({"id":"go","tool":"start_run","arguments":{"operation":"reconcile","scope":{},"user_request":"x","idempotency_key":"r"}});
    let first = json!({"$ref":"go.data.run_id"});
    for (tool, args, expected) in [
        (
            "finish_run",
            json!({"run_id":first,"sumary":"x"}),
            "arguments: missing status",
        ),
        ("get_run", json!({"run_id":first}), "query_batch"),
        ("begin_mail_archive", json!({}), "permitted"),
        (
            "record_event",
            json!({"run_id":first,"kind":1,"summary":"x","evidence":[],"idempotency_key":"e"}),
            "arguments.kind",
        ),
        (
            "rebuild_pipeline",
            json!({"idempotency_key":first,"bad":1}),
            "unknown fields: bad",
        ),
        (
            "resume_run",
            json!({"run_id":{"$ref":"later.data.run_id"},"answer":"x","idempotency_key":"q"}),
            "earlier step",
        ),
        (
            "pause_run",
            json!({"run_id":first,"question":"x","context":"x","options":[first,"2","3","4","5","6","7","8","9","10","11"],"idempotency_key":"p"}),
            "item count",
        ),
        (
            "record_event",
            json!({"run_id":first,"kind":"mail_reviewed","summary":"x","evidence":[{"$ref":"go."}],"idempotency_key":"e"}),
            "earlier step",
        ),
        (
            "record_archive_outcome",
            json!({"run_id":first,"plan_id":"a".repeat(64),"expected_plan_sha256":"a".repeat(64),"results":[{"action_id":"a".repeat(64),"outcome":"failed","observed_labels":{"m":{"$ref":5}}}],"idempotency_key":"o"}),
            "earlier step",
        ),
    ] {
        let out = server.invoke(
            "execute_batch",
            &json!({"steps":[run,{"id":"two","tool":tool,"arguments":args}]}),
        );
        let message = out["error"]["message"].as_str().unwrap();
        assert!(message.contains(expected), "{tool}: {message}");
        if out["error"]["code"] == "invalid_arguments" {
            assert!(
                message.starts_with(&format!("Step two ({tool})")),
                "{message}"
            );
            assert_eq!(out["next"][0]["arguments"]["names"], json!([tool]));
        }
    }
    assert_eq!(ok(&server, "list_events", json!({}))["page"]["total"], 0);
    // "$ref" as plain text is not a reference.
    let find = |id: &str| json!({"steps":[{"id":id,"tool":"find_application","arguments":{"query":"$ref"}}]});
    ok(&server, "query_batch", find("a"));
    let long = server.invoke("query_batch", &find(&"x".repeat(101)));
    assert_eq!(long["error"]["code"], "invalid_arguments");
}

#[test]
fn toolsets_can_start_and_finish_their_own_runs() {
    let listed = |filters: Filters, restricted: bool| {
        project(&specs(), &json!({}), restricted, &filters).unwrap()
    };
    for (group, usable) in [
        ("applications", true),
        ("inbox", true),
        ("notes", false),
        ("workspace", false),
    ] {
        let tools = listed(toolsets(group), false);
        for name in ["start_run", "get_run", "finish_run"] {
            assert_eq!(tools.contains_key(name), usable, "{group}: {name}");
        }
        assert!(!tools.contains_key("record_event"));
    }
    assert!(!listed(toolsets("inbox"), true).contains_key("start_run"));
    let mut reads = toolsets("applications");
    reads.read_only = true;
    assert!(!listed(reads, false).contains_key("start_run"));

    let dir = ledger(json!({}));
    let server = open(dir.path(), toolsets("applications"));
    let run = start(&server, "run");
    ok(
        &server,
        "create_application",
        json!({"run_id":run,"record":"applications/fictional.md","company":"Fictional","role":"Engineer","vacancy_url":"https://jobs.example.test/1","source":"Synthetic","fit_reason":"Synthetic fit","evidence":["https://jobs.example.test/1"],"idempotency_key":"create"}),
    );
    ok(
        &server,
        "finish_run",
        json!({"run_id":run,"status":"completed","summary":"Done","evidence":[],"idempotency_key":"finish"}),
    );
}

#[test]
fn unknown_permissions_stay_listed_for_the_engine_to_check() {
    // Startup could not read the workspace: offer the tools and let the engine decide.
    let tools = project(&specs(), &Value::Null, false, &Filters::default()).unwrap();
    assert!(tools.contains_key("begin_submission") && tools.contains_key("begin_mail_archive"));
    let tools = project(&specs(), &json!({}), false, &Filters::default()).unwrap();
    assert!(!tools.contains_key("begin_submission") && !tools.contains_key("begin_mail_archive"));
}

#[test]
fn a_failed_startup_read_does_not_hide_permits() {
    let dir = ledger(json!({"auto_apply_portal":true}));
    let file = dir.path().join("config/career-ledger.json");
    let good = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, "{").unwrap();
    let server = open(dir.path(), Filters::default());
    assert_eq!(server.invoke("get_workspace", &json!({}))["ok"], false);
    std::fs::write(&file, good).unwrap();
    ok(&server, "get_workspace", json!({}));
    // The engine, not a stale refusal, answers.
    let out = server.invoke(
        "begin_submission",
        &json!({"attempt_id":"none","idempotency_key":"b"}),
    );
    assert_ne!(out["error"]["code"], "tool_denied", "{out}");
}

#[test]
fn permission_changes_apply_without_a_restart() {
    let dir = ledger(json!({}));
    let file = dir.path().join("config/career-ledger.json");
    let set = |permissions: Value| {
        let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        config["permissions"] = permissions;
        if config["permissions"].is_null() {
            config.as_object_mut().unwrap().remove("permissions");
        }
        std::fs::write(&file, config.to_string()).unwrap();
    };
    let listed = |server: &McpServer, name: &str| server.get_tool(name).is_some();
    let submit = json!({"attempt_id":"none","idempotency_key":"b"});
    let denied = |server: &McpServer| {
        server.invoke("begin_submission", &submit)["error"]["code"] == "tool_denied"
    };
    let server = open(dir.path(), Filters::default());
    let batched = open(dir.path(), Filters::default());
    let restricted = McpServer::with_policy(dir.path(), "full", &specs(), true).unwrap();
    let reader = open(
        dir.path(),
        Filters {
            read_only: true,
            ..Default::default()
        },
    );
    assert!(denied(&server) && !listed(&server, "begin_submission"));

    set(json!({"auto_apply_portal":true}));
    // The first call after the change reaches the engine; other permits stay off.
    assert!(!denied(&server) && listed(&server, "begin_submission"));
    assert!(!listed(&server, "begin_mail_archive"));
    // Reading the workspace is enough, directly or in a batch.
    let step = json!({"steps":[{"id":"a","tool":"get_workspace","arguments":{}}]});
    ok(&batched, "query_batch", step);
    assert!(listed(&batched, "begin_submission"));
    // Launch filters still win.
    for server in [&restricted, &reader] {
        ok(server, "get_workspace", json!({}));
        assert!(denied(server) && !listed(server, "begin_submission"));
    }

    set(json!({"auto_apply_portal":false}));
    ok(&server, "get_workspace", json!({}));
    assert!(denied(&server) && !listed(&server, "begin_submission"));
    // A missing block is off, as the engine reads it.
    set(Value::Null);
    ok(&server, "get_workspace", json!({}));
    assert!(denied(&server) && !listed(&server, "begin_submission"));
    // A failed read reports its own error, not a setting it could not see.
    let broken = std::fs::read_to_string(&file)
        .unwrap()
        .replace(r#""timezone":""#, r#""timezone":"no/"#);
    std::fs::write(&file, broken).unwrap();
    let failed = server.invoke("begin_submission", &submit);
    assert!(failed.to_string().contains("timezone"), "{failed}");
}

/// Every tool's toolset and hints. Changing one is a deliberate edit here.
#[test]
fn published_policy_matches_the_reviewed_table() {
    const TABLE: &str = "
        discovery read inspect_tools query_batch
        discovery overwrite execute_batch
        workspace read build_context check_workflow get_approved_answer get_workspace list_operations plan_workflow read_artifact read_record search_workspace
        workspace write save_artifact
        runs read get_run list_events
        runs write finish_run pause_run resume_run start_run
        runs overwrite checkpoint_run record_event
        inbox read check_inbox suggest_meeting_times
        inbox write approve_archive reconcile_archive record_archive_outcome record_mail_review withdraw_archive
        inbox overwrite begin_mail_archive
        notes read list_notes review_note
        notes write accept_note archive_note propose_note save_note
        applications read check_duplicate find_application get_company_research get_packet plan_adapter preview_packet reconcile_tracker review_queue screen_vacancies
        applications write cancel_reservation create_application prepare_application prepare_packet rebuild_pipeline reserve_submission save_receipt
        applications overwrite begin_submission finish_submission record_adapter_result save_company_research update_application
    ";
    let mut expected = BTreeMap::new();
    for row in TABLE.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let mut words = row.split(' ');
        let (group, kind) = (words.next().unwrap(), words.next().unwrap());
        for name in words {
            assert!(expected.insert(name.to_owned(), (group, kind)).is_none());
        }
    }
    let all = project(&specs(), &Value::Null, false, &Filters::default()).unwrap();
    let names: BTreeSet<_> = all.keys().collect();
    assert_eq!(names, expected.keys().collect());
    let grouped: BTreeMap<_, _> = ["workspace", "runs", "inbox", "notes", "applications"]
        .map(|g| {
            (
                g,
                project(&specs(), &Value::Null, false, &toolsets(g)).unwrap(),
            )
        })
        .into();
    for (name, (group, kind)) in expected {
        let hints = &all[&name]["annotations"];
        assert_eq!(hints["readOnlyHint"], kind == "read", "{name}");
        assert_eq!(hints["destructiveHint"], kind == "overwrite", "{name}");
        assert_eq!(hints["openWorldHint"], false, "{name}");
        assert_eq!(hints["idempotentHint"], name != "execute_batch", "{name}");
        if group != "discovery" {
            assert!(grouped[group].contains_key(&name), "{name}");
            for (other, tools) in &grouped {
                let lifecycle = matches!(name.as_str(), "start_run" | "get_run" | "finish_run");
                assert!(
                    *other == group || lifecycle || !tools.contains_key(&name),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn results_carry_no_host_paths_or_nulls() {
    let dir = ledger(json!({}));
    let server = open(dir.path(), Filters::default());
    let home = ok(&server, "get_workspace", json!({}));
    assert!(home.get("ledger").is_none() && home.get("cli_fallback").is_none());
    assert!(home.as_object().unwrap().values().all(|v| !v.is_null()));
}
