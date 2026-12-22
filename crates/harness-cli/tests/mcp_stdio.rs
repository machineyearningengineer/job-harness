use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn catalogs_and_calls() {
    for flags in [
        &[][..],
        &["--tool-profile", "full"],
        &["--read-only"],
        &["--deny-external-actions"],
        &["--toolsets", "notes"],
        &["--toolsets", "inbox", "--deny-external-actions"],
        &["--toolsets", "applications"],
        &["--toolsets", "inbox"],
        &["--query", "?read_only=true&toolsets=runs,workspace"],
        &["--tool-profile", "full", "--deny-external-actions"],
    ] {
        exercise(flags);
    }
}

fn exercise(flags: &[&str]) {
    let temp = tempfile::tempdir().unwrap();
    job_harness_core::workspace::initialize(temp.path()).unwrap();
    let full = flags == ["--tool-profile", "full"];
    if full {
        let file = temp.path().join("config/career-ledger.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        config["permissions"] = json!({"auto_apply_portal":true,"auto_archive_mail":true});
        std::fs::write(file, config.to_string()).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_job-harness"))
        .arg("--root")
        .arg(temp.path())
        .arg("mcp")
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    fn request(
        input: &mut impl Write,
        output: &mut impl BufRead,
        id: u64,
        method: &str,
        params: Value,
    ) -> Value {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        input.flush().unwrap();
        loop {
            let mut line = String::new();
            assert!(output.read_line(&mut line).unwrap() > 0);
            let value: Value = serde_json::from_str(&line).expect("stdout contains only JSON-RPC");
            if value["id"] == id {
                return value;
            }
        }
    }
    let init = request(
        &mut input,
        &mut output,
        1,
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"independent-native-test","version":"1"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "job-harness");
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    input.flush().unwrap();
    let list = request(&mut input, &mut output, 2, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let readonly = flags.contains(&"--read-only") || flags.contains(&"--query");
    let has = |name: &str| tools.iter().any(|t| t["name"] == name);
    assert_eq!(has("begin_mail_archive"), full);
    assert_eq!(has("begin_submission"), full);
    let restricted = flags.contains(&"--deny-external-actions");
    assert_eq!(
        has("execute_batch"),
        !readonly && !(restricted && flags.contains(&"inbox"))
    );
    assert_eq!(has("get_workspace"), !flags.contains(&"--toolsets"));
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for name in [
        "get_workspace",
        "execute_batch",
        "begin_submission",
        "query_batch",
        "inspect_tools",
    ] {
        assert_eq!(instructions.contains(name), has(name))
    }
    if flags.is_empty() {
        assert!(tools.len() < 25 && list.to_string().len() < 24000);
    }
    if flags.contains(&"notes") {
        assert!(has("list_notes") && !has("get_run"));
    }
    if flags.contains(&"--query") {
        assert!(has("get_run") && !has("list_notes"));
    }
    let mut id = 2;
    let mut call = |name: &str, args: Value| {
        id += 1;
        let response = request(
            &mut input,
            &mut output,
            id,
            "tools/call",
            json!({"name":name,"arguments":args}),
        );
        assert!(
            response["result"]["structuredContent"].is_object(),
            "{response}"
        );
        response["result"]["structuredContent"].clone()
    };
    let discovered = call("inspect_tools", json!({}));
    for row in discovered["data"]["tools"].as_array().unwrap() {
        if readonly {
            assert_eq!(row["read_only"], true)
        }
        if flags.contains(&"--deny-external-actions") {
            assert_ne!(row["name"], "approve_archive");
        }
    }
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema.get("anyOf").is_none() && schema.get("oneOf").is_none());
        assert!(tool["description"].as_str().unwrap().len() < 250, "{name}");
        for key in ["readOnlyHint", "destructiveHint", "openWorldHint"] {
            assert!(tool["annotations"][key].is_boolean())
        }
        if readonly {
            assert_eq!(tool["annotations"]["readOnlyHint"], true)
        }
        let mut args = sample(schema);
        match name {
            "query_batch" => {
                args = json!({"steps":[{"id":"one","tool":if flags.contains(&"notes"){"list_notes"}else if flags.contains(&"inbox"){"check_inbox"}else if flags.contains(&"applications"){"find_application"}else{"list_operations"},"arguments":{}}]})
            }
            "execute_batch" => {
                args = if flags.contains(&"applications") {
                    json!({"steps":[{"id":"one","tool":"rebuild_pipeline","arguments":{"idempotency_key":"batch"}}]})
                } else if flags.contains(&"inbox") {
                    json!({"steps":[{"id":"one","tool":"start_run","arguments":{"operation":"daily_update","scope":{},"user_request":"sample","idempotency_key":"batch"}}]})
                } else {
                    json!({"steps":[{"id":"one","tool":"save_note","arguments":{"text":"sample","source_kind":"personal_notes","idempotency_key":"batch"}}]})
                }
            }
            _ => {}
        }
        job_harness_core::contracts::validate(schema, &args).unwrap();
        if args.get("idempotency_key").is_some() {
            args["idempotency_key"] = json!(name);
        }
        let mut bad = args.clone();
        bad["unexpected"] = json!(true);
        let error = call(name, bad);
        assert_eq!(
            error["error"]["code"], "invalid_arguments",
            "{name}: {error}"
        );
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("unexpected")
        );
        let out = call(name, args);
        let expected = match name {
            "query_batch"
            | "execute_batch"
            | "list_operations"
            | "plan_workflow"
            | "find_application"
            | "suggest_meeting_times"
            | "get_approved_answer"
            | "start_run"
            | "list_events"
            | "reconcile_tracker"
            | "rebuild_pipeline"
            | "get_workspace"
            | "inspect_tools"
            | "search_workspace"
            | "review_queue"
            | "save_note"
            | "list_notes"
            | "build_context"
            | "check_workflow"
            | "check_inbox" => None,
            "read_record" | "read_artifact" => Some("path_denied"),
            "begin_submission" => Some("submit_replay_blocked"),
            "check_duplicate"
            | "get_packet"
            | "preview_packet"
            | "propose_note"
            | "review_note"
            | "accept_note"
            | "archive_note"
            | "save_artifact"
            | "screen_vacancies"
            | "get_company_research" => Some("invalid_arguments"),
            "get_run"
            | "finish_run"
            | "pause_run"
            | "resume_run"
            | "record_event"
            | "update_application"
            | "create_application"
            | "save_receipt"
            | "prepare_packet"
            | "reserve_submission"
            | "finish_submission"
            | "cancel_reservation"
            | "prepare_application"
            | "plan_adapter"
            | "record_adapter_result"
            | "record_mail_review"
            | "approve_archive"
            | "withdraw_archive"
            | "record_archive_outcome"
            | "reconcile_archive"
            | "begin_mail_archive"
            | "save_company_research"
            | "checkpoint_run" => Some("invalid_state"),
            _ => panic!("No MCP expectation for {name}"),
        };
        assert_eq!(out["schema_version"], 2);
        assert_eq!(out["ok"], expected.is_none(), "{name}: {out}");
        assert_eq!(out["error"]["code"].as_str(), expected, "{name}: {out}");
    }
    if full {
        let paged = call(
            "query_batch",
            json!({"steps":[{"id":"read","tool":"read_record","arguments":{"path":"applications/approved-answers.md","offset":999999}},{"id":"next","tool":"list_operations","arguments":{}}]}),
        );
        assert_eq!(paged["error"]["code"], "invalid_arguments");
        let large = "x".repeat(100_000);
        let error = call("get_workspace", json!({(large):true}));
        assert_eq!(error["error"]["code"], "invalid_arguments");
        assert!(error.to_string().len() < 1024);
        let out = call(
            "execute_batch",
            json!({"steps":[{"id":"a","tool":"rebuild_pipeline","arguments":{"idempotency_key":"never"}},{"id":"b","tool":"rebuild_pipeline","arguments":{"idempotency_key":"x","bad":0}}]}),
        );
        assert_eq!(out["error"]["code"], "invalid_arguments");
        assert!(
            call("list_events", json!({"idempotency_key":"never"}))["data"]
                .to_string()
                .find("never")
                .is_none()
        );
    }
    drop(input);
    let _ = child.kill();
    assert!(child.wait().is_ok());
}

