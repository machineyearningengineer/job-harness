//! `jh browser` against a real Browser Relay and Chromium, on disposable Identities:
//! with Relay's own grants, and with latch deciding.
//!
//! Ignored by default: they need Linux, `browser-relay` and `latch` on PATH and
//! Chromium in BROWSER_RELAY_FULL. The browser-relay job in ci.yml runs them with
//! `cargo test -p job-harness --test browser_relay -- --ignored`. A missing Relay,
//! latch or browser fails the test.
#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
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
        .env("LATCH_HOME", home.join(".latch"))
        .env("LATCH_MASTER_KEY_FILE", home.join("latch.key"))
        .env_remove("LATCH_LEASE")
        .env_remove("BROWSER_RELAY_AGENT")
        .env_remove("ACP_SESSION_TAG");
    cmd
}
fn jh(home: &Path, args: &[&str]) -> Command {
    let mut cmd = isolated(env!("CARGO_BIN_EXE_job-harness"), home);
    cmd.arg("browser").args(args);
    cmd
}
fn run(home: &Path, program: &str, args: &[&str]) -> String {
    let out = isolated(program, home).args(args).output().unwrap();
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}
fn grant(home: &Path, args: &[&str]) {
    run(home, "browser-relay", &[&["grant"], args].concat());
}
/// Why `jh browser mcp` would not start. A session tag is a label and opens nothing.
fn refused(home: &Path, session: &[&str]) -> String {
    let out = jh(home, &[&["mcp"], session].concat())
        .env("ACP_SESSION_TAG", "a-tag")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    String::from_utf8(out.stderr).unwrap()
}
/// `jh browser serve`, once its sockets answer.
fn serve(home: &Path, session: &[&str], name: &str) -> Running {
    let browser = Running(jh(home, &[&["serve"], session].concat()).spawn().unwrap());
    let socket = home.join(".browser-relay").join(name).join("agent.sock");
    until("jh browser serve", || UnixStream::connect(&socket).is_ok());
    browser
}
fn watch(home: &Path, session: &[&str]) -> (Running, Receiver<String>) {
    let mut child = jh(home, &[&["watch"], session].concat())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let alerts = lines(child.stdout.take().unwrap());
    (Running(child), alerts)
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
    fn start(home: &Path, session: &[&str], tag: Option<&str>) -> Self {
        let mut cmd = jh(home, &[&["mcp"], session].concat());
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
    /// Opens the page and presses its button, as one call with `meta`. The
    /// button's operation ID.
    fn apply(&mut self, meta: Value) -> String {
        let page = self.ok("inspect_page", json!({}));
        self.ok(
            "open_url",
            json!({"epoch":page["epoch"],"ticket":page["last"]["next"],"url":site()}),
        );
        let page = self.ok("inspect_page", json!({}));
        let tree = page["tree"].as_str().unwrap();
        let button = tree
            .lines()
            .find(|l| l.contains("button") && l.contains("Apply"))
            .and_then(|l| l.split_whitespace().find(|w| w.starts_with("@e")))
            .unwrap_or_else(|| panic!("No button in {tree}"));
        let (text, error) = self.call(json!({
            "name":"click_element",
            "arguments":{"epoch":page["epoch"],"ticket":page["last"]["next"],"selector":button},
            "_meta":meta
        }));
        assert!(!error, "{text}");
        let page = self.ok("inspect_page", json!({}));
        assert!(page["tree"].as_str().unwrap().contains("Applied"), "{page}");
        let operation = self.status()["last"]["operation_id"].take();
        operation.as_str().unwrap().to_owned()
    }
    /// Whether Relay no longer lets this agent see the page.
    fn cut(&mut self) -> bool {
        self.id += 1;
        let request = json!({"jsonrpc":"2.0","id":self.id,"method":"tools/call",
            "params":{"name":"inspect_page","arguments":{}}});
        if writeln!(self.input, "{request}").is_err() {
            return true;
        }
        loop {
            match self.lines.recv_timeout(WAIT) {
                Err(RecvTimeoutError::Disconnected) => return true,
                Err(e) => panic!("No answer to inspect_page: {e}"),
                Ok(line) => {
                    let reply: Value = serde_json::from_str(&line).unwrap();
                    if reply["id"] == self.id {
                        return !reply["error"].is_null() || reply["result"]["isError"] == true;
                    }
                }
            }
        }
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
fn hand_back(home: &Path, name: &str, agent: &mut Agent) {
    let socket = home.join(".browser-relay").join(name).join("viewer.sock");
    let mut viewer = UnixStream::connect(socket).unwrap();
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
    let _browser = serve(home, &[], "jobs");

    // Without a grant, nothing opens.
    let why = refused(home, &[]);
    assert!(
        why.contains("browser-relay grant --agent job-harness"),
        "{why}"
    );

    grant(home, &["--agent", "job-harness"]);
    grant(home, &["--agent", "job-harness-watch", "--observe"]);
    let (_watch, alerts) = watch(home, &[]);

    let mut agent = Agent::start(home, &[], Some(FROM_ENV));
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
    agent.apply(json!({}));
    let page = agent.ok("inspect_page", json!({}));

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
    hand_back(home, "jobs", &mut agent);
    let page = agent.ok("inspect_page", json!({}));
    assert!(page["tree"].as_str().unwrap().contains("Applied"), "{page}");
    drop(agent);

    // A host that sets no variable can name its session on the call.
    let mut agent = Agent::start(home, &[], None);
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

/// latch's daemon, stopped by latch's own command.
struct Latch<'a>(&'a Path);
impl Drop for Latch<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let log = std::fs::read_to_string(self.0.join(".latch/daemon.err.log"));
            eprintln!("latch: {}", log.unwrap_or_default());
        }
        let _ = isolated("latch", self.0).args(["up", "--stop"]).status();
    }
}

