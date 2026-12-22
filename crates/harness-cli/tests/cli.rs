use serde_json::{Value, json};
use std::{
    path::Path,
    process::{Command, Output, Stdio},
};

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_job-harness"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env(
            "XDG_CONFIG_HOME",
            root.parent().unwrap().join("host-settings"),
        )
        .output()
        .unwrap()
}
fn output(out: Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("Invalid stdout: {}", String::from_utf8_lossy(&out.stdout)))
}

fn call(root: &Path, tool: &str, arguments: Value) -> Value {
    let input = root.parent().unwrap().join("tool-input.json");
    std::fs::write(&input, arguments.to_string()).unwrap();
    output(run(
        root,
        &["call", tool, "--input", input.to_str().unwrap()],
    ))
}

#[test]
fn imported_pdf_can_be_explicitly_selected_and_frozen_without_weakening_submit_guards() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let config_path = root.join("config/career-ledger.json");
    let initial_config = std::fs::read(&config_path).unwrap();
    let supplied = temp.path().join("Fictional résumé.PDF");
    let pdf = include_bytes!("../../../examples/cv/example.pdf");
    std::fs::write(&supplied, pdf).unwrap();
    let imported = output(run(
        &root,
        &["source", "import", "--input", supplied.to_str().unwrap()],
    ));
    assert_eq!(imported["ok"], true, "{imported}");
    assert_eq!(imported["data"]["primary_cv_changed"], false);
    assert_eq!(imported["data"]["facts_extracted"], false);
    assert_eq!(std::fs::read(&config_path).unwrap(), initial_config);
    let retained = imported["data"]["path"].as_str().unwrap();
    let provenance_path = root.join(imported["data"]["provenance_path"].as_str().unwrap());
    let provenance = std::fs::read(&provenance_path).unwrap();
    let mut config: Value = serde_json::from_slice(&initial_config).unwrap();
    config["primary_cv"] = json!(retained);
    config["permissions"]["auto_apply_portal"] = json!(true);
    std::fs::write(&config_path, config.to_string()).unwrap();
    let bootstrap = call(&root, "bootstrap", json!({"operation":"apply"}));
    assert_eq!(bootstrap["ok"], true, "{bootstrap}");
    assert_eq!(bootstrap["data"]["settings"]["primary_cv"], retained);
    assert!(
        bootstrap["data"]["configuration_issues"]
            .as_array()
            .unwrap()
            .iter()
            .all(|issue| issue["code"] != "missing_primary_cv")
    );
    assert_eq!(
        job_harness_core::workspace::validate(&root).unwrap()["primary_cv_present"],
        true
    );
    let run = call(
        &root,
        "start_run",
        json!({"operation":"apply","scope":{"sources":["employer"],"max_submissions":1,"dry_run":false},"user_request":"Synthetic internal reservation verification only; no external submission","idempotency_key":"import-run"}),
    );
    assert_eq!(run["ok"], true, "{run}");
    let run_id = run["data"]["run_id"].clone();
    let created = call(
        &root,
        "create_application",
        json!({"run_id":run_id,"record":"applications/example-engineer-123.md","company":"Example","role":"Engineer","vacancy_url":"https://jobs.example.invalid/example/123","source":"employer","posting_id":"123","fit_reason":"Fictional vacancy for a local fixture","evidence":["https://jobs.example.invalid/example/123"],"idempotency_key":"import-vacancy"}),
    );
    assert_eq!(created["ok"], true, "{created}");
    std::fs::write(root.join("applications/answers.json"), "{\"fixture\":true}").unwrap();
    let arguments = json!({"run_id":run_id,"record":"applications/example-engineer-123.md","company":"Example","vacancy_url":"https://jobs.example.invalid/example/123","source":"employer","posting_id":"123","cv_path":retained,"answers_path":"applications/answers.json","vacancy_text_unavailable":"Synthetic CLI fixture without a written ad","job":{"salary":"unknown","location":"London, UK","work_arrangement":"remote","office_days_per_week":0},"channel":"portal","idempotency_key":"import-packet"});
    let packet = call(&root, "prepare_packet", arguments.clone());
    assert_eq!(packet["ok"], true, "{packet}");
    let cv = &packet["data"]["packet"]["cv"];
    assert_eq!(cv["original_path"], retained);
    assert_eq!(cv["sha256"], imported["data"]["sha256"]);
    assert_eq!(
        std::fs::read(root.join(cv["path"].as_str().unwrap())).unwrap(),
        pdf
    );
    assert!(cv["path"].as_str().unwrap().ends_with(".pdf"));
    let replay = call(&root, "prepare_packet", arguments.clone());
    assert_eq!(replay["ok"], true, "{replay}");
    assert_eq!(replay["data"]["packet_id"], packet["data"]["packet_id"]);
    let state_before = job_harness_core::state::load(&root).unwrap();
    std::fs::write(root.join("sources/unimported.pdf"), pdf).unwrap();
    for denied in [
        "sources/unimported.pdf".to_owned(),
        format!(
            "sources/imports/{}/../../unimported.pdf",
            imported["data"]["sha256"].as_str().unwrap()
        ),
    ] {
        let mut denied_arguments = arguments.clone();
        denied_arguments["cv_path"] = json!(denied);
        denied_arguments["idempotency_key"] = json!(format!("deny:{denied}"));
        assert_eq!(
            call(&root, "prepare_packet", denied_arguments)["error"]["code"],
            "path_denied"
        );
    }
    #[cfg(unix)]
    {
        std::fs::remove_file(root.join(retained)).unwrap();
        std::os::unix::fs::symlink(&supplied, root.join(retained)).unwrap();
        assert_eq!(
            call(&root, "bootstrap", json!({"operation":"apply"}))["error"]["code"],
            "path_denied"
        );
        let mut denied_arguments = arguments.clone();
        denied_arguments["idempotency_key"] = json!("deny-outside-symlink");
        assert_eq!(
            call(&root, "prepare_packet", denied_arguments)["error"]["code"],
            "path_denied"
        );
        assert_eq!(std::fs::read(&supplied).unwrap(), pdf);
        std::fs::remove_file(root.join(retained)).unwrap();
        std::fs::write(root.join(retained), pdf).unwrap();
    }
    std::fs::write(root.join(retained), b"%PDF-1.7\nchanged original\n").unwrap();
    assert_eq!(
        call(&root, "bootstrap", json!({"operation":"apply"}))["error"]["code"],
        "artifact_changed"
    );
    assert_eq!(
        call(&root, "prepare_packet", arguments.clone())["error"]["code"],
        "artifact_changed"
    );
    assert_eq!(job_harness_core::state::load(&root).unwrap(), state_before);
    std::fs::write(root.join(retained), pdf).unwrap();
    let mut combined_arguments = arguments;
    combined_arguments["idempotency_key"] = json!("import-reserve");
    let reserved = call(&root, "prepare_application", combined_arguments.clone());
    assert_eq!(reserved["ok"], true, "{reserved}");
    let begin_arguments =
        json!({"attempt_id":reserved["data"]["attempt_id"],"idempotency_key":"import-begin"});
    assert_eq!(
        call(&root, "begin_submission", begin_arguments.clone())["data"]["ready_for_single_submit"],
        true
    );
    assert_eq!(
        call(&root, "begin_submission", begin_arguments)["data"]["ready_for_single_submit"],
        false
    );
    let unknown = call(
        &root,
        "finish_submission",
        json!({"attempt_id":reserved["data"]["attempt_id"],"outcome":"outcome_unknown","summary":"Synthetic lost response; no external submission occurred","evidence":[],"idempotency_key":"import-unknown"}),
    );
    assert_eq!(unknown["ok"], true, "{unknown}");
    combined_arguments["idempotency_key"] = json!("import-never-retry");
    assert_eq!(
        call(&root, "prepare_application", combined_arguments)["error"]["code"],
        "duplicate_blocked"
    );
    assert_eq!(std::fs::read(root.join(retained)).unwrap(), pdf);
    assert_eq!(std::fs::read(provenance_path).unwrap(), provenance);
}

