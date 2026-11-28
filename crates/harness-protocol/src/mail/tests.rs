use super::*;

struct Fixture {
    _dir: tempfile::TempDir,
    mail: Mail,
    windows: Windows,
    engine: Arc<Engine>,
}

/// A ledger and a dry-run mail connection (no network), or none.
fn fixture(connected: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let ledger = dir.path().join("ledger");
    harness_core::workspace::initialize(&ledger).unwrap();
    let path = dir.path().join("config/mail.json");
    if connected {
        let config = Config {
            schema_version: 1,
            provider: "dry-run".into(),
            account: "owner@example.invalid".into(),
            mcp_url: None,
            token_endpoint: None,
            client_id: None,
            refresh_token: None,
        };
        save(&path, &config).unwrap();
    }
    let engine = Arc::new(Engine::open(&ledger).unwrap());
    let windows = Windows::default();
    Fixture {
        mail: Mail::new(path, engine.clone(), windows.clone()),
        _dir: dir,
        windows,
        engine,
    }
}

fn send(session: &str, key: &str) -> Value {
    json!({"action":"gmail.send","session":session,"idempotency_key":key,
        "input":{"to":["someone@example.invalid"],"subject":"Hi","body":"Hello","account":"other@example.invalid"}})
}

fn audit(f: &Fixture) -> Vec<Value> {
    let listed = f.engine.call("list_events", &json!({"limit":50}));
    listed["data"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["tool"] == AUDIT)
        .cloned()
        .collect()
}

