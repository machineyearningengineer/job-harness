use harness_core::{contracts, workspace};
use job_harness_protocol::{FOCUSED_TOOLS, mcp::McpServer};
use serde_json::{Value, json};

#[test]
fn focused_profile_defers_specialized_tools_with_actionable_next_step() {
    let temp = tempfile::tempdir().unwrap();
    workspace::initialize(temp.path()).unwrap();
    let specs = Value::Object(contracts::specs().clone());
    let server = McpServer::new(temp.path(), "focused", &specs).unwrap();
    assert_eq!(FOCUSED_TOOLS.len(), 19);
    assert!(contracts::specs().len() >= 30);
    assert_eq!(server.invoke("get_workspace", &json!({}))["ok"], true);
    let deferred = server.invoke("list_operations", &json!({}));
    assert_eq!(deferred["error"]["code"], "deferred_tool");
    assert_eq!(deferred["next"][0]["tool"], "inspect_tools");
    assert_eq!(
        server.invoke("unknown", &json!({}))["error"]["code"],
        "unknown_tool"
    );
    let full = McpServer::new(temp.path(), "full", &specs).unwrap();
    assert_eq!(full.invoke("list_operations", &json!({}))["ok"], true);
    let restricted = McpServer::with_policy(temp.path(), "full", &specs, true).unwrap();
    assert!(rmcp::ServerHandler::get_tool(&restricted, "begin_submission").is_none());
    assert!(rmcp::ServerHandler::get_tool(&server, "begin_mail_archive").is_none());
    assert_eq!(
        server.invoke("begin_mail_archive", &json!({}))["error"]["code"],
        "tool_denied"
    );
    assert!(rmcp::ServerHandler::get_tool(&restricted, "begin_mail_archive").is_none());
    assert!(rmcp::ServerHandler::get_tool(&restricted, "accept_note").is_none());
    assert!(rmcp::ServerHandler::get_tool(&restricted, "query_batch").is_some());
    assert_eq!(
        restricted.invoke("record_event", &json!({"tracking":{"stage":"saved"}}))["error"]["code"],
        "tool_denied"
    );
    for tool in [
        "begin_submission",
        "begin_mail_archive",
        "finish_submission",
        "update_application",
        "accept_note",
        "archive_note",
    ] {
        assert_eq!(
            restricted.invoke(tool, &json!({}))["error"]["code"],
            "tool_denied"
        );
        assert_eq!(
            restricted.invoke(
                "execute_batch",
                &json!({"steps":[{"id":"hidden","tool":tool,"arguments":{}}]})
            )["error"]["code"],
            "tool_denied"
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn remote_backend_applies_the_same_profile_through_jh_serve() {
    use job_harness_protocol::mcp::Backend;
    let temp = tempfile::tempdir().unwrap();
    workspace::initialize(temp.path()).unwrap();
    let (app, _watcher) = job_harness_protocol::remote::router(temp.path()).unwrap();
    let sockets = tempfile::tempdir().unwrap();
    let socket = sockets.path().join("serve.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let url = format!("unix:{}", socket.display());
    let client = job_harness_protocol::remote::Client::new(&url).unwrap();
    let specs = Value::Object(contracts::specs().clone());
    let server = McpServer::with_backend(Backend::Remote(client), "focused", &specs, true).unwrap();
    let (boot, deferred, denied) = tokio::task::spawn_blocking(move || {
        (
            server.invoke("get_workspace", &json!({})),
            server.invoke("list_operations", &json!({})),
            server.invoke("begin_submission", &json!({})),
        )
    })
    .await
    .unwrap();
    assert_eq!(boot["ok"], true, "{boot}");
    assert_eq!(deferred["error"]["code"], "deferred_tool");
    assert_eq!(denied["error"]["code"], "tool_denied");
}

#[cfg(unix)]
#[test]
fn invalid_inputs_never_dispatch_to_remote() {
    use job_harness_protocol::{mcp::Backend, remote::Client};
    // No Tokio runtime or socket. Any backend call would panic at Handle::current.
    let remote = Client::new("unix:/unused/job-harness-test.sock").unwrap();
    let server = McpServer::with_backend(
        Backend::Remote(remote),
        "full",
        &Value::Object(contracts::specs().clone()),
        false,
    )
    .unwrap();
    for name in contracts::specs().keys() {
        let result = server.invoke(
            job_harness_protocol::mcp::public_name(name),
            &json!({"unexpected":true}),
        );
        assert_ne!(result["ok"], true);
    }
    let result=server.invoke("execute_batch",&json!({"steps":[{"id":"one","tool":"save_note","arguments":{"text":"x","source_kind":"personal_notes","idempotency_key":"a"}},{"id":"two","tool":"rebuild_pipeline","arguments":{"idempotency_key":{"$ref":"one.data.note_id"},"bad":true}}]}));
    assert_eq!(result["error"]["code"], "invalid_arguments");
}

#[test]
fn focused_discovery_requires_a_callable_route() {
    let temp = tempfile::tempdir().unwrap();
    workspace::initialize(temp.path()).unwrap();
    let mut specs = contracts::specs().clone();
    specs.remove("query_batch");
    let server = McpServer::new(temp.path(), "focused", &Value::Object(specs)).unwrap();
    let tools = server.invoke("inspect_tools", &json!({}));
    assert!(
        !tools["data"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "list_operations" || t["via"] == "query_batch")
    );
}