#[test]
fn native_cli_keeps_compact_contract_and_workspace_outside_code() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("career");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let bootstrap = output(run(&root, &["call", "bootstrap"]));
    assert_eq!(bootstrap["schema_version"], 2);
    assert_eq!(bootstrap["ok"], true);
    let catalog = output(run(&root, &["schemas"]));
    assert_eq!(
        catalog.as_object().unwrap().len(),
        job_harness_core::contracts::specs().len()
    );
    let config = output(run(&root, &["connect", "mcp"]));
    assert_eq!(config["ok"], true);
    assert_eq!(
        config["data"]["args"],
        json!([
            "--root",
            root.canonicalize().unwrap(),
            "mcp",
            "--tool-profile",
            "focused"
        ])
    );
    assert!(
        Path::new(config["data"]["command"].as_str().unwrap())
            .file_stem()
            .is_some_and(|stem| stem == "job-harness")
    );
    let failed = run(&root, &["call", "unknown_tool"]);
    assert!(!failed.status.success());
    assert_eq!(output(failed)["error"]["code"], "unknown_tool");
}

#[test]
fn daily_check_is_read_only_composable_and_matches_the_engine() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("career");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let state_before = job_harness_core::state::load(&root).unwrap();
    let config_path = root.join("config/career-ledger.json");
    let config_before = std::fs::read(&config_path).unwrap();
    let args = json!({"offset":0,"limit":2});
    let expected = job_harness_core::Engine::open(&root)
        .unwrap()
        .call("daily_check", &args);
    assert_eq!(expected["ok"], true, "{expected}");
    let input_path = temp.path().join("daily-check.json");
    std::fs::write(&input_path, args.to_string()).unwrap();
    let checked = output(run(
        &root,
        &[
            "daily",
            "check",
            "--input",
            input_path.to_str().unwrap(),
            "--limit",
            "2",
        ],
    ));
    assert_eq!(checked["ok"], true, "{checked}");
    assert_eq!(checked["schema_version"], 2);
    assert_eq!(checked["data"], expected["data"]);
    assert_eq!(job_harness_core::state::load(&root).unwrap(), state_before);
    assert_eq!(std::fs::read(&config_path).unwrap(), config_before);
    let conflict = run(
        &root,
        &[
            "daily",
            "check",
            "--input",
            input_path.to_str().unwrap(),
            "--limit",
            "3",
        ],
    );
    assert!(!conflict.status.success());
    assert_eq!(output(conflict)["error"]["code"], "invalid_arguments");
    assert_eq!(job_harness_core::state::load(&root).unwrap(), state_before);
}