#[tokio::test]
async fn unattended_send_is_drafted_and_needs_the_owner() {
    let f = fixture(true);
    // A cron run or a phone chat: no owner window for its session.
    let out = f.mail.call(&send("cron-123", "k1")).await;
    assert_eq!(out["ok"], false, "{out}");
    assert_eq!(out["error"]["code"], "needs_owner");
    assert_eq!(out["data"]["drafted"]["path"], "tools.google.gmail.draft");
    assert_eq!(
        out["data"]["drafted"]["input"]["account"],
        "owner@example.invalid"
    );
    // Without any session at all, the same.
    let out = f.mail.call(&send("", "k2")).await;
    assert_eq!(out["error"]["code"], "needs_owner");
    let events = audit(&f);
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(
        events.iter().all(|e| e["summary"]
            .as_str()
            .unwrap()
            .starts_with("refused gmail.send to [someone@example.invalid]")),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_window_for_another_session_does_not_help() {
    let f = fixture(true);
    f.windows.open("owner-chat", Duration::from_secs(60));
    let out = f.mail.call(&send("cron-123", "k1")).await;
    assert_eq!(out["error"]["code"], "needs_owner", "{out}");
    for action in ["calendar.respond", "calendar.createEvent"] {
        let out = f
            .mail
            .call(&json!({"action":action,"session":"forged","idempotency_key":action,"input":{"eventId":"e","response":"accepted"}}))
            .await;
        assert_eq!(out["error"]["code"], "needs_owner", "{out}");
        assert!(out["data"]["drafted"].is_null());
    }
}

#[tokio::test]
async fn the_owner_window_allows_once_and_replays_and_expires() {
    let f = fixture(true);
    f.windows.open("owner-chat", Duration::from_millis(300));
    let out = f.mail.call(&send("owner-chat", "k1")).await;
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["data"]["result"]["path"], "tools.google.gmail.send");
    // The agent cannot pick another mailbox.
    assert_eq!(
        out["data"]["result"]["input"]["account"],
        "owner@example.invalid"
    );
    // The same key is the same action: its recorded outcome, nothing sent again.
    let again = f.mail.call(&send("owner-chat", "k1")).await;
    assert_eq!(again["data"]["replayed"], true, "{again}");
    let summaries: Vec<String> = audit(&f)
        .iter()
        .map(|e| e["summary"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(summaries.len(), 2, "{summaries:?}");
    assert!(
        summaries
            .iter()
            .any(|s| s.starts_with("begun: gmail.send to [someone@example.invalid]")),
        "{summaries:?}"
    );
    assert!(
        summaries.iter().any(|s| s.starts_with("done: gmail.send")),
        "{summaries:?}"
    );
    // After the window closes, sending is refused again.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let late = f.mail.call(&send("owner-chat", "k2")).await;
    assert_eq!(late["error"]["code"], "needs_owner", "{late}");
    f.windows.open("owner-chat", Duration::from_secs(60));
    f.windows.close("owner-chat");
    let closed = f.mail.call(&send("owner-chat", "k3")).await;
    assert_eq!(closed["error"]["code"], "needs_owner", "{closed}");
}

#[tokio::test]
async fn a_begun_send_without_outcome_is_never_repeated() {
    let f = fixture(true);
    f.engine
        .record_external(AUDIT, "mail:k1", &json!({}), &json!({"status":"begun"}))
        .unwrap();
    f.windows.open("owner-chat", Duration::from_secs(60));
    let out = f.mail.call(&send("owner-chat", "k1")).await;
    assert_eq!(out["error"]["code"], "outcome_unknown", "{out}");
}

#[tokio::test]
async fn reading_and_drafting_run_without_the_owner_and_nothing_else_does() {
    let f = fixture(true);
    let read = f
        .mail
        .call(&json!({"action":"gmail.search","input":{"query":"is:unread"}}))
        .await;
    assert_eq!(read["ok"], true, "{read}");
    let draft = f
        .mail
        .call(&json!({"action":"gmail.draft","input":{"body":"x"}}))
        .await;
    assert_eq!(draft["ok"], true, "{draft}");
    for (args, code) in [
        (
            json!({"action":"gmail.modify","input":{"threadIds":["t"],"trash":true}}),
            "tool_denied",
        ),
        (
            json!({"action":"drive.share","input":{}}),
            "invalid_arguments",
        ),
        (
            json!({"action":"gmail.send","session":"s","input":{}}),
            "invalid_arguments",
        ),
    ] {
        assert_eq!(f.mail.call(&args).await["error"]["code"], code, "{args}");
    }
    assert!(audit(&f).is_empty());
}

#[tokio::test]
async fn without_a_connection_reads_say_so_and_sends_still_need_the_owner() {
    let f = fixture(false);
    let read = f
        .mail
        .call(&json!({"action":"gmail.search","input":{"query":"x"}}))
        .await;
    assert_eq!(read["error"]["code"], "mail_not_connected", "{read}");
    let out = f.mail.call(&send("cron", "k1")).await;
    assert_eq!(out["error"]["code"], "needs_owner", "{out}");
    f.windows.open("owner-chat", Duration::from_secs(60));
    let out = f.mail.call(&send("owner-chat", "k2")).await;
    assert_eq!(out["error"]["code"], "mail_not_connected", "{out}");
}

#[test]
fn executor_call_results_are_unwrapped_and_failures_kept() {
    let ok = json!({"result":{"content":[{"type":"text","text":"{\"status\":\"completed\",\"execution\":{\"ok\":true,\"value\":[{\"path\":\"p\",\"ok\":true,\"value\":{\"id\":\"m1\"}}]}}"}]}});
    assert_eq!(parse_call(&ok).unwrap(), json!({"id":"m1"}));
    let structured = json!({"result":{"structuredContent":{"status":"completed","execution":{"ok":true,"value":[{"ok":false,"error":"denied"}]}}}});
    assert!(parse_call(&structured).unwrap_err().1.contains("denied"));
    let paused = json!({"result":{"structuredContent":{"status":"paused","url":"https://x"}}});
    // Paused for an approval elsewhere: it may still go out.
    assert!(parse_call(&paused).unwrap_err().0);
    assert!(parse_call(&json!({"error":{"code":-1}})).is_err());
}

#[cfg(unix)]
#[test]
fn the_credential_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("job-harness/mail.json");
    let config = Config {
        schema_version: 1,
        provider: "executor".into(),
        account: "a".into(),
        mcp_url: None,
        token_endpoint: Some("https://t".into()),
        client_id: Some("c".into()),
        refresh_token: Some("r".into()),
    };
    save(&path, &config).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(load(&path).unwrap().refresh_token.as_deref(), Some("r"));
}
