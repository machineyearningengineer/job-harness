//! `jh browser` against a real Browser Relay and Chromium, on a disposable Identity.
//!
//! Ignored by default: it needs `browser-relay` on PATH and Chromium in
//! BROWSER_RELAY_FULL. The browser-relay job in ci.yml runs it with
//! `cargo test -p job-harness --test browser_relay -- --ignored`. A missing Relay or
//! browser fails the test.
#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(30);
const PAGE: &str = "<!doctype html><title>Example role</title><h1>Example role</h1>\
    <button onclick=\"document.querySelector('h1').textContent='Applied'\">Apply</button>";

/// Everything here sees only the temporary HOME.
fn isolated(program: &str, home: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("BROWSER_RELAY_MOCK_KEYCHAIN", "1")
        .env_remove("BROWSER_RELAY_AGENT")
        .env_remove("ACP_SESSION_TAG");
    cmd
}
fn jh(home: &Path, args: &[&str]) -> Command {
    let mut cmd = isolated(env!("CARGO_BIN_EXE_job-harness"), home);
    cmd.arg("browser").args(args);
    cmd
}
fn grant(home: &Path, args: &[&str]) {
    let out = isolated("browser-relay", home)
        .arg("grant")
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

/// Ends with SIGTERM, so Relay closes its Chromium and `jh` closes its Relay.
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = Command::new("kill").arg(self.0.id().to_string()).status();
        let end = Instant::now() + Duration::from_secs(10);
        while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn lines(from: impl Read + Send + 'static) -> Receiver<String> {
    let (send, lines) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(from).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

/// An agent on `jh browser mcp`.
struct Agent {
    // Dropped first: end of input is how a client ends an MCP server.
    input: ChildStdin,
    lines: Receiver<String>,
    id: u64,
    /// Relay's control events up to when this agent connected.
    cursor: Value,
    _child: Running,
}
impl Agent {
    fn start(home: &Path, tag: Option<&str>) -> Self {
        let mut cmd = jh(home, &["mcp"]);
        if let Some(tag) = tag {
            cmd.env("ACP_SESSION_TAG", tag);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut agent = Self {
            input: child.stdin.take().unwrap(),
            lines: lines(child.stdout.take().unwrap()),
            id: 0,
            cursor: Value::Null,
            _child: Running(child),
        };
        let hello = agent.request(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}),
        );
        assert_eq!(
            hello["result"]["serverInfo"]["name"], "browser-relay",
            "{hello}"
        );
        // Without a cursor, a poll starts from now and returns no events.
        agent.cursor = agent.poll()["cursor"].clone();
        assert!(agent.cursor.is_string());
        agent
    }
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let request = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params});
        writeln!(self.input, "{request}").unwrap();
        loop {
            let line = self
                .lines
                .recv_timeout(WAIT)
                .unwrap_or_else(|e| panic!("No answer to {method}: {e}"));
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == self.id {
                return reply;
            }
        }
    }
    /// The text of a tool's result, and whether it is an error.
    fn call(&mut self, params: Value) -> (String, bool) {
        let result = self.request("tools/call", params)["result"].take();
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (text, result["isError"] == true)
    }
    fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let (text, error) = self.call(json!({"name":name,"arguments":arguments}));
        assert!(!error, "{name}: {text}");
        serde_json::from_str(&text).unwrap()
    }
    fn status(&mut self) -> Value {
        self.ok("get_status", json!({}))
    }
    fn poll(&mut self) -> Value {
        let params = json!({"name":"browser.control","cursor":self.cursor});
        self.request("events/poll", params)["result"].take()
    }
    /// The purpose and session tag of each handoff since this agent connected.
    fn handoffs(&mut self) -> Vec<(Value, Value)> {
        let poll = self.poll();
        poll["events"]
            .as_array()
            .unwrap_or_else(|| panic!("{poll}"))
            .iter()
            .map(|e| &e["data"])
            .filter(|d| d["reason"] == "handoff")
            .map(|d| (d["purpose"].clone(), d["acpSession"].clone()))
            .collect()
    }
}

/// What a person's viewer sends to take a paused browser and hand it back.
fn hand_back(home: &Path, agent: &mut Agent) {
    let mut viewer = UnixStream::connect(home.join(".browser-relay/jobs/viewer.sock")).unwrap();
    viewer
        .write_all(
            b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
              Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
        )
        .unwrap();
    // Read what Relay shows a viewer, so it never waits on this one.
    let mut shown = viewer.try_clone().unwrap();
    std::thread::spawn(move || std::io::copy(&mut shown, &mut std::io::sink()));
    for (op, mode) in [("take", "human"), ("release", "agent")] {
        let request = json!({"op":op,"epoch":agent.status()["epoch"]}).to_string();
        // A final text frame under 126 bytes, masked with zeros.
        let mut frame = vec![0x81, 0x80 | request.len() as u8, 0, 0, 0, 0];
        frame.extend(request.as_bytes());
        viewer.write_all(&frame).unwrap();
        until(op, || agent.status()["mode"] == mode);
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < end, "Timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn site() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let _ = stream.read(&mut [0; 4096]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                    PAGE.len()
                );
            });
        }
    });
    url
}