#[test]
fn daily_update_requires_explicit_valid_input_and_preserves_state_on_failure() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("career");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let before = job_harness_core::state::load(&root).unwrap();
    let empty = run(&root, &["daily", "update"]);
    assert!(!empty.status.success());
    assert_eq!(output(empty)["error"]["code"], "invalid_arguments");
    let file = temp.path().join("bad-daily.json");
    std::fs::write(&file, "[]").unwrap();
    let malformed = run(
        &root,
        &["daily", "update", "--input", file.to_str().unwrap()],
    );
    assert!(!malformed.status.success());
    assert_eq!(output(malformed)["error"]["code"], "invalid_arguments");
    assert_eq!(job_harness_core::state::load(&root).unwrap(), before);
}

#[test]
fn daily_check_accepts_inline_host_observations_without_persisting_them() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("career");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let before = job_harness_core::state::load(&root).unwrap();
    let receipts = root.join("applications/operations/receipts");
    let receipt_count = receipts.read_dir().unwrap().count();
    let snapshot: Value = serde_json::from_str(include_str!(
        "../../../examples/daily-review/observations.json"
    ))
    .unwrap();
    let file = temp.path().join("inline-check.json");
    let mut args = json!({"mail_observations":snapshot});
    std::fs::write(&file, args.to_string()).unwrap();
    let checked = output(run(
        &root,
        &["daily", "check", "--input", file.to_str().unwrap()],
    ));
    assert_eq!(checked["ok"], true, "{checked}");
    assert_eq!(
        checked["data"]["observations"]["source_state"],
        "supplied_inline"
    );
    assert_eq!(checked["data"]["observations"]["live_checked"], false);
    assert_eq!(
        checked["data"]["communications"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        checked["data"]["archive_plan"]["actions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        checked["data"]["attention"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["message_id"] == "recruiter-1")
    );
    assert_eq!(job_harness_core::state::load(&root).unwrap(), before);
    assert_eq!(receipts.read_dir().unwrap().count(), receipt_count);
    args["mail_observations"]["items"][0]["text"] = json!("Changed supplied text");
    std::fs::write(&file, args.to_string()).unwrap();
    let corrupted = run(
        &root,
        &["daily", "check", "--input", file.to_str().unwrap()],
    );
    assert!(!corrupted.status.success());
    assert_eq!(output(corrupted)["error"]["code"], "artifact_changed");
    assert_eq!(job_harness_core::state::load(&root).unwrap(), before);
    assert_eq!(receipts.read_dir().unwrap().count(), receipt_count);
}

#[test]
fn host_default_roundtrip_and_invalid_input_are_json() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let installed = temp.path().join(if cfg!(windows) {
        "installed.exe"
    } else {
        "installed"
    });
    std::fs::copy(env!("CARGO_BIN_EXE_job-harness"), &installed).unwrap();
    let configured = Command::new(&installed)
        .current_dir(temp.path())
        .args(["configure", "--workspace", root.to_str().unwrap()])
        .env("XDG_CONFIG_HOME", temp.path().join("host-settings"))
        .output()
        .unwrap();
    assert_eq!(output(configured)["ok"], true);
    let default = Command::new(&installed)
        .current_dir(temp.path())
        .args(["call", "bootstrap"])
        .env("XDG_CONFIG_HOME", temp.path().join("host-settings"))
        .env_remove("JOB_HARNESS_WORKSPACE")
        .output()
        .unwrap();
    assert_eq!(output(default)["ok"], true);
    let bad = temp.path().join("bad.json");
    std::fs::write(&bad, "[]").unwrap();
    let result = run(
        &root,
        &["call", "bootstrap", "--input", bad.to_str().unwrap()],
    );
    assert!(!result.status.success());
    assert_eq!(output(result)["error"]["code"], "invalid_arguments");
}

#[test]
fn source_default_ignores_live_environment_and_saved_settings() {
    let temp = tempfile::tempdir().unwrap();
    let personal = temp.path().join("fictional-personal");
    assert_eq!(output(run(&personal, &["init"]))["ok"], true);
    let before = job_harness_core::state::load(&personal).unwrap();
    let settings = temp.path().join("host-settings/job-harness/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let settings_bytes = json!({"schema_version":1,"workspace":personal}).to_string();
    std::fs::write(&settings, &settings_bytes).unwrap();
    let selected = job_harness::host::resolve(None).unwrap();
    assert_ne!(selected, personal);
    let result = Command::new(env!("CARGO_BIN_EXE_job-harness"))
        .args(["call", "bootstrap"])
        .current_dir(temp.path())
        .env("JOB_HARNESS_WORKSPACE", &personal)
        .env("XDG_CONFIG_HOME", temp.path().join("host-settings"))
        .output()
        .unwrap();
    let value = output(result);
    if value["ok"] == true {
        assert_eq!(
            value["data"]["ledger"],
            json!(selected.canonicalize().unwrap())
        );
    } else {
        // A missing or unmigrated development fixture must fail, never fall back to the live one.
        assert!(
            ["invalid_arguments", "missing_resource", "invalid_state"]
                .contains(&value["error"]["code"].as_str().unwrap())
        );
    }
    assert_eq!(job_harness_core::state::load(&personal).unwrap(), before);
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), settings_bytes);
    let installed = temp.path().join(if cfg!(windows) {
        "copied.exe"
    } else {
        "copied"
    });
    std::fs::copy(env!("CARGO_BIN_EXE_job-harness"), &installed).unwrap();
    let in_checkout = Command::new(installed)
        .current_dir(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap(),
        )
        .args(["call", "bootstrap"])
        .env("JOB_HARNESS_WORKSPACE", &personal)
        .env("XDG_CONFIG_HOME", temp.path().join("host-settings"))
        .output()
        .unwrap();
    let value = output(in_checkout);
    if value["ok"] == true {
        assert_ne!(value["data"]["ledger"], json!(personal));
    } else {
        assert!(
            ["invalid_arguments", "missing_resource", "invalid_state"]
                .contains(&value["error"]["code"].as_str().unwrap())
        );
    }
    assert_eq!(job_harness_core::state::load(&personal).unwrap(), before);
    assert_eq!(
        job_harness::host::resolve(Some(personal.clone())).unwrap(),
        personal.canonicalize().unwrap()
    );
}