/// A person at a terminal has latch decide for a session. This host's public key.
fn latch_on(home: &Path, key: &str, name: &str) -> String {
    let dir = home.join(".browser-relay").join(name);
    std::fs::create_dir_all(dir).unwrap();
    // An equals sign, because a key can start with a hyphen.
    let command = format!("browser-relay latch on --key={key} --session {name}");
    let mut child = isolated("script", home)
        .env("SHELL", "/bin/sh")
        .args(["-qec", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut keyboard = child.stdin.take().unwrap();
    let mut screen = child.stdout.take().unwrap();
    let mut said = Vec::new();
    let mut byte = [0];
    while !said.ends_with(b"[y/N]") {
        assert_eq!(
            screen.read(&mut byte).unwrap(),
            1,
            "{}",
            String::from_utf8_lossy(&said)
        );
        said.push(byte[0]);
    }
    keyboard.write_all(b"y\n").unwrap();
    screen.read_to_end(&mut said).unwrap();
    let said = String::from_utf8_lossy(&said);
    assert!(child.wait().unwrap().success(), "{said}");
    let (_, host) = said.split_once("latch browser trust ").expect(&said);
    host.split_whitespace().next().unwrap().to_owned()
}

/// The caller Relay logged with an operation.
fn logged_caller(home: &Path, name: &str, operation: &str) -> Value {
    let log = home
        .join(".browser-relay")
        .join(name)
        .join("operations.jsonl");
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|l| l["operation_id"] == operation)
        .unwrap()["caller"]
        .take()
}

/// How latch recorded an operation's end, and for which caller.
fn receipt(home: &Path, operation: &str) -> Option<(String, Option<String>)> {
    use rusqlite::{Connection, OpenFlags, OptionalExtension};
    let db = home.join(".latch/state.db");
    let db = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    db.busy_timeout(WAIT).unwrap();
    db.query_row(
        "SELECT outcome, acp_session FROM browser_receipts WHERE operation_id = ?1",
        [operation],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .unwrap()
}

#[test]
#[ignore = "needs latch, Browser Relay and Chromium; see the browser-relay CI job"]
fn latch_decides_for_every_kind_of_jobs_session() {
    const NOT_IN_LATCH: &str = "job-harness has no grant in latch that covers this browser";
    const RECORD: &str = "applications/example.md";
    let temp = tempfile::Builder::new()
        .prefix("jh")
        .tempdir_in("/tmp")
        .unwrap();
    let home = temp.path();
    let digest = job_harness_core::domain::digest(RECORD.as_bytes());
    let app = format!("jobs-app-{}", &digest[..24]);
    // Each session, how `jh browser` names it, and the caller's tag.
    let jobs: [(&str, &[&str], &str); 3] = [
        ("jobs", &[], "chat:example.1"),
        (&app, &["--application", RECORD], "chat:example.2"),
        ("jobs-run-1", &["--run-id", "run-1"], "chat:example.3"),
    ];
    let work: &[&str] = &["--browser", "work"];

    let _latch = Latch(home);
    run(home, "latch", &["up"]);
    let key = run(home, "latch", &["browser", "key"]);
    let names = jobs.map(|(name, ..)| name);
    let hosts = [names[0], names[1], names[2], "work"].map(|name| latch_on(home, key.trim(), name));
    run(home, "latch", &["browser", "trust", &hosts[0]]);
    let _browsers: Vec<_> = jobs
        .iter()
        .map(|&(name, session, _)| (name, session))
        .chain([("work", work)])
        .map(|(name, session)| {
            let browser = serve(home, session, name);
            until("latch deciding", || {
                let status = run(home, "browser-relay", &["status", "--session", name]);
                let status: Value = serde_json::from_str(&status).unwrap();
                status["provider"] == "latch" && status["blocked"].is_null()
            });
            browser
        })
        .collect();

    // Relay's own grants count for nothing here.
    grant(home, &["--agent", "job-harness"]);
    grant(home, &["--agent", "job-harness-watch", "--observe"]);
    for (_, session, _) in jobs {
        let why = refused(home, session);
        assert!(why.contains(NOT_IN_LATCH), "{why}");
    }

    // One grant for each agent covers all three kinds, and no other Identity.
    let covers = ["--identity", "jobs,jobs-*", "--direct"];
    let let_in = |agent: &str, more: &[&str]| {
        run(
            home,
            "latch",
            &[&["browser", "grant", agent], &covers[..], more].concat(),
        )
    };
    let_in("job-harness", &[]);
    let_in("job-harness-watch", &["--observe"]);
    let why = refused(home, work);
    assert!(why.contains(NOT_IN_LATCH), "{why}");

    let mut connected = Vec::new();
    for (name, session, tag) in jobs {
        let (watch, alerts) = watch(home, session);
        // The tag comes from the environment, or from the call where there is none.
        let from_env = name == "jobs";
        let mut agent = Agent::start(home, session, from_env.then_some(tag));
        let status = agent.status();
        assert_eq!(status["provider"], "latch", "{status}");
        let operation = agent.apply(if from_env {
            json!({})
        } else {
            json!({"org.job-harness/acp-session":tag,"org.job-harness/other":"dropped"})
        });
        assert_eq!(
            logged_caller(home, name, &operation),
            json!({"org.job-harness/acp-session":tag})
        );
        until("latch's receipt", || receipt(home, &operation).is_some());
        assert_eq!(
            receipt(home, &operation),
            Some(("done".into(), Some(tag.into())))
        );
        let page = agent.ok("inspect_page", json!({}));
        agent.ok(
            "hand_off",
            json!({"epoch":page["epoch"],"purpose":"question"}),
        );
        assert_eq!(alerts.recv_timeout(WAIT).unwrap(), "An answer is needed");
        hand_back(home, name, &mut agent);
        connected.push((agent, watch));
    }

    // Revoking the agent in latch cuts it off everywhere at once. Watch goes on.
    run(
        home,
        "latch",
        &["browser", "revoke", "agent", "job-harness"],
    );
    for ((agent, watch), (_, session, _)) in connected.iter_mut().zip(jobs) {
        until("the revoke", || agent.cut());
        let why = refused(home, session);
        assert!(why.contains(NOT_IN_LATCH), "{why}");
        assert!(matches!(watch.0.try_wait(), Ok(None)));
    }
}
