use job_harness_protocol::mcp::McpServer;
use serde_json::{Value, json};

#[test]
fn a_prepared_packet_cv_lands_in_the_browser_upload_folder() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    harness_core::workspace::initialize(&root).unwrap();
    let pdf = include_bytes!("../../../examples/cv/example.pdf");
    std::fs::create_dir_all(root.join("output/tracks/ai")).unwrap();
    std::fs::write(root.join("output/tracks/ai/candidate-cv.pdf"), pdf).unwrap();
    let config_path = root.join("config/career-ledger.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["permissions"]["auto_apply_portal"] = json!(true);
    std::fs::write(&config_path, config.to_string()).unwrap();
    std::fs::write(root.join("applications/answers.json"), "{\"fixture\":true}").unwrap();
    let uploads = temp.path().join("uploads");
    std::fs::create_dir(&uploads).unwrap();
    let specs = Value::Object(harness_core::contracts::specs().clone());
    let server = McpServer::new(&root, "full", &specs)
        .unwrap()
        .with_uploads(Some(uploads.clone()));
    let ok = |name: &str, args: Value| {
        let out = server.invoke(name, &args);
        assert_eq!(out["ok"], true, "{name}: {out}");
        out
    };
    let run = ok(
        "start_run",
        json!({"operation":"apply","scope":{"sources":["employer"],"max_submissions":2,"dry_run":false},"user_request":"Synthetic upload staging check; no external submission","idempotency_key":"run"}),
    );
    let run_id = run["data"]["run_id"].clone();
    ok(
        "create_application",
        json!({"run_id":run_id,"record":"applications/example-engineer-123.md","company":"Example","role":"Engineer","vacancy_url":"https://jobs.example.invalid/example/123","source":"employer","posting_id":"123","fit_reason":"Fictional vacancy","evidence":["https://jobs.example.invalid/example/123"],"idempotency_key":"vacancy"}),
    );
    let args = json!({"run_id":run_id,"record":"applications/example-engineer-123.md","company":"Example","vacancy_url":"https://jobs.example.invalid/example/123","source":"employer","posting_id":"123","cv_path":"output/tracks/ai/candidate-cv.pdf","answers_path":"applications/answers.json","vacancy_text_unavailable":"Synthetic fixture without a written ad","job":{"salary":"unknown","location":"London, UK","work_arrangement":"remote","office_days_per_week":0},"channel":"portal","idempotency_key":"packet"});
    let prepared = ok("prepare_application", args.clone());
    let sha = prepared["data"]["packet"]["cv"]["sha256"].as_str().unwrap();
    let file = format!("{sha}/candidate-cv.pdf");
    assert_eq!(prepared["data"]["upload_file"], file);
    assert_eq!(std::fs::read(uploads.join(&file)).unwrap(), pdf);
    // A replay names the same file without rewriting it.
    assert_eq!(ok("prepare_application", args)["data"]["upload_file"], file);
    assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&uploads.join(sha)), 0o700);
        assert_eq!(mode(&uploads.join(&file)), 0o600);
    }
}

#[test]
fn staging_refuses_bytes_that_do_not_match_the_packet() {
    use base64::Engine as _;
    let temp = tempfile::tempdir().unwrap();
    let bytes = b"%PDF-1.7\nsynthetic\n";
    let sha = harness_core::domain::digest(bytes);
    let read = json!({"sha256":sha,"content_base64":base64::engine::general_purpose::STANDARD.encode(b"other")});
    let cv = json!({"sha256":sha,"original_path":"output/cv.pdf"});
    assert!(job_harness_protocol::mcp::stage_upload(temp.path(), &cv, &read).is_err());
    let hidden = json!({"sha256":sha,"original_path":"output/.cv.pdf"});
    let good = json!({"sha256":sha,"content_base64":base64::engine::general_purpose::STANDARD.encode(bytes)});
    assert!(job_harness_protocol::mcp::stage_upload(temp.path(), &hidden, &good).is_err());
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
}
