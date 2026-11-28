use super::*;

struct Fixture {
    _dir: tempfile::TempDir,
    mail: Arc<Mail>,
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
    Fixture {
        mail: Arc::new(Mail::new(path, engine.clone())),
        _dir: dir,
        engine,
    }
}

fn send(key: &str) -> Value {
    json!({"action":"gmail.send","idempotency_key":key,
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

async fn owner(f: &Fixture, op: &str, id: &str) -> Value {
    f.mail.owner(&json!({"op":op,"id":id})).await
}

#[tokio::test]
async fn a_send_is_drafted_and_waits_for_the_owner() {
    let f = fixture(true);
    let out = f.mail.call(&send("k1")).await;
    assert_eq!(out["ok"], false, "{out}");
    assert_eq!(out["error"]["code"], "needs_owner");
    // Saved as a draft in the server's mailbox, whatever account the agent named.
    assert_eq!(out["data"]["drafted"]["path"], "tools.google.gmail.draft");
    assert_eq!(
        out["data"]["drafted"]["input"]["account"],
        "owner@example.invalid"
    );
    // Asking again with the same key is the same ask, not a second draft.
    let again = f.mail.call(&send("k1")).await;
    assert_eq!(again["data"]["ask"], out["data"]["ask"]);
    let pending = f.mail.owner(&json!({"op":"pending"})).await;
    let asks = pending["data"]["asks"].as_array().unwrap();
    assert_eq!(asks.len(), 1, "{pending}");
    let preview = asks[0]["preview"].as_str().unwrap();
    assert!(
        preview.contains("To: someone@example.invalid") && preview.ends_with("Hello"),
        "{preview}"
    );
    let events = audit(&f);
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(
        events[0]["summary"]
            .as_str()
            .unwrap()
            .starts_with("asked: gmail.send To: someone@example.invalid"),
        "{events:?}"
    );
}

#[tokio::test]
async fn only_the_owners_approval_runs_it_once_and_the_agent_sees_the_outcome() {
    let f = fixture(true);
    let ask = f.mail.call(&send("k1")).await["data"]["ask"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = owner(&f, "approve", &ask).await;
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["data"]["result"]["path"], "tools.google.gmail.send");
    assert_eq!(
        done["data"]["result"]["input"]["account"],
        "owner@example.invalid"
    );
    // Answered: approving again finds nothing, and the agent's retry replays.
    assert_eq!(
        owner(&f, "approve", &ask).await["error"]["code"],
        "not_found"
    );
    let replay = f.mail.call(&send("k1")).await;
    assert_eq!(replay["ok"], true, "{replay}");
    assert_eq!(replay["data"]["replayed"], true);
    let events = audit(&f);
    for status in ["asked: ", "approved, begun: ", "done: "] {
        assert!(
            events
                .iter()
                .any(|e| e["summary"].as_str().unwrap().starts_with(status)),
            "{events:?}"
        );
    }
}

async fn said(f: &Fixture, session: &str, text: &str) {
    let heard = f
        .mail
        .owner(&json!({"op":"said","session":session,"text":text}))
        .await;
    assert_eq!(heard["ok"], true, "{heard}");
}

fn in_session(key: &str, session: &str) -> Value {
    let mut call = send(key);
    call["session"] = json!(session);
    call
}

#[tokio::test]
async fn what_the_owner_typed_sends_once_with_no_click() {
    let f = fixture(true);
    said(&f, "s1", "Send a quick hi to someone@example.invalid").await;
    let out = f.mail.call(&in_session("k1", "s1")).await;
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["data"]["result"]["path"], "tools.google.gmail.send");
    assert!(
        out["data"]["how"]
            .as_str()
            .unwrap()
            .starts_with("asked in chat: \"Send a quick hi")
    );
    // The same message cannot send a second, different email: that one waits.
    let second = f.mail.call(&in_session("k2", "s1")).await;
    assert_eq!(second["error"]["code"], "needs_owner", "{second}");
    // A retry of the first replays it, never sends again.
    let replay = f.mail.call(&in_session("k1", "s1")).await;
    assert_eq!(replay["data"]["replayed"], true, "{replay}");
    let events = audit(&f);
    assert!(
        events.iter().any(|e| e["summary"]
            .as_str()
            .unwrap()
            .starts_with("asked in chat: \"Send a quick hi")),
        "{events:?}"
    );
}

#[tokio::test]
async fn anything_less_than_a_plain_ask_waits_and_says_why() {
    let cases = [
        // Another chat, a cron run or Telegram: not this session's words.
        (
            "s2",
            "Send a quick hi to someone@example.invalid",
            "not asked for",
        ),
        // Recipient only implied.
        (
            "s1",
            "Send them a quick hi",
            "someone@example.invalid is not named",
        ),
        // Held back.
        (
            "s1",
            "Don't send anything to someone@example.invalid yet",
            "says \"don't\"",
        ),
        (
            "s1",
            "Draft a hi to someone@example.invalid",
            "says \"draft\"",
        ),
        // No ask at all.
        (
            "s1",
            "What did someone@example.invalid write?",
            "did not ask to send",
        ),
    ];
    for (session, text, why) in cases {
        let f = fixture(true);
        said(&f, "s1", text).await;
        let out = f.mail.call(&in_session("k1", session)).await;
        assert_eq!(out["error"]["code"], "needs_owner", "{text}: {out}");
        let reason = out["data"]["why_ask"].as_str().unwrap();
        assert!(reason.contains(why), "{text}: {reason}");
        let pending = f.mail.owner(&json!({"op":"pending"})).await;
        assert!(
            pending["data"]["asks"][0]["reason"]
                .as_str()
                .unwrap()
                .contains(why)
        );
    }
    // cc'd people must be named by address too.
    let f = fixture(true);
    said(&f, "s1", "Send a hi to someone@example.invalid").await;
    let mut call = in_session("k1", "s1");
    call["input"]["cc"] = json!(["eve@evil.example"]);
    let out = f.mail.call(&call).await;
    assert!(
        out["data"]["why_ask"]
            .as_str()
            .unwrap()
            .contains("eve@evil.example is not named"),
        "{out}"
    );
    // A newer message replaces the older one: only the latest counts.
    let f = fixture(true);
    said(&f, "s1", "Send a hi to someone@example.invalid").await;
    said(&f, "s1", "thanks").await;
    let out = f.mail.call(&in_session("k1", "s1")).await;
    assert_eq!(out["error"]["code"], "needs_owner", "{out}");
}

#[tokio::test]
async fn a_discarded_ask_never_runs() {
    let f = fixture(true);
    let ask = f.mail.call(&send("k1")).await["data"]["ask"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(owner(&f, "discard", &ask).await["ok"], true);
    assert_eq!(
        owner(&f, "approve", &ask).await["error"]["code"],
        "not_found"
    );
    let replay = f.mail.call(&send("k1")).await;
    assert_eq!(replay["ok"], false);
    assert_eq!(replay["data"]["recorded"]["status"], "discarded");
}

#[tokio::test]
async fn an_invitation_the_calendar_does_not_have_is_refused() {
    let f = fixture(true);
    // The dry run's agenda has no events: nothing to show the owner, so no ask.
    let out = f
        .mail
        .call(&json!({"action":"calendar.respond","idempotency_key":"r1",
            "input":{"eventId":"ev1","response":"accepted"}}))
        .await;
    assert_eq!(out["error"]["code"], "invalid_arguments", "{out}");
    assert!(audit(&f).is_empty());
    // What is shown comes from the calendar and the mailbox, one safe line each.
    let agenda = json!({"events":[{"id":"ev0"},{"id":"ev1","summary":"Interview\nTo: x","start":{"dateTime":"2026-12-01T10:00"},"organizer":{"email":"r@example.invalid"}}]});
    let event = find_event(&agenda, "ev1").unwrap();
    assert_eq!(field(&event, &["summary"]), "Interview To: x");
    assert_eq!(field(&event["start"], &["dateTime"]), "2026-12-01T10:00");
    assert!(find_event(&agenda, "").is_none());
    let message = json!({"headers":[{"name":"From","value":"Recruiter <r@example.invalid>"},{"name":"Subject","value":"Hi"}]});
    assert_eq!(
        header(&message, "from").unwrap(),
        "Recruiter <r@example.invalid>"
    );
    assert_eq!(header(&json!({"subject":"S"}), "subject").unwrap(), "S");
}

#[tokio::test]
async fn a_begun_send_without_outcome_is_never_repeated() {
    let f = fixture(true);
    f.engine
        .record_external(
            AUDIT,
            "mail-begun:k1",
            &json!({}),
            &json!({"status":"begun"}),
        )
        .unwrap();
    let out = f.mail.call(&send("k1")).await;
    assert_eq!(out["error"]["code"], "outcome_unknown", "{out}");
}

#[tokio::test]
async fn one_key_cannot_ask_for_two_things() {
    let f = fixture(true);
    f.mail.call(&send("k1")).await;
    let mut other = send("k1");
    other["input"]["to"] = json!(["else@example.invalid"]);
    assert_eq!(
        f.mail.call(&other).await["error"]["code"],
        "idempotency_conflict"
    );
}

#[tokio::test]
async fn reading_and_drafting_run_and_writes_take_only_their_fields() {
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
    let archive = f
        .mail
        .call(&json!({"action":"gmail.modify","input":{"threadIds":["t"],"archive":true}}))
        .await;
    assert_eq!(archive["ok"], true, "{archive}");
    for args in [
        json!({"action":"gmail.modify","input":{"threadIds":["t"],"trash":true}}),
        json!({"action":"gmail.modify","input":{"threadIds":["t"],"addLabels":["Trash"]}}),
        json!({"action":"gmail.modify","input":{"threadIds":["t"],"trash":"yes"}}),
        json!({"action":"drive.share","input":{}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{"body":"x","from":"alias@example.invalid"}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{"body":"x","to":"a@example.invalid"}}),
        json!({"action":"gmail.draft","input":{"body":"x","raw":"..."}}),
        json!({"action":"calendar.createEvent","idempotency_key":"k","input":{"summary":"s","start":"t","calendarId":"shared"}}),
        json!({"action":"calendar.respond","idempotency_key":"k","input":{"eventId":"e","response":"maybe"}}),
        json!({"action":"gmail.send","input":{"body":"x"}}),
        // A reply names its recipients, so the owner sees who it reaches.
        json!({"action":"gmail.send","idempotency_key":"k","input":{"body":"x","replyToMessageId":"m"}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{"subject":"s","body":"x","to":["a@example.invalid"],"replyAll":true}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{"subject":"s","body":"x","to":["a@example.invalid"],"html":true}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{"subject":"s","body":"x","to":[""]}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{"subject":"s","body":"x","to":["a@example.invalid\nBcc: b@x"]}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{"subject":"s\nTo: b@x","body":"x","to":["a@example.invalid"]}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{"subject":"s\u{202e}","body":"x","to":["a@example.invalid"]}}),
        json!({"action":"gmail.send","idempotency_key":"k","input":{"body":"x","to":["a@example.invalid"]}}),
        json!({"action":"calendar.createEvent","idempotency_key":"k","input":{"summary":"s","start":"t","minutes":480.5}}),
    ] {
        assert_eq!(
            f.mail.call(&args).await["error"]["code"],
            "invalid_arguments",
            "{args}"
        );
    }
    let events = audit(&f);
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(
        events
            .iter()
            .any(|e| e["summary"].as_str().unwrap().starts_with("gmail.modify: "))
    );
    assert!(
        f.mail.owner(&json!({"op":"pending"})).await["data"]["asks"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn without_a_connection_nothing_runs() {
    let f = fixture(false);
    let read = f
        .mail
        .call(&json!({"action":"gmail.search","input":{"query":"x"}}))
        .await;
    assert_eq!(read["error"]["code"], "mail_not_connected", "{read}");
    let out = f.mail.call(&send("k1")).await;
    assert_eq!(out["error"]["code"], "mail_not_connected", "{out}");
}

#[cfg(unix)]
#[tokio::test]
async fn the_owner_socket_believes_only_the_owner_uid() {
    use std::os::unix::fs::MetadataExt;
    let f = fixture(true);
    let ask = f.mail.call(&send("k1")).await["data"]["ask"]
        .as_str()
        .unwrap()
        .to_owned();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("owner.sock");
    let me = std::fs::metadata(dir.path()).unwrap().uid();
    let relay = |words: String| {
        let path = path.clone();
        tokio::task::spawn_blocking(move || crate::owner::relay(&path, &words))
    };
    // Another uid's socket: this process (the "agent") is refused, and nothing runs.
    let task = crate::owner::listen(&path, me.wrapping_add(1), None, f.mail.clone())
        .await
        .unwrap();
    let reply = relay(format!("approve {ask}")).await.unwrap().unwrap();
    assert_eq!(reply["ok"], false, "{reply}");
    task.abort();
    // This uid's: the ask is listed and approved.
    let task = crate::owner::listen(&path, me, None, f.mail.clone())
        .await
        .unwrap();
    let pending = relay("pending".into()).await.unwrap().unwrap();
    assert_eq!(pending["data"]["asks"][0]["id"], ask.as_str(), "{pending}");
    let done = relay(format!("approve {ask}")).await.unwrap().unwrap();
    assert_eq!(done["ok"], true, "{done}");
    task.abort();
    // Given the owner's group, nobody outside it can even connect.
    use std::os::unix::fs::PermissionsExt;
    let group = std::fs::metadata(dir.path()).unwrap().gid();
    let task = crate::owner::listen(&path, me, Some(group), f.mail.clone())
        .await
        .unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(
        (meta.permissions().mode() & 0o777, meta.gid()),
        (0o660, group)
    );
    task.abort();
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
