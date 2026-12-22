# Run on a Linux server

Keep the ledger on an always-on Linux machine, back it up to git every 15 minutes, and open it from the desktop app over SSH. Nothing listens on a network port.

## Set up

On the server, with the ledger in a git repository you can push to:

```sh
curl -fsSL https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.sh | sh
git clone <ledger-git-url> "$HOME/ledger"
~/.local/bin/jh --root "$HOME/ledger" service install
```

For a new ledger, create an empty private repository and run `jh --root "$HOME/ledger" init`, then `jh --root "$HOME/ledger" sync --remote <ledger-git-url>`.

`jh service install` writes and enables three systemd **user** units in `~/.config/systemd/user/`. It is safe to re-run (do so to change the ledger).

| Unit | Runs |
|---|---|
| `job-harness.service` | `jh --root <ledger> serve --bind unix:$XDG_RUNTIME_DIR/job-harness/serve.sock` |
| `job-harness-sync.service` | `jh --root <ledger> sync` ([how sync works](BACKUP.md)) |
| `job-harness-sync.timer` | the sync, every 15 minutes |

`jh serve` listens only on a Unix socket. There is no TCP port and no token: file permissions decide who can call it. The socket is mode 0660 inside a 0700 directory in your runtime directory, so only you (and SSH sessions logged in as you) can reach it.

It prints two root-only follow-ups for you to run:

- `sudo loginctl enable-linger <user>` keeps the units running after you log out.
- `sudo chattr -R +i <ledger>/config` makes the config read-only, even to agents running as you (undo with `chattr -R -i`).

Check it with `systemctl --user status job-harness` or `curl -fsS --unix-socket "$XDG_RUNTIME_DIR/job-harness/serve.sock" http://localhost/v1/health`. Sync logs: `journalctl --user -u job-harness-sync`.

## Agents without file access (remote mode)

An agent that can read or write the ledger's files can edit `harness.sqlite` or `config/` directly and skip every rule. To prevent that, run the ledger and `jh serve` as one user and the agent as another that cannot read the ledger, and point the agent's `jh` at the socket:

```sh
jh configure --remote unix:/run/job-harness/ledger/serve.sock
```

`jh call` and `jh mcp` then send every tool call to the server instead of opening files (or set `JOB_HARNESS_REMOTE_URL`; an explicit `--root` still opens a local ledger). Put the server in a system unit with its own group and add the agent's user, and the user you SSH in as, to that group. For a ledger user `ledger`, group `jh-ledger` and ledger at `/srv/ledger`:

```ini
# /etc/systemd/system/jh-serve.service
[Unit]
Description=Job Harness server for one ledger
RequiresMountsFor=/srv/ledger
[Service]
User=ledger
Group=jh-ledger
UMask=0077
RuntimeDirectory=job-harness/ledger
RuntimeDirectoryMode=0750
ExecStart=/usr/local/bin/job-harness --root /srv/ledger serve --bind unix:/run/job-harness/ledger/serve.sock
Restart=on-failure
RestartSec=10
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
ReadWritePaths=/srv/ledger
[Install]
WantedBy=multi-user.target
```

```sh
sudo groupadd --system jh-ledger
sudo usermod -aG jh-ledger agent
sudo systemctl enable --now jh-serve.service
```

Members of `jh-ledger` can call the server (directory 0750, socket 0660) and have its full tool access; nobody else can. Keep the ledger directory itself at 0700 so the group reaches only the socket.

Paths in tool arguments (`cv_path`, `vacancy_text_path`) are paths in the server's ledger. An agent that can't write there saves a job ad, answers file or screenshot with `save_artifact` (base64, up to 5 MB) and passes the returned path on, and reads a frozen CV with `read_artifact`. Neither can overwrite a file or reach `config/` or the store. If the server is unreachable, calls return `remote_unavailable`; repeat a write with the same `idempotency_key` to get its recorded result.

## Open it from your computer

With `jh` and the desktop app installed locally (macOS or Linux):

```sh
jh open --ssh user@server
```

Add `--identity ~/.ssh/key` if needed, and `--socket PATH` for a socket other than the `jh service install` one (e.g. `/run/job-harness/ledger/serve.sock`). Each server opens in its own window, and the app remembers the last five (never credentials), so `jh open` alone or clicking the app reopens them.

The app keeps its own OpenSSH connection per window and forwards the server's sockets to local Unix sockets in a private 0700 folder; nothing listens on a local TCP port. Your `~/.ssh/config`, agent, ProxyJump and known_hosts apply. If the connection drops, it retries with backoff (1–60 s):

- **Reconnecting** (after ~5 s): a banner appears and the board is read-only.
- **Offline** (after 30 s): changes and chat are disabled, nothing is queued, and **Retry** is offered.

The board reloads when the connection is back.

## Chat with an agent on the server

The app's chat talks to agents running **on the server**, through `jh agent-host`. Any [Agent Client Protocol](https://agentclientprotocol.com) (ACP) agent works: `hermes acp`, `gemini --experimental-acp`, the ACP adapters for Claude Code and Codex, or your own. As the agent's user:

