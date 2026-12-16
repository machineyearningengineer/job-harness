//! Run a ledger on a server: `jh sync`, `jh service` (systemd user units) and `jh open`.
use clap::Subcommand;
use job_harness_core::{Engine, HarnessError, state, storage::WorkspaceLock};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const UNITS: [&str; 3] = [
    "job-harness.service",
    "job-harness-sync.service",
    "job-harness-sync.timer",
];
const AGENTS_UNIT: &str = "job-harness-agents.service";
const BROWSER_UNIT: &str = "job-harness-browser.service";
/// The agent host's socket in the user's runtime directory (/run/user/UID, 0700).
pub const AGENTS_SOCKET: &str = "job-harness-agents.sock";

#[derive(Subcommand)]
pub enum ServiceCommand {
    /// Write and enable systemd user units: `jh serve` on a Unix socket only you can reach
    /// and a 15-minute `jh sync`.
    Install,
    /// Write and enable a systemd user unit running `jh agent-host` for this user's ACP
    /// agents, so the app's chat turns keep running while it is away.
    InstallAgents {
        /// NAME=COMMAND: an ACP agent on stdio, e.g. `hermes=hermes acp`; repeatable.
        #[arg(long = "agent", required = true)]
        agents: Vec<String>,
    },
    /// Write and enable a systemd user unit running `jh browser serve`, the jobs browser
    /// that agents reach through `jh browser mcp`. Install Browser Relay first.
    InstallBrowser {
        /// Directory of reviewed files the browser may upload; created if missing.
        #[arg(long)]
        uploads: Option<PathBuf>,
    },
    /// Stop, disable and remove the units written by `install`, `install-agents` and
    /// `install-browser`; the ledger and browser profiles are not touched.
    Uninstall,
}

fn fail(code: &str, message: impl Into<String>) -> anyhow::Error {
    HarnessError::new(code, message).into()
}