#[test]
fn notes_cli_preserves_original_and_pipeline_check_has_no_events() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let original = temp.path().join("supplied.md");
    let text = "# Supplied notes\nA candidate supplied an example; dates are unknown.\n";
    std::fs::write(&original, text).unwrap();
    let imported = output(run(
        &root,
        &[
            "notes",
            "import",
            "--input",
            original.to_str().unwrap(),
            "--key",
            "notes-cli-fixture",
        ],
    ));
    assert_eq!(imported["ok"], true);
    let id = imported["data"]["note_id"].as_str().unwrap();
    let review = output(run(&root, &["notes", "review", id, "--include-original"]));
    assert_eq!(review["data"]["original"]["text"], text);
    assert_eq!(output(run(&root, &["pipeline"]))["ok"], true);
    let before = job_harness_core::state::load(&root).unwrap();
    assert_eq!(output(run(&root, &["pipeline", "--check"]))["ok"], true);
    assert_eq!(job_harness_core::state::load(&root).unwrap(), before);
    let models = Command::new(env!("CARGO_BIN_EXE_job-harness"))
        .args(["context", "models"])
        .env_remove("JOB_HARNESS_WORKSPACE")
        .env("HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.path().join("unconfigured-host"))
        .output()
        .unwrap();
    assert_eq!(output(models)["ok"], true);
}

#[test]
fn presentation_cli_preserves_supplied_sources_and_keeps_templates_fact_free() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let source = temp.path().join("supplied.txt");
    std::fs::write(&source, "A supplied example.\nUnselected detail.\n").unwrap();
    let imported = output(run(
        &root,
        &["source", "import", "--input", source.to_str().unwrap()],
    ));
    assert_eq!(imported["ok"], true);
    let template = output(run(
        &temp.path().join("not-initialized"),
        &["document", "template", "--kind", "interview_story"],
    ));
    assert_eq!(template["status"], "draft");
    assert_eq!(template["sections"][0]["text"], "");
    assert!(!temp.path().join("not-initialized").exists());
    let selection = json!({"schema_version":1,"title":"Supplied example","status":"draft","sections":[{"heading":"Story","text":"A supplied example.","citations":[{"path":imported["data"]["path"],"sha256":imported["data"]["sha256"],"start_line":1,"end_line":1}]}]});
    let input = temp.path().join("selection.json");
    std::fs::write(&input, selection.to_string()).unwrap();
    let rendered = output(run(
        &root,
        &[
            "document",
            "render",
            "--input",
            input.to_str().unwrap(),
            "--output",
            "output/story.md",
        ],
    ));
    assert_eq!(rendered["ok"], true);
    assert_eq!(rendered["data"]["citations_checked"], 1);
    let bytes = std::fs::read_to_string(root.join("output/story.md")).unwrap();
    assert!(bytes.contains("A supplied example."));
    assert!(!bytes.contains("Unselected detail."));
    assert_eq!(
        output(run(&root, &["workspace", "outcomes"]))["data"]["counts"]["total"],
        0
    );
    let human = run(&root, &["status"]);
    assert!(human.status.success());
    assert!(
        String::from_utf8(human.stdout)
            .unwrap()
            .contains("Job Harness · Workspace")
    );
    assert_eq!(
        output(run(&root, &["status", "--json"]))["data"]["health"]["records"],
        0
    );
}

#[cfg(windows)]
#[test]
fn windows_host_settings_use_appdata_and_preserve_drive_paths_with_spaces() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("career workspace with spaces");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let appdata = temp.path().join("Host Settings");
    let installed = temp.path().join("installed.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_job-harness"), &installed).unwrap();
    let configured = Command::new(&installed)
        .current_dir(temp.path())
        .args(["configure", "--workspace"])
        .arg(&root)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .env("APPDATA", &appdata)
        .output()
        .unwrap();
    assert_eq!(output(configured)["ok"], true);
    assert!(appdata.join("job-harness/settings.json").is_file());
    let selected = Command::new(&installed)
        .current_dir(temp.path())
        .args(["call", "bootstrap"])
        .env_remove("JOB_HARNESS_WORKSPACE")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .env("APPDATA", &appdata)
        .output()
        .unwrap();
    assert_eq!(
        output(selected)["data"]["ledger"],
        serde_json::json!(root.canonicalize().unwrap())
    );
}