```sh
jh service install-agents --agent hermes="hermes acp"
```

This starts `job-harness-agents.service`, which runs `jh agent-host --socket $XDG_RUNTIME_DIR/job-harness-agents.sock --agent NAME=COMMAND` (repeat `--agent` for more; each runs with `sh -lc`). The socket is 0600, so only you can use it. The app forwards it over the same SSH connection (`--agents-socket PATH` for another) and chats with the first agent that starts.

### Connect an ACP client

Use `jh acp --agent NAME` as the client's stdio command. For a remote host use
`ssh -T -o ForwardAgent=no user@server 'exec ~/.local/bin/jh acp --agent NAME'`.
Choose any name registered above. Only the chosen agent starts. Sign in on
the server first. The client can list, load and resume sessions when the
agent supports those methods. Never replay a prompt to find out if it finished.

A client that keeps its chat across a dropped connection can take a running
turn back without restarting it. Each event carries its host seq in
`_meta["org.job-harness/acp-seq"]` and the host's run in
`_meta["org.job-harness/acp-boot"]`; each opened session carries both as well.
A new boot means a new host, with its seq counted from 1 again. After reconnecting, send `session/resume`
with `_meta["org.job-harness/acp-reattach"] = {"tag","boot","after","seen","prompt"}`:
the session's tag and boot, the last seq seen before the open prompt was sent,
the last seq seen at all, and that prompt's request ID (or null). The agent is not
called, and the resume answers once the replay is through. The client gets the
events after `seen` and then the prompt's answer when
its turn ends, or error -32003 if the prompt never reached the host. A question
still open gets the same ID again. Error -32002 means the host restarted: resume
the session normally. `_meta["org.job-harness/acp-gap"]` means some events were lost.

The host ignores client launch paths and MCP commands. Pin a working directory
with `--cwd /absolute/path`. To add session-specific tools, pass
`--mcp-config /absolute/path/servers.json` with a trusted array like this.

```json
[{"name":"tools","command":"/usr/local/bin/latch","args":["mcp","serve"]}]
```

Each new, loaded or resumed attachment gets a fresh UUID in
`_meta["org.job-harness/acp-session"]` and `ACP_SESSION_TAG` on its configured
stdio servers. Agents must support per-session MCP and honor the server
configuration for Latch and Browser Relay to receive it. The UUID helps
match operator cards and browser events. ACP permission answers never decide
Latch gates.

### Session lifetime

The server owns each turn.