#[test]
#[ignore = "needs Browser Relay and Chromium; see the browser-relay CI job"]
fn agents_and_watch_work_on_a_real_relay_with_built_in_grants() {
    const FROM_ENV: &str = "5b1d6c0e-7a52-4f0b-9a55-0d2f3c9d1a11";
    const FROM_CALL: &str = "9f0c2a7e-13d4-4c55-8f8e-6a1b2c3d4e5f";
    // Short, because Relay's socket paths must fit in about 100 bytes.
    let temp = tempfile::Builder::new()
        .prefix("jh")
        .tempdir_in("/tmp")
        .unwrap();
    let home = temp.path();
    let _browser = Running(jh(home, &["serve"]).spawn().unwrap());
    let agent_socket = home.join(".browser-relay/jobs/agent.sock");
    until("jh browser serve", || {
        UnixStream::connect(&agent_socket).is_ok()
    });

    // A session tag is a label: without a grant, it opens nothing.
    let refused = jh(home, &["mcp"])
        .env("ACP_SESSION_TAG", FROM_ENV)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        why.contains("browser-relay grant --agent job-harness"),
        "{why}"
    );

    grant(home, &["--agent", "job-harness"]);
    grant(home, &["--agent", "job-harness-watch", "--observe"]);
    let mut child = jh(home, &["watch"]).stdout(Stdio::piped()).spawn().unwrap();
    let alerts = lines(child.stdout.take().unwrap());
    let _watch = Running(child);

    let mut agent = Agent::start(home, Some(FROM_ENV));
    let listed = agent.request("tools/list", json!({}));
    let tools: Vec<_> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for name in ["get_status", "inspect_page", "hand_off", "run_workflow"] {
        assert!(tools.contains(&name), "{name} not in {tools:?}");
    }

    // Read and act.
    let page = agent.ok("inspect_page", json!({}));
    agent.ok(
        "open_url",
        json!({"epoch":page["epoch"],"ticket":page["last"]["next"],"url":site()}),
    );
    let page = agent.ok("inspect_page", json!({}));
    let tree = page["tree"].as_str().unwrap();
    let button = tree
        .lines()
        .find(|l| l.contains("button") && l.contains("Apply"))
        .and_then(|l| l.split_whitespace().find(|w| w.starts_with("@e")))
        .unwrap_or_else(|| panic!("No button in {tree}"));
    agent.ok(
        "click_element",
        json!({"epoch":page["epoch"],"ticket":page["last"]["next"],"selector":button}),
    );
    let page = agent.ok("inspect_page", json!({}));
    assert!(page["tree"].as_str().unwrap().contains("Applied"), "{page}");

    // No CAPTCHA pause, whether asked for directly or by a script.
    let epoch = page["epoch"].clone();
    let (text, error) =
        agent.call(json!({"name":"hand_off","arguments":{"epoch":epoch,"purpose":"verification"}}));
    assert!(
        error && text.contains("Set the role aside"),
        "{error} {text}"
    );
    let (text, error) = agent.call(json!({"name":"run_workflow","arguments":{
        "source":"browser('inspect'); browser('handoff', 'verifi' .. 'cation'); return 'paused'"
    }}));
    assert!(error, "{text}");
    assert_eq!(agent.status()["mode"], "agent");
    assert_eq!(agent.handoffs(), []);

    // A sign-in pauses the browser, tells the person and names the session.
    let page = agent.ok("inspect_page", json!({}));
    agent.ok(
        "hand_off",
        json!({"epoch":page["epoch"],"purpose":"authentication"}),
    );
    assert_eq!(agent.status()["mode"], "paused");
    assert_eq!(alerts.recv_timeout(WAIT).unwrap(), "Sign-in requested");
    assert_eq!(
        agent.handoffs(),
        [(json!("authentication"), json!(FROM_ENV))]
    );
    hand_back(home, &mut agent);
    let page = agent.ok("inspect_page", json!({}));
    assert!(page["tree"].as_str().unwrap().contains("Applied"), "{page}");
    drop(agent);

    // A host that sets no variable can name its session on the call.
    let mut agent = Agent::start(home, None);
    let page = agent.ok("inspect_page", json!({}));
    let (text, error) = agent.call(json!({
        "name":"hand_off",
        "arguments":{"epoch":page["epoch"],"purpose":"question"},
        "_meta":{"org.job-harness/acp-session":FROM_CALL}
    }));
    assert!(!error, "{text}");
    assert_eq!(alerts.recv_timeout(WAIT).unwrap(), "An answer is needed");
    assert_eq!(agent.handoffs(), [(json!("question"), json!(FROM_CALL))]);
}