#[test]
fn invalid_filters_say_what_to_use() {
    for (flags, expected) in [
        (
            ["--toolsets", "bogus"],
            "Choose from workspace, applications",
        ),
        (["--query", "?read_only=1"], "read_only=true"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        job_harness_core::workspace::initialize(temp.path()).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_job-harness"))
            .arg("--root")
            .arg(temp.path())
            .arg("mcp")
            .args(flags)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success());
        let text = [out.stdout, out.stderr].concat();
        let text = String::from_utf8(text).unwrap();
        assert!(text.contains(expected), "{text}");
    }
}

/// A server that is down must not take the MCP server with it.
#[cfg(unix)]
#[test]
fn a_remote_outage_still_initializes() {
    let temp = tempfile::tempdir().unwrap();
    // A copy outside the checkout, so development selection does not apply.
    let installed = temp.path().join("job-harness");
    std::fs::copy(env!("CARGO_BIN_EXE_job-harness"), &installed).unwrap();
    let started = std::time::Instant::now();
    let mut child = Command::new(&installed)
        .arg("mcp")
        .current_dir(temp.path())
        .env("HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.path())
        .env(
            "JOB_HARNESS_REMOTE_URL",
            format!("unix:{}/none.sock", temp.path().display()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"outage","version":"1"}}})).unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})
    )
    .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let init: Value = serde_json::from_str(&output.next().unwrap().unwrap()).unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "job-harness");
    let list: Value = serde_json::from_str(&output.next().unwrap().unwrap()).unwrap();
    assert!(list["result"]["tools"].as_array().unwrap().len() > 10);
    assert!(started.elapsed().as_secs() < 20);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_permission_change_updates_the_running_clients_tools() {
    let temp = tempfile::tempdir().unwrap();
    job_harness_core::workspace::initialize(temp.path()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_job-harness"))
        .arg("--root")
        .arg(temp.path())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    // Every message up to the response, so notifications are seen too.
    let mut send = |message: Value| {
        writeln!(input, "{message}").unwrap();
        let mut seen = vec![];
        while message.get("id").is_some() {
            let line: Value = serde_json::from_str(&output.next().unwrap().unwrap()).unwrap();
            let done = line["id"] == message["id"];
            seen.push(line);
            if done {
                break;
            }
        }
        seen
    };
    let init = send(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"permissions","version":"1"}}}),
    );
    let tools = &init[0]["result"]["capabilities"]["tools"];
    assert_eq!(tools["listChanged"], true, "{init:?}");
    send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let listed = |seen: Vec<Value>| seen[0].to_string().contains(r#""name":"begin_submission""#);
    assert!(!listed(send(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})
    )));
    let read = |id: u64| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"get_workspace","arguments":{}}});
    assert_eq!(send(read(3)).len(), 1, "nothing changed, nothing announced");
    let file = temp.path().join("config/career-ledger.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    config["permissions"]["auto_apply_portal"] = json!(true);
    std::fs::write(file, config.to_string()).unwrap();
    let seen = send(read(4));
    assert_eq!(seen[0]["method"], "notifications/tools/list_changed");
    assert!(listed(send(
        json!({"jsonrpc":"2.0","id":5,"method":"tools/list","params":{}})
    )));
    let _ = child.kill();
    let _ = child.wait();
}

// Exercise the handler with schema-valid synthetic inputs. Missing records and
// absent run IDs deliberately exercise domain errors without real side effects.
fn sample(schema: &Value) -> Value {
    if schema["pattern"] == "^[a-f0-9]{64}$" {
        return json!("a".repeat(64));
    }
    if let Some(first) = schema["enum"].get(0) {
        return first.clone();
    }
    if let Some(first) = schema["anyOf"].get(0) {
        return sample(first);
    }
    match schema["type"].as_str() {
        Some("object") => {
            let mut obj = json!({});
            for key in schema["required"].as_array().into_iter().flatten() {
                let k = key.as_str().unwrap();
                obj[k] = sample(&schema["properties"][k]);
            }
            obj
        }
        Some("array") => Value::Array(
            (0..schema["minItems"].as_u64().unwrap_or(0))
                .map(|_| sample(&schema["items"]))
                .collect(),
        ),
        Some("string") => json!("a".repeat(schema["minLength"].as_u64().unwrap_or(1) as usize)),
        Some("integer" | "number") => schema.get("minimum").cloned().unwrap_or(json!(1)),
        Some("boolean") => json!(false),
        _ => Value::Null,
    }
}