- A turn keeps going while the app is closed or offline; on reconnect the app picks up where it left off. Each session keeps its last 1,000 events (up to 4 MB).
- If the host crashes, the turn in flight is lost; agents that support `session/load` keep the conversation. An update never cuts a turn off: see [Update](#update).
- Permission requests from the agent appear in the chat. Unanswered ones are cancelled after 10 minutes.
- An idle agent with no app attached stops after 30 minutes and restarts on the next message.
- A session with nothing running for 10 minutes is closed in an agent that can reopen it, so its MCP servers and connections are freed; the next message reopens it with the same servers.

Images, the session list, fast mode and model choice appear when the agent supports them. The agent uses its own tools on the server; the host does not lend it file or terminal access.

<details>
<summary><strong>Agent host protocol</strong> (for other clients)</summary>

One JSON object per line on the socket:

| Request | Answer |
|---|---|
| `{"id":1,"op":"agents"}` | `{"id":1,"result":{"agents":[{"name","init"}]}}`, `init` being the agent's `initialize` result (or `"error"`) |
| `{"id":2,"op":"call","agent","method","params"}` | the ACP result or error, e.g. for `session/new`, `session/prompt`, `session/list`, `session/load`, `session/set_config_option` |
| `{"op":"notify","agent","method","params"}` | none; e.g. `session/cancel` |
| `{"op":"respond","agent","request","result"}` | none; answers `session/request_permission` (first answer wins) |
| `{"id":3,"op":"attach","agent","session","after":N}` | `{"id":3,"result":{"gap","latest"}}`, then each event after `N`: `{"agent","session","seq","msg"}` for `session/update` and permission requests, `{…,"resolved"}` when one is answered, `{…,"end"}` with the prompt's result when a turn ends |

</details>

## Mail and calendar the agent can only ask for

In remote mode you can give an agent Gmail and Google Calendar without letting it send anything on its own. `jh serve` holds the credential (through [Executor](https://executor.sh)) and offers one tool, `mail`. Anything that reaches other people runs only when **you** asked for it, either in a chat message you typed or by approving that exact request, both through a login the agent cannot use. Every request and outcome is recorded in the ledger.

**Connect**, as the ledger's user:

```sh
sudo -u ledger jh mail connect --account you@example.com
```

Open the printed link and approve. The refresh token is stored in that user's `~/.config/job-harness/mail.json` (0600), never in the ledger, output or logs. `--dry-run` connects a fake account to try the gate first.

**Call it** from the agent: `jh call mail --input '{"action":ACTION,"input":{...}}'`. The account is always the connected one; write actions take only their own fields (no `from` alias, no other calendar).

| Actions | When they run |
|---|---|
| `gmail.search`, `gmail.readThread`, `gmail.readMessage`, `gmail.attachment`, `gmail.labels`, `gmail.draft`, `gmail.modify` (no trash or spam), `calendar.agenda`, `calendar.calendars`, `calendar.freeBusy` | always |
| `gmail.send`, `calendar.respond`, `calendar.createEvent` | only when your own chat message asked for it; otherwise held for your approval. Need an `idempotency_key`. |

**When a chat message counts.** Before each message you type reaches the agent, the app passes its text to the server through the owner login. `jh call` finds the chat session from `HERMES_SESSION_ID` or `JOB_HARNESS_SESSION`. A gated action runs at once only if your latest message in that session, sent in the last 10 minutes and not already used:

- asks for it as a verb: send, reply, respond or email ("the email from Jane" asks for nothing); accept, rsvp or confirm; decline; maybe; book, schedule, create, invite or add;
- has no word holding it back or making it a question: not, no, never, any "n't", wait, hold, later, draft, without, unless, should, shall, would, whether, if;
- names everyone it reaches: each recipient, cc, bcc and attendee by full address. A reply's sender may be named by name or company; an invitation by its organiser or a word of its title.

One message allows one action. Pasted or quoted text, app-written prompts, cron jobs and phone chats never count.

**Otherwise it waits for you.** The call returns `needs_owner` with the request's id, a preview and the reason (`why_ask`, e.g. "eve@example.com is not named in your message"); a send is also saved as a draft. Sends must name every recipient (`to`, `cc`, `bcc`; no `replyAll`). The same `idempotency_key` is the same request, and after you answer it returns the recorded outcome. One whose outcome was never recorded returns `outcome_unknown` and is not retried. Up to 20 requests wait for up to an hour in `jh serve`'s memory; a restart drops them (a send's draft stays in Gmail).

**Approving requests.** Only the owner socket can, and it trusts one local user, checked with `SO_PEERCRED`:

```sh
jh --root /srv/ledger serve --bind unix:/run/job-harness/ledger/serve.sock \
  --owner owner --owner-socket /run/job-harness/ledger/owner.sock
```

If `jh serve` is in the owner user's group (systemd `SupplementaryGroups=owner`), `owner.sock` is 0660 in that group; otherwise 0666. The socket directory must let the owner reach `owner.sock` (e.g. 0751) while `serve.sock` stays 0660. Give the `owner` user (not the agent's user) a shell, no password, and only your own computer's key with a forced command:

```text
# ~owner/.ssh/authorized_keys
restrict,from="YOUR.COMPUTER.IP",command="jh presence --socket /run/job-harness/ledger/owner.sock" ssh-ed25519 AAAA... you@laptop
```

`jh presence` accepts only `pending`, `approve ID`, `discard ID` and `said SESSION BASE64`. The app makes its own owner key on first use, at `~/Library/Application Support/Job Harness/owner_ed25519` (`~/.config/job-harness/` on Linux); put its `.pub` in that line, not a key anything else uses.

Open the app with `jh open --ssh agent@server --owner owner@server`. After each chat turn it shows the newest request in its own card, recipients and subject first and the exact body below. **Send** (or Answer, Create) runs it, **Discard** drops it. The agent's own prompts cannot replace or close that card. Requests from cron jobs or phone chats appear after your next chat turn.

**Never forward your SSH agent to the agent's login** (`AllowAgentForwarding no` for it in `sshd_config`; the app passes `ForwardAgent=no`), or the agent's user could log in as the owner. `from=` blocks that too.

**Audit.** The ledger's event log has every request under tool `mail_gate` (`jh call list_events`): the full request; a `begun:` event before each call that runs, saying "approved" or quoting the chat message; the outcome after it (or `discarded`); and drafts and mailbox changes the agent made itself.

## Update

Re-run the installer on the server; it replaces the binary and restarts `job-harness.service` if it is running:

```sh
curl -fsSL https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.sh | sh
```

Nothing running is interrupted:

- The agent host notices its binary was replaced. Once no turn is running it refuses new work for a moment, stops with status 75, and systemd starts the new build. Connected chats (`jh acp`) wait up to a minute for it and carry on: each session reopens with the same directory and MCP servers, without its history sent again. A host can also hang up on a chat that reads too slowly; `jh acp` then attaches to the same host again, without repeating an event, and its open prompt still gets its answer.
- A ledger call made while `jh serve` restarts waits up to 30 seconds for it. In an MCP session, calls soon after an outage that long wait only about two seconds.

Pin a version with `JOB_HARNESS_VERSION=v0.6.0` before `sh`. If the ledger and binary disagree on format, every command says which version the ledger needs; nothing is converted automatically.

## Remove

To keep the jobs browser running too, install [Browser Relay](BROWSER-RELAY.md) and run `jh service install-browser`. It starts `job-harness-browser.service` (`jh browser serve`). Put host settings, such as `BROWSER_RELAY_FULL` for a specific Chrome, in a drop-in with `systemctl --user edit job-harness-browser`.

`jh service uninstall` stops and removes the units, including the agent host's and the browser's; browser profiles stay. The ledger and its git history stay as they are.