#[test]
fn a_workspace_pin_refuses_a_copied_ledger() {
    let temp = tempfile::tempdir().unwrap();
    let pinned = temp.path().join("workspace");
    let copy = temp.path().join("copy");
    assert_eq!(output(run(&pinned, &["init"]))["ok"], true);
    assert_eq!(output(run(&copy, &["init"]))["ok"], true);
    let pin = temp.path().join("allowed-workspaces");
    std::fs::write(&pin, format!("{}\n", pinned.display())).unwrap();
    let input = temp.path().join("tool-input.json");
    std::fs::write(&input, "{}").unwrap();
    let pinned_run = |root: &Path, pin: &Path, args: &[&str]| {
        output(
            Command::new(env!("CARGO_BIN_EXE_job-harness"))
                .arg("--root")
                .arg(root)
                .args(args)
                .env("XDG_CONFIG_HOME", temp.path().join("host-settings"))
                .env("JOB_HARNESS_WORKSPACE_PIN", pin)
                .output()
                .unwrap(),
        )
    };
    let bootstrap = ["call", "bootstrap", "--input", input.to_str().unwrap()];
    assert_eq!(pinned_run(&pinned, &pin, &bootstrap)["ok"], true);
    // Every command that opens a workspace honours the pin, not only tool calls.
    let bundle = temp.path().join("copy.jhb");
    for args in [
        &bootstrap[..],
        &["workspace", "search", "anything"],
        &["workspace", "overview"],
        &["workspace", "export", "--output", bundle.to_str().unwrap()],
        &["pipeline", "--check"],
        &["status", "--json"],
        &["sync"],
    ] {
        let refused = pinned_run(&copy, &pin, args);
        assert_eq!(
            refused["error"]["code"], "workspace_not_pinned",
            "{args:?}: {refused}"
        );
    }
    assert!(!bundle.exists());
    // A pin named in the environment must exist; a typo does not open everything.
    let missing = pinned_run(&pinned, &temp.path().join("no-such-pin"), &bootstrap);
    assert_eq!(
        missing["error"]["code"], "workspace_not_pinned",
        "{missing}"
    );
}

#[test]
fn sync_keeps_a_configured_name_and_fills_in_only_the_missing_email() {
    let temp = tempfile::tempdir().unwrap();
    let (remote, root) = (
        temp.path().join("remote.git"),
        temp.path().join("workspace"),
    );
    let empty = temp.path().join("empty-gitconfig");
    std::fs::write(&empty, "").unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", &empty)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(
        temp.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    git(&root, &["init", "-q"]);
    git(&root, &["config", "user.name", "Ledger Owner"]);
    git(
        &root,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(
        &root,
        &[
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "start",
        ],
    );
    git(&root, &["push", "-q", "-u", "origin", "HEAD"]);
    let synced = Command::new(env!("CARGO_BIN_EXE_job-harness"))
        .arg("--root")
        .arg(&root)
        .arg("sync")
        .env("XDG_CONFIG_HOME", temp.path().join("host-settings"))
        .env("GIT_CONFIG_GLOBAL", &empty)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    let synced = output(synced);
    assert_eq!(synced["data"]["committed"], true, "{synced}");
    assert_eq!(
        git(&root, &["log", "-1", "--format=%an <%ae>"]),
        "Ledger Owner <job-harness@localhost>"
    );
}

#[test]
fn configure_remote_takes_only_a_socket() {
    let temp = tempfile::tempdir().unwrap();
    let refused = output(
        Command::new(env!("CARGO_BIN_EXE_job-harness"))
            .args(["configure", "--remote", "http://127.0.0.1:9"])
            .env("XDG_CONFIG_HOME", temp.path().join("host-settings"))
            .output()
            .unwrap(),
    );
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unix:PATH"),
        "{refused}"
    );
}

#[test]
fn a_closed_stdout_ends_quietly() {
    // More output than a pipe holds, to a reader that has already gone.
    let mut child = Command::new(env!("CARGO_BIN_EXE_job-harness"))
        .arg("schemas")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{:?} {stderr}", out.status);
    assert!(!stderr.contains("panicked"), "{stderr}");
}