fn run(code: &str, command: &mut Command) -> anyhow::Result<String> {
    let shown = format!("{command:?}");
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|err| fail(code, format!("Could not run {shown}: {err}")))?;
    if !output.status.success() {
        return Err(fail(
            code,
            format!(
                "{shown} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Checkpoint the SQLite WAL and commit any change under the exclusive coordinator
/// lock, so no writer can change the ledger between fold and commit; push after
/// releasing it.
///
/// `remote` makes a workspace git-backed on first use (init, origin, upstream). `pull`
/// takes the workspace over from another copy: a fast-forward only, so a copy with
/// changes of its own is never overwritten. One copy is in use at a time; git's refusal
/// of a stale push is the guard.
/// `keep` settles copies that both changed: "this" uploads this copy, "backup" takes the
/// uploaded one. The copy that loses is kept as a `replaced-<commit>` branch.
pub fn sync(
    root: &Path,
    remote: Option<&str>,
    pull: bool,
    keep: Option<&str>,
) -> anyhow::Result<Value> {
    let root = root.canonicalize()?;
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(&root).args(args);
        command
    };
    if run(
        "sync_failed",
        &mut git(&["rev-parse", "--is-inside-work-tree"]),
    )
    .is_err()
    {
        if remote.is_none() {
            return Err(fail(
                "sync_failed",
                format!(
                    "{} is not backed up yet. Create an empty private git repository, then run: jh sync --remote GIT-URL",
                    root.display()
                ),
            ));
        }
        run("sync_failed", &mut git(&["init", "-q", "-b", "main"]))?;
    }
    if let Some(url) = remote {
        match run("sync_failed", &mut git(&["remote", "get-url", "origin"])) {
            Ok(current) if current == url => {}
            Ok(current) => {
                return Err(fail(
                    "sync_failed",
                    format!("This workspace already syncs to {current}."),
                ));
            }
            Err(_) => {
                run("sync_failed", &mut git(&["remote", "add", "origin", url]))?;
            }
        }
    }
    let changed = {
        let _lock = WorkspaceLock::acquire(&root, true)?;
        state::checkpoint(&root)?;
        run("sync_failed", &mut git(&["add", "-A"]))?;
        let changed = !git(&["diff", "--cached", "--quiet"])
            .status()
            .map_err(|err| fail("sync_failed", err.to_string()))?
            .success();
        if changed {
            let mut commit = git(&[]);
            // Keep the owner's identity; fill in only the part that is not configured.
            for (key, fallback) in [
                ("user.name", "Job Harness"),
                ("user.email", "job-harness@localhost"),
            ] {
                if run("sync_failed", &mut git(&["config", key])).is_err() {
                    commit.args(["-c", &format!("{key}={fallback}")]);
                }
            }
            run(
                "sync_failed",
                commit.args(["commit", "-q", "-m", "Sync ledger"]),
            )?;
        }
        if pull || keep.is_some() {
            run("sync_failed", &mut git(&["fetch", "-q", "origin"]))?;
        }
        // Save the losing copy as a branch on the backup before replacing it.
        let save = |rev: &str| -> anyhow::Result<()> {
            let short = run("sync_failed", &mut git(&["rev-parse", "--short", rev]))?;
            let target = format!("{rev}:refs/heads/replaced-{short}");
            run("sync_failed", &mut git(&["push", "-q", "origin", &target]))?;
            Ok(())
        };
        match keep {
            Some("backup") => {
                save("HEAD")?;
                run("sync_failed", &mut git(&["reset", "-q", "--hard", "@{u}"]))?;
            }
            Some("this") => save("@{u}")?,
            Some(other) => {
                return Err(fail(
                    "invalid_arguments",
                    format!("--keep takes this or backup, not {other}"),
                ));
            }
            None if pull => {
                run("sync_failed", &mut git(&["merge", "-q", "--ff-only", "@{u}"])).map_err(|_| {
                    fail(
                        "sync_diverged",
                        "This copy and the backup both changed, so nothing was changed. Pick the one to keep: jh sync --keep this, or jh sync --keep backup. The other is saved as a branch on the backup, not deleted.",
                    )
                })?;
            }
            None => {}
        }
        changed
    };
    let push = if remote.is_some() {
        git(&["push", "-q", "-u", "origin", "HEAD"]).output()
    } else if keep == Some("this") {
        git(&["push", "-q", "--force-with-lease"]).output()
    } else {
        git(&["push", "-q"]).output()
    }
    .map_err(|err| fail("sync_failed", err.to_string()))?;
    if !push.status.success() {
        let stderr = String::from_utf8_lossy(&push.stderr);
        if stderr.contains("[rejected]") || stderr.contains("non-fast-forward") {
            return Err(fail(
                "sync_behind",
                "Another computer saved newer changes, so this copy was not uploaded. Use the workspace on one computer at a time: to continue here, close it on the other computer, then run: jh sync --pull",
            ));
        }
        return Err(fail(
            "sync_failed",
            format!("git push failed: {}", stderr.trim()),
        ));
    }
    let head = run("sync_failed", &mut git(&["rev-parse", "HEAD"]))?;
    Ok(json!({"workspace": root, "committed": changed, "pushed": true, "head": head}))
}

/// systemd `ExecStart` word: quoted, with `%`, `$`, `\` and `"` escaped.
fn unit_word(text: impl std::fmt::Display) -> String {
    let escaped = text
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// Where the user unit's socket is: `RuntimeDirectory=job-harness` under `%t`.
const SOCKET: &str = "job-harness/serve.sock";

pub fn units(binary: &Path, root: &Path) -> [(&'static str, String); 3] {
    let (bin, root) = (unit_word(binary.display()), unit_word(root.display()));
    [
        (
            UNITS[0],
            // The runtime directory is the user's own (/run/user/UID is 0700), so only
            // this user, and sshd forwarding for this user, can reach the 0660 socket.
            format!(
                "[Unit]\nDescription=Job Harness ledger server on a Unix socket\n\n[Service]\nUMask=0077\nRuntimeDirectory=job-harness\nRuntimeDirectoryMode=0700\nExecStart={bin} --root {root} serve --bind unix:%t/{SOCKET}\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n"
            ),
        ),
        (
            UNITS[1],
            format!(
                "[Unit]\nDescription=Commit and push the Job Harness ledger\n\n[Service]\nType=oneshot\nExecStart={bin} --root {root} sync\n"
            ),
        ),
        (
            UNITS[2],
            "[Unit]\nDescription=Sync the Job Harness ledger every 15 minutes\n\n[Timer]\nOnCalendar=*:0/15\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n".to_owned(),
        ),
    ]
}

/// The agent host's user unit; each agent is `NAME=COMMAND`.
pub fn agents_unit(binary: &Path, agents: &[String]) -> String {
    let agents: String = agents
        .iter()
        .map(|agent| format!(" --agent {}", unit_word(agent)))
        .collect();
    format!(
        "[Unit]\nDescription=Job Harness agent host on a Unix socket\n\n[Service]\nUMask=0077\nExecStart={} agent-host --socket %t/{AGENTS_SOCKET}{agents}\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
        unit_word(binary.display())
    )
}

/// The jobs browser's user unit. systemd's PATH lacks ~/.local/bin, so the unit carries
/// the directory `browser-relay` was found in. It restarts even after a clean exit: the
/// browser exits when its last tab is closed in the viewer.
pub fn browser_unit(binary: &Path, relay_dir: &Path, uploads: Option<&Path>) -> String {
    let path = format!("{}:/usr/local/bin:/usr/bin:/bin", relay_dir.display())
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    let uploads = uploads
        .map(|dir| format!(" --uploads {}", unit_word(dir.display())))
        .unwrap_or_default();
    format!(
        "[Unit]\nDescription=Job Harness jobs browser (Browser Relay)\n\n[Service]\nUMask=0077\nEnvironment=\"PATH={path}\"\nExecStart={} browser serve{uploads}\nRestart=always\nRestartSec=5\nKillMode=mixed\nTimeoutStopSec=12\n\n[Install]\nWantedBy=default.target\n",
        unit_word(binary.display())
    )
}

fn config_dir() -> anyhow::Result<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| fail("service_failed", "HOME is not set"))
}

fn systemctl(args: &[&str]) -> anyhow::Result<String> {
    run(
        "service_failed",
        Command::new("systemctl").arg("--user").args(args),
    )
}

/// `root` is resolved only for `install`, so `uninstall` works without a workspace.
pub fn service(
    root: impl FnOnce() -> anyhow::Result<PathBuf>,
    action: ServiceCommand,
) -> anyhow::Result<Value> {
    if !cfg!(target_os = "linux") {
        return Err(fail(
            "service_failed",
            "jh service manages systemd user units and runs on Linux only.",
        ));
    }
    let dir = config_dir()?.join("systemd/user");
    match action {
        ServiceCommand::Install => {
            let root = root()?.canonicalize()?;
            // Refuse a ledger this binary cannot serve before anything is written.
            state::load_for_read(Engine::open(&root)?.root())?;
            let binary = std::env::current_exe()?.canonicalize()?;
            std::fs::create_dir_all(&dir)?;
            for (name, text) in units(&binary, &root) {
                std::fs::write(dir.join(name), text)?;
            }
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", UNITS[0], UNITS[2]])?;
            // Restart so a re-run picks up a new binary or ledger.
            systemctl(&["restart", UNITS[0], UNITS[2]])?;
            let user = std::env::var("USER").unwrap_or_else(|_| "$USER".into());
            let runtime =
                std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/$(id -u)".into());
            let socket = format!("{runtime}/{SOCKET}");
            Ok(json!({
                "units": dir, "workspace": root, "url": format!("unix:{socket}"),
                "next": [
                    format!("Check: curl -fsS --unix-socket {socket} http://localhost/v1/health"),
                    format!("Point agents running as {user} at it, without file access: jh configure --remote unix:{socket}"),
                    format!("Keep services running after logout (needs root): sudo loginctl enable-linger {user}"),
                    format!("Optional, make ledger config read-only (needs root; undo with -i): sudo chattr -R +i {}", root.join("config").display()),
                ]
            }))
        }
        ServiceCommand::InstallAgents { agents } => {
            #[cfg(unix)]
            job_harness_protocol::agent_host::parse_agents(&agents)?;
            let binary = std::env::current_exe()?.canonicalize()?;
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join(AGENTS_UNIT), agents_unit(&binary, &agents))?;
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", AGENTS_UNIT])?;
            systemctl(&["restart", AGENTS_UNIT])?;
            let user = std::env::var("USER").unwrap_or_else(|_| "$USER".into());
            Ok(json!({
                "unit": dir.join(AGENTS_UNIT),
                "next": [
                    format!("Open it from your computer: jh open --ssh {user}@SERVER"),
                    format!("Keep it running after logout (needs root): sudo loginctl enable-linger {user}"),
                ]
            }))
        }
        ServiceCommand::InstallBrowser { uploads } => {
            let relay = std::env::var_os("PATH")
                .iter()
                .flat_map(std::env::split_paths)
                .find(|dir| dir.join("browser-relay").is_file())
                .ok_or_else(|| {
                    fail(
                        "service_failed",
                        "browser-relay is not on PATH. Install Browser Relay first: https://github.com/machineyearningengineer/browser-relay/blob/main/docs/INSTALL.md",
                    )
                })?;
            let uploads = match uploads.or_else(crate::host::uploads_dir) {
                Some(dir) => {
                    std::fs::create_dir_all(&dir)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
                    }
                    Some(dir.canonicalize()?)
                }
                None => None,
            };
            let binary = std::env::current_exe()?.canonicalize()?;
            std::fs::create_dir_all(&dir)?;
            std::fs::write(
                dir.join(BROWSER_UNIT),
                browser_unit(&binary, &relay, uploads.as_deref()),
            )?;
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", BROWSER_UNIT])?;
            systemctl(&["restart", BROWSER_UNIT])?;
            let user = std::env::var("USER").unwrap_or_else(|_| "$USER".into());
            Ok(json!({
                "unit": dir.join(BROWSER_UNIT),
                "next": [
                    "Check: jh browser status".to_owned(),
                    "Regenerate agent config to include the browser: jh connect mcp --servers".to_owned(),
                    format!("Keep it running after logout (needs root): sudo loginctl enable-linger {user}"),
                    format!("Host settings such as BROWSER_RELAY_FULL go in a drop-in: systemctl --user edit {BROWSER_UNIT}"),
                ]
            }))
        }
        ServiceCommand::Uninstall => {
            // Units may already be gone; removal below is what makes a re-run safe.
            let _ = systemctl(&[
                "disable",
                "--now",
                UNITS[0],
                UNITS[2],
                AGENTS_UNIT,
                BROWSER_UNIT,
            ]);
            let _ = systemctl(&["stop", UNITS[1]]);
            let mut removed = Vec::new();
            for name in UNITS.into_iter().chain([AGENTS_UNIT, BROWSER_UNIT]) {
                if std::fs::remove_file(dir.join(name)).is_ok() {
                    removed.push(name);
                }
            }
            systemctl(&["daemon-reload"])?;
            Ok(json!({"removed": removed}))
        }
    }
}

/// Desktop arguments: the SSH target, and optionally its key, the server's ledger
/// socket and its agent host socket.
fn app_args(
    ssh: &str,
    identity: Option<&Path>,
    socket: Option<&str>,
    agents_socket: Option<&str>,
    owner: Option<&str>,
) -> anyhow::Result<Vec<std::ffi::OsString>> {
    let mut args: Vec<std::ffi::OsString> = vec!["--ssh".into(), ssh.into()];
    if let Some(identity) = identity {
        args.extend(["--identity".into(), std::path::absolute(identity)?.into()]);
    }
    for (flag, value) in [
        ("--socket", socket),
        ("--agents-socket", agents_socket),
        ("--owner", owner),
    ] {
        if let Some(value) = value {
            args.extend([flag.into(), value.into()]);
        }
    }
    Ok(args)
}

/// Start the desktop app on a server, in a window of its own beside any already open.
/// The app opens and supervises its own SSH connection, so this only launches it. The
/// arguments are remembered, so `jh open` alone, or clicking the app, reopens every
/// recent server.
pub fn open(
    ssh: Option<&str>,
    identity: Option<&Path>,
    socket: Option<&str>,
    agents_socket: Option<&str>,
    owner: Option<&str>,
) -> anyhow::Result<Value> {
    let opens = match ssh {
        Some(ssh) => {
            let args = app_args(ssh, identity, socket, agents_socket, owner)?;
            crate::host::recent_opens(Some(&args))?
                .into_iter()
                .take(1)
                .collect()
        }
        None => crate::host::recent_opens(None)?,
    };
    if opens.is_empty() {
        return Err(fail(
            "open_failed",
            "No server opened yet. Run: jh open --ssh user@server",
        ));
    }
    // Run the desktop binary itself, once per server, so each gets its own window. Prefer
    // one next to this binary, then the macOS app bundle, then PATH.
    let sibling = std::env::current_exe()?.with_file_name("job-harness-desktop");
    let bundle = PathBuf::from("/Applications/Job Harness.app/Contents/MacOS/job-harness-desktop");
    let binary = [sibling, bundle]
        .into_iter()
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("job-harness-desktop"));
    for args in &opens {
        Command::new(&binary)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                fail(
                    "open_failed",
                    format!("The desktop app did not start ({err}). Install the Job Harness desktop app."),
                )
            })?;
    }
    Ok(json!({"opened": opens}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_quote_paths_and_serve_a_private_socket() {
        let [serve, sync, timer] = units(
            Path::new("/opt/jh bin/job-harness"),
            Path::new("/data/100% $ledger"),
        );
        assert_eq!(serve.0, "job-harness.service");
        assert!(
            serve
                .1
                .contains("UMask=0077\nRuntimeDirectory=job-harness\nRuntimeDirectoryMode=0700\n")
        );
        assert!(serve.1.contains(
            "ExecStart=\"/opt/jh bin/job-harness\" --root \"/data/100%% $$ledger\" serve --bind unix:%t/job-harness/serve.sock\n"
        ));
        assert!(!serve.1.contains("TOKEN"));
        assert!(serve.1.contains("WantedBy=default.target"));
        assert!(sync.1.contains("Type=oneshot\nExecStart=\"/opt/jh bin/job-harness\" --root \"/data/100%% $$ledger\" sync\n"));
        assert_eq!(timer.0, "job-harness-sync.timer");
        assert!(timer.1.contains("OnCalendar=*:0/15\n"));
        assert!(timer.1.contains("WantedBy=timers.target"));
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn sync_checkpoints_commits_only_changes_and_pushes() {
        let t = tempfile::tempdir().unwrap();
        let (remote, ledger) = (t.path().join("remote.git"), t.path().join("ledger"));
        git(
            t.path(),
            &["init", "-q", "--bare", remote.to_str().unwrap()],
        );
        crate::onboarding::demo(&ledger).unwrap();
        git(&ledger, &["init", "-q"]);
        git(
            &ledger,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(
            &ledger,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "start",
            ],
        );
        git(&ledger, &["push", "-q", "-u", "origin", "HEAD"]);

        let first = sync(&ledger, None, false, None).unwrap();
        assert_eq!(first["committed"], true);
        // The WAL was folded into the committed database file.
        let wal = ledger.join("applications/operations/harness.sqlite-wal");
        assert!(!wal.exists() || std::fs::metadata(&wal).unwrap().len() == 0);
        let pushed = run(
            "t",
            Command::new("git")
                .arg("-C")
                .arg(&remote)
                .args(["rev-parse", "HEAD"]),
        )
        .unwrap();
        assert_eq!(first["head"], pushed);
        let listed = run(
            "t",
            Command::new("git").arg("-C").arg(&remote).args([
                "ls-tree",
                "-r",
                "--name-only",
                "HEAD",
            ]),
        )
        .unwrap();
        assert!(listed.lines().any(|path| path == state::DB_REL_PATH));

        let second = sync(&ledger, None, false, None).unwrap();
        assert_eq!(second["committed"], false);
        assert_eq!(second["head"], first["head"]);
    }

    /// A pre-push hook waits until the test takes the exclusive lock, which only
    /// succeeds if sync released it before pushing.
    #[cfg(unix)]
    #[test]
    fn sync_releases_the_lock_before_pushing() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let (remote, ledger) = (t.path().join("remote.git"), t.path().join("ledger"));
        git(
            t.path(),
            &["init", "-q", "--bare", remote.to_str().unwrap()],
        );
        crate::onboarding::demo(&ledger).unwrap();
        git(&ledger, &["init", "-q"]);
        git(
            &ledger,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(
            &ledger,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "start",
            ],
        );
        git(&ledger, &["push", "-q", "-u", "origin", "HEAD"]);
        let (pushing, release) = (t.path().join("pushing"), t.path().join("release"));
        let hook = ledger.join(".git/hooks/pre-push");
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\ntouch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.1; done\n",
                pushing.display(),
                release.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let syncing = std::thread::spawn({
            let ledger = ledger.clone();
            move || {
                sync(&ledger, None, false, None)
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            }
        });
        while !pushing.exists() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn({
            let ledger = ledger.clone();
            move || {
                let lock = WorkspaceLock::acquire(&ledger, true);
                let _ = sender.send(lock.is_ok());
            }
        });
        let locked = receiver.recv_timeout(std::time::Duration::from_secs(10));
        std::fs::write(&release, b"").unwrap();
        assert_eq!(
            locked,
            Ok(true),
            "sync held the ledger lock during git push"
        );
        syncing.join().unwrap().unwrap();
    }

    #[test]
    fn open_passes_the_server_and_its_sockets_to_the_app() {
        assert_eq!(
            app_args("bot@server", None, None, None, None).unwrap(),
            ["--ssh", "bot@server"]
        );
        let id = std::path::absolute("/keys/id").unwrap();
        let args = app_args(
            "bot@server",
            Some(&id),
            Some("/run/jh/serve.sock"),
            Some("/run/user/1/agents.sock"),
            Some("owner@server"),
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "--ssh",
                "bot@server",
                "--identity",
                id.to_str().unwrap(),
                "--socket",
                "/run/jh/serve.sock",
                "--agents-socket",
                "/run/user/1/agents.sock",
                "--owner",
                "owner@server"
            ]
        );
    }

    #[test]
    fn the_agent_host_unit_quotes_each_agent() {
        let unit = agents_unit(
            Path::new("/bin/jh"),
            &["bot=hermes -p bot acp".into(), "x=run 100%".into()],
        );
        assert!(unit.contains("[Service]\nUMask=0077\n"));
        assert!(unit.contains(
            "ExecStart=\"/bin/jh\" agent-host --socket %t/job-harness-agents.sock --agent \"bot=hermes -p bot acp\" --agent \"x=run 100%%\"\n"
        ));
        assert!(unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn the_browser_unit_finds_relay_and_quotes_uploads() {
        let unit = browser_unit(
            Path::new("/bin/jh"),
            Path::new("/home/a/.local/bin"),
            Some(Path::new("/home/a/up 100%")),
        );
        assert!(
            unit.contains("Environment=\"PATH=/home/a/.local/bin:/usr/local/bin:/usr/bin:/bin\"\n")
        );
        assert!(
            unit.contains("ExecStart=\"/bin/jh\" browser serve --uploads \"/home/a/up 100%%\"\n")
        );
        assert!(unit.contains("Restart=always\n"));
        let bare = browser_unit(Path::new("/bin/jh"), Path::new("/x"), None);
        assert!(bare.contains("ExecStart=\"/bin/jh\" browser serve\n"));
    }

    fn code(err: anyhow::Error) -> String {
        err.downcast_ref::<HarnessError>().unwrap().code.clone()
    }

    /// One copy in use at a time: the first sync backs a new workspace up, the other
    /// machine clones it, a stale copy's push is refused, and `--pull` takes over only
    /// a copy with no changes of its own.
    #[test]
    fn sync_hands_a_workspace_over_between_machines() {
        let t = tempfile::tempdir().unwrap();
        let (remote, laptop, server) = (
            t.path().join("remote.git"),
            t.path().join("laptop"),
            t.path().join("server"),
        );
        let url = remote.to_str().unwrap();
        // Name the branch: a clone of a bare repo on git's default `master` checks out nothing.
        git(t.path(), &["init", "-q", "--bare", "-b", "main", url]);
        crate::onboarding::demo(&laptop).unwrap();
        assert_eq!(
            sync(&laptop, Some(url), false, None).unwrap()["committed"],
            true
        );
        git(t.path(), &["clone", "-q", url, server.to_str().unwrap()]);

        std::fs::write(server.join("context/server-note.md"), "moved").unwrap();
        sync(&server, None, false, None).unwrap();
        std::fs::write(laptop.join("context/stale-note.md"), "late").unwrap();
        assert_eq!(
            code(sync(&laptop, None, false, None).unwrap_err()),
            "sync_behind"
        );
        // The stale copy has its own change, so taking over would lose it.
        assert_eq!(
            code(sync(&laptop, None, true, None).unwrap_err()),
            "sync_diverged"
        );

        let fresh = t.path().join("fresh");
        git(t.path(), &["clone", "-q", url, fresh.to_str().unwrap()]);
        std::fs::write(server.join("context/later.md"), "later").unwrap();
        sync(&server, None, false, None).unwrap();
        sync(&fresh, None, true, None).unwrap();
        assert!(fresh.join("context/later.md").is_file());

        // Settle the split: keep this copy, and the backup's version survives as a branch.
        sync(&laptop, None, false, Some("this")).unwrap();
        std::fs::write(fresh.join("context/fresh-note.md"), "mine").unwrap();
        sync(&fresh, None, true, Some("backup")).unwrap();
        assert!(fresh.join("context/stale-note.md").is_file());
        assert!(!fresh.join("context/later.md").exists());
        let branches = Command::new("git")
            .args(["--git-dir", url, "branch", "--list", "replaced-*"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&branches.stdout).lines().count(), 2);
    }

    #[test]
    fn sync_outside_git_fails_clearly() {
        let t = tempfile::tempdir().unwrap();
        let err = sync(t.path(), None, false, None).unwrap_err();
        let err = err.downcast_ref::<HarnessError>().unwrap();
        assert_eq!(err.code, "sync_failed");
        assert!(err.message.contains("jh sync --remote"));
    }
}