/// The bot calls `jh serve` as itself; only the owner's login opens a window for the
/// chat session it is in, and gated mail runs only inside it.
#[cfg(unix)]
#[test]
fn gated_mail_runs_only_when_the_owner_approves_the_ask() {
    use std::os::unix::fs::MetadataExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let installed = temp.path().join("installed");
    std::fs::copy(env!("CARGO_BIN_EXE_job-harness"), &installed).unwrap();
    let jh = |args: &[&str], env: &[(&str, &str)]| {
        let mut command = Command::new(&installed);
        command
            .current_dir(temp.path())
            .args(args)
            .env("XDG_CONFIG_HOME", temp.path().join("server-config"))
            .env_remove("SSH_ORIGINAL_COMMAND")
            .env_remove("HERMES_SESSION_ID")
            .env_remove("JOB_HARNESS_SESSION");
        for (key, value) in env {
            command.env(key, value);
        }
        output(command.output().unwrap())
    };
    let connected = jh(
        &[
            "mail",
            "connect",
            "--account",
            "owner@example.invalid",
            "--dry-run",
        ],
        &[],
    );
    assert_eq!(connected["ok"], true, "{connected}");
    let (serve_sock, owner_sock) = (temp.path().join("s.sock"), temp.path().join("o.sock"));
    let me = std::fs::metadata(temp.path()).unwrap().uid().to_string();
    let mut server = Command::new(&installed)
        .current_dir(temp.path())
        .args(["--root", root.to_str().unwrap(), "serve", "--bind"])
        .arg(format!("unix:{}", serve_sock.display()))
        .args([
            "--owner",
            &me,
            "--owner-socket",
            owner_sock.to_str().unwrap(),
        ])
        .env("XDG_CONFIG_HOME", temp.path().join("server-config"))
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if owner_sock.exists() && serve_sock.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let remote = format!("unix:{}", serve_sock.display());
    let send = r#"{"action":"gmail.send","idempotency_key":"k1","input":{"to":["a@example.invalid"],"subject":"Hi","body":"hi"}}"#;
    let bot = || {
        jh(
            &["call", "mail", "--input", send],
            &[("JOB_HARNESS_REMOTE_URL", &remote)],
        )
    };
    // The agent (a cron run, a chat, a terminal: all the same) only asks: drafted.
    let asked = bot();
    assert_eq!(asked["error"]["code"], "needs_owner", "{asked}");
    assert_eq!(asked["data"]["drafted"]["path"], "tools.google.gmail.draft");
    let ask = asked["data"]["ask"].as_str().unwrap().to_owned();
    // The owner's forced command lists it with what it would send, and approves it.
    let owner = owner_sock.to_str().unwrap();
    let pending = jh(
        &["presence", "--socket", owner],
        &[("SSH_ORIGINAL_COMMAND", "pending")],
    );
    let preview = pending["data"]["asks"][0]["preview"].as_str().unwrap();
    assert!(preview.contains("To: a@example.invalid"), "{pending}");
    let evil = jh(
        &["presence", "--socket", owner],
        &[("SSH_ORIGINAL_COMMAND", &format!("approve {ask}; sh"))],
    );
    assert_eq!(evil["ok"], false, "{evil}");
    let sent = jh(
        &["presence", "--socket", owner],
        &[("SSH_ORIGINAL_COMMAND", &format!("approve {ask}"))],
    );
    assert_eq!(sent["ok"], true, "{sent}");
    assert_eq!(sent["data"]["result"]["path"], "tools.google.gmail.send");
    // The agent's retry learns the outcome and sends nothing more.
    assert_eq!(bot()["data"]["replayed"], true);
    let again = jh(&["presence", "--socket", owner, "approve", &ask], &[]);
    assert_eq!(again["error"]["code"], "not_found", "{again}");
    // What the owner typed in a chat, relayed by their login, sends once with no click.
    let typed = "c2VuZCBhIGhpIHRvIGFAZXhhbXBsZS5pbnZhbGlk"; // "send a hi to a@example.invalid"
    let heard = jh(
        &["presence", "--socket", owner],
        &[("SSH_ORIGINAL_COMMAND", &format!("said acp-1 {typed}"))],
    );
    assert_eq!(heard["ok"], true, "{heard}");
    let in_chat = |key: &str| {
        jh(
            &["call", "mail", "--input", &send.replace("k1", key)],
            &[
                ("JOB_HARNESS_REMOTE_URL", &remote),
                ("HERMES_SESSION_ID", "acp-1"),
            ],
        )
    };
    let sent = in_chat("k2");
    assert_eq!(sent["ok"], true, "{sent}");
    // The same message, replayed for another send, only asks.
    let replayed = in_chat("k3");
    assert_eq!(replayed["error"]["code"], "needs_owner", "{replayed}");
    server.kill().unwrap();
    let _ = server.wait();
    // Every gated attempt is in the ledger.
    let events = output(run(
        &root,
        &["call", "list_events", "--input", r#"{"limit":50}"#],
    ));
    let summaries: Vec<&str> = events["data"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["tool"] == "mail_gate")
        .map(|e| e["summary"].as_str().unwrap())
        .collect();
    assert_eq!(summaries.len(), 6, "{summaries:?}");
    assert!(
        summaries
            .iter()
            .any(|s| s.starts_with("asked in chat: \"send a hi to a@example.invalid\", begun"))
    );
    assert!(
        summaries
            .iter()
            .any(|s| s.starts_with("asked: gmail.send To: a@example.invalid"))
    );
    assert!(summaries.iter().any(|s| s.starts_with("done: gmail.send")));
}

/// #72: a CAPTCHA never parks a run. The verification handoff is refused before Relay,
/// the role is set aside with its URL, and the next role applies with no human input.
#[cfg(unix)]
#[test]
fn captcha_is_set_aside_and_the_run_applies_to_the_next_role() {
    use std::io::{BufRead, Write};
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    assert_eq!(output(run(&root, &["init"]))["ok"], true);
    let supplied = temp.path().join("cv.pdf");
    std::fs::write(
        &supplied,
        include_bytes!("../../../examples/cv/example.pdf"),
    )
    .unwrap();
    let imported = output(run(
        &root,
        &["source", "import", "--input", supplied.to_str().unwrap()],
    ));
    let cv = imported["data"]["path"].as_str().unwrap().to_owned();
    let config_path = root.join("config/career-ledger.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["primary_cv"] = json!(cv);
    config["permissions"]["auto_apply_portal"] = json!(true);
    std::fs::write(&config_path, config.to_string()).unwrap();
    std::fs::write(root.join("applications/answers.json"), "{\"fixture\":true}").unwrap();
    let run_id = call(
        &root,
        "start_run",
        json!({"operation":"apply","scope":{"sources":["employer"],"max_submissions":1,"dry_run":false},"user_request":"Synthetic batch; no external submission","idempotency_key":"batch"}),
    )["data"]["run_id"]
        .clone();
    let prepare = |name: &str| {
        let record = format!("applications/{name}-engineer-1.md");
        let url = format!("https://jobs.example.invalid/{name}/1");
        let created = call(
            &root,
            "create_application",
            json!({"run_id":run_id,"record":record,"company":name,"role":"Engineer","vacancy_url":url,"source":"employer","posting_id":"1","fit_reason":"Fictional fixture","evidence":[url],"idempotency_key":format!("{name}-create")}),
        );
        assert_eq!(created["ok"], true, "{created}");
        let prepared = call(
            &root,
            "prepare_application",
            json!({"run_id":run_id,"record":record,"company":name,"vacancy_url":url,"source":"employer","posting_id":"1","cv_path":cv,"answers_path":"applications/answers.json","vacancy_text_unavailable":"Synthetic fixture","job":{"salary":"unknown","location":"London, UK","work_arrangement":"remote","office_days_per_week":0},"channel":"portal","idempotency_key":format!("{name}-prepare")}),
        );
        (record, prepared)
    };
    let (first, prepared) = prepare("alpha");
    assert_eq!(prepared["ok"], true, "{prepared}");

    // The agent asks to wait on a CAPTCHA. A stand-in Relay echoes whatever reaches it.
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let relay = bin.join("browser-relay");
    std::fs::write(
        &relay,
        "#!/bin/sh\nwhile read -r line; do printf '{\"id\":\"relay\",\"got\":%s}\\n' \"$line\"; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&relay, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_job-harness"))
        .args(["--root", root.to_str().unwrap(), "browser", "mcp"])
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"browser_handoff","arguments":{"epoch":"e","purpose":"verification","wait":true}}})).unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"browser_status","arguments":{}}})).unwrap();
    // Relay's names since #59.
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"hand_off","arguments":{"epoch":"e","purpose":"verification"}}})).unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_status","arguments":{}}})).unwrap();
    drop(stdin);
    let lines: Vec<Value> = std::io::BufReader::new(mcp.stdout.take().unwrap())
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect();
    assert!(mcp.wait().unwrap().success());
    for id in [1, 3] {
        let refused = lines.iter().find(|l| l["id"] == id).unwrap();
        assert_eq!(refused["result"]["isError"], true);
        assert!(
            lines.iter().all(|l| l["got"]["id"] != id),
            "Relay never sees it"
        );
    }
    for id in [2, 4] {
        assert!(
            lines.iter().any(|l| l["got"]["id"] == id),
            "other calls pass"
        );
    }

    // Set aside as told: the reservation is freed and the role queued with its URL.
    let blocked = "https://jobs.example.invalid/alpha/1/apply?step=verify";
    let aside = call(
        &root,
        "update_application",
        json!({"run_id":run_id,"record":first,"tracking":{"blocked":"captcha","blocked_url":blocked,"next_action":"Clear the CAPTCHA, then reconcile and apply"},"summary":"CAPTCHA on submit page; set aside","evidence":[blocked],"idempotency_key":"alpha-aside"}),
    );
    assert_eq!(aside["ok"], true, "{aside}");
    assert_eq!(
        aside["data"]["released_reservations"],
        json!([prepared["data"]["attempt_id"]])
    );
    let queue = call(&root, "review_queue", json!({}));
    let item = queue["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "captcha_blocked")
        .cloned()
        .unwrap_or_else(|| panic!("{queue}"));
    assert_eq!(item["blocked_url"], blocked);
    assert_eq!(item["record_path"], first);
    assert_eq!(queue["data"]["counts"]["captcha_blocked"], 1);

    // The next role applies under the same one-submission cap, with no human step.
    let (_, next) = prepare("beta");
    assert_eq!(next["ok"], true, "{next}");
    let begun = call(
        &root,
        "begin_submission",
        json!({"attempt_id":next["data"]["attempt_id"],"idempotency_key":"beta-begin"}),
    );
    assert_eq!(begun["data"]["ready_for_single_submit"], true, "{begun}");

    // A CAPTCHA after Submit keeps the outcome unknown until it is reconciled.
    let early = call(
        &root,
        "update_application",
        json!({"run_id":run_id,"record":"applications/beta-engineer-1.md","tracking":{"blocked":"captcha","blocked_url":blocked},"summary":"CAPTCHA after submit","evidence":[blocked],"idempotency_key":"beta-aside"}),
    );
    assert_eq!(early["error"]["code"], "invalid_state", "{early}");
    let pipeline = std::fs::read_to_string(root.join("applications/pipeline.md")).unwrap();
    assert!(pipeline.contains("## Do later: CAPTCHA") && pipeline.contains(blocked));
    let cleared = call(
        &root,
        "update_application",
        json!({"run_id":run_id,"record":first,"tracking":{"blocked":null},"summary":"CAPTCHA cleared","evidence":[blocked],"idempotency_key":"alpha-clear"}),
    );
    assert!(
        cleared["data"]["tracking"].get("blocked_url").is_none(),
        "{cleared}"
    );
}

#[cfg(unix)]
#[test]
fn watch_open_shows_each_pause_and_keeps_watching() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let views = temp.path().join("views");
    let event = |mode: &str| {
        format!(
            r#"{{"method":"notifications/events/event","params":{{"name":"browser.control","data":{{"mode":"{mode}","purpose":"authentication"}}}}}}"#
        )
    };
    // A stand-in Relay: mcp pauses twice, resumes between, then disconnects; view logs its arguments.
    std::fs::write(
        bin.join("browser-relay"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = view ]; then echo \"$@\" >> '{}'; exit 0; fi\nread -r line\nfor e in '{}' '{}' '{}'; do echo \"$e\"; sleep 0.3; done\n",
            views.display(),
            event("paused"),
            event("agent"),
            event("paused"),
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        bin.join("browser-relay"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let out = Command::new(env!("CARGO_BIN_EXE_job-harness"))
        .args(["browser", "watch", "--run-id", "t", "--open"])
        .env("PATH", path)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "watch ends only on disconnect");
    assert_eq!(stdout.matches("Sign-in requested").count(), 2, "{stdout}");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let views = std::fs::read_to_string(views).unwrap();
    assert_eq!(views.lines().count(), 2, "{views}");
    assert!(
        views
            .lines()
            .all(|l| l.starts_with("view --session ") && l.ends_with("--exit-on-close"))
    );
}

#[cfg(unix)]
#[test]
fn a_pinned_browser_is_what_agents_get_and_nothing_else_follows_it() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    // A stand-in Relay that reports which browser it was asked for.
    std::fs::write(bin.join("browser-relay"), "#!/bin/sh\necho \"$@\"\n").unwrap();
    std::fs::set_permissions(
        bin.join("browser-relay"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let jh = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_job-harness"))
            .arg("browser")
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path().join("config"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        )
    };
    // A source build keeps the pin beside its development settings, so start clean.
    jh(&["pin"]);
    assert_eq!(jh(&["mcp"]).1, "mcp --session jobs");
    assert_eq!(
        jh(&["pin", "--browser", "mac-chrome"]).1,
        r#"{"pinned":"mac-chrome"}"#
    );
    assert_eq!(jh(&["mcp"]).1, "mcp --session mac-chrome");
    assert_eq!(jh(&["mcp", "--run-id", "t"]).1, "mcp --session jobs-t");
    assert_eq!(
        jh(&["mcp", "--browser", "desk-jobs"]).1,
        "mcp --session desk-jobs"
    );
    // Only an agent's own route follows the pin: never serve, status or a remote host.
    assert_eq!(jh(&["status"]).1, "status --session jobs");
    assert!(
        jh(&["mcp", "--ssh", "desk"])
            .1
            .starts_with("mcp --session jobs ")
    );
    assert!(!jh(&["pin", "--browser", "../escape"]).0);
    assert!(!jh(&["mcp", "--browser", "a", "--run-id", "t"]).0);
    assert_eq!(jh(&["pin"]).1, r#"{"pinned":null}"#);
    assert_eq!(jh(&["mcp"]).1, "mcp --session jobs");
}

#[cfg(unix)]
#[test]
fn each_browser_route_names_its_agent_and_keeps_one_already_set() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    // A stand-in Relay that reports the agent it was launched for.
    std::fs::write(
        bin.join("browser-relay"),
        "#!/bin/sh\necho \"${BROWSER_RELAY_AGENT:-none} $1\"\n",
    )
    .unwrap();
    std::fs::set_permissions(
        bin.join("browser-relay"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let jh = |args: &[&str], agent: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_job-harness"));
        cmd.arg("browser")
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path().join("config"))
            .env_remove("BROWSER_RELAY_AGENT")
            .stdin(Stdio::null());
        if let Some(agent) = agent {
            cmd.env("BROWSER_RELAY_AGENT", agent);
        }
        let out = cmd.output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    jh(&["pin"], None);
    assert_eq!(jh(&["mcp"], None), "job-harness mcp");
    assert_eq!(jh(&["status"], None), "job-harness-watch status");
    assert_eq!(jh(&["view", "--no-open"], None), "none view");
    assert_eq!(jh(&["mcp"], Some("desk-claude")), "desk-claude mcp");
    assert_eq!(jh(&["status"], Some("desk-claude")), "desk-claude status");
}

#[cfg(unix)]
#[test]
fn agents_always_run_relay_with_the_workflow_handoff_limit() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let relay = bin.join("browser-relay");
    std::fs::write(
        &relay,
        "#!/bin/sh\necho \"${BROWSER_RELAY_WORKFLOW_HANDOFFS-unset}\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&relay, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A wider limit in the caller's environment never reaches Relay.
    for set in [None, Some("authentication,verification,question")] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_job-harness"));
        cmd.args(["browser", "mcp"])
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path().join("config"))
            .env_remove("BROWSER_RELAY_WORKFLOW_HANDOFFS")
            .stdin(Stdio::null());
        if let Some(set) = set {
            cmd.env("BROWSER_RELAY_WORKFLOW_HANDOFFS", set);
        }
        let out = cmd.output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "authentication,question"
        );
    }
}
