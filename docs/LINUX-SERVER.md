# Run Job Harness on a Linux server

Keep the ledger on an always-on Linux machine, serve it on a Unix socket, back it
up to git every 15 minutes, and open it from the desktop app over SSH. Nothing
listens on a network port.

## Set up (on the server)

The ledger is a git repository (any remote you can push to). Then:

```sh
curl -fsSL https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.sh | sh
git clone <ledger-git-url> "$HOME/ledger"
~/.local/bin/jh --root "$HOME/ledger" service install
```

For a brand-new ledger, create an empty private git repository, then back it up
once; later runs of `jh sync` push to it:

```sh
~/.local/bin/jh --root "$HOME/ledger" init
~/.local/bin/jh --root "$HOME/ledger" sync --remote <ledger-git-url>
```

`jh service install` writes three systemd **user** units to `~/.config/systemd/user/`
and enables them:

| Unit | Runs |
|---|---|
| `job-harness.service` | `jh --root <ledger> serve --bind unix:$XDG_RUNTIME_DIR/job-harness/serve.sock` |
| `job-harness-sync.service` | `jh --root <ledger> sync` |
| `job-harness-sync.timer` | the sync every 15 minutes |

It refuses a ledger this binary cannot read, uses the absolute path of the binary,
and is safe to re-run (to change the ledger, run it again).

On a Unix socket, file permissions are the access control; there is no token.
`jh serve` makes the socket mode 0660 and replaces a stale socket, never another
file. systemd creates the socket's directory (`RuntimeDirectory=job-harness`, mode
0700) inside your runtime directory, which only you can enter, so only you, and SSH
sessions logged in as you, can call it.

It prints, but does not run, two root-only follow-ups:

- `sudo loginctl enable-linger <user>` keeps the units running after you log out.
- `sudo chattr -R +i <ledger>/config` makes the ledger's config read-only, even to
  agents running as you (undo with `chattr -R -i`).

Check it: `curl -fsS --unix-socket "$XDG_RUNTIME_DIR/job-harness/serve.sock" http://localhost/v1/health`
and `systemctl --user status job-harness`.

`jh serve` listens only on a Unix socket (`--bind unix:PATH`); there is no TCP port
and no token. Other computers reach it over SSH, below.

## Agents without file access (remote mode)

An agent that can read or write the ledger's files can edit `harness.sqlite` or
`config/` directly and skip every rule Job Harness enforces. To stop that, run the
ledger and `jh serve` as one user and the agent as another that cannot read the ledger,
and point the agent's `jh` at the server's socket:

```sh
jh configure --remote unix:/run/job-harness/ledger/serve.sock
```

From then on `jh call` and `jh mcp` send every tool call to the server's `/v1/call`
instead of opening files. The agent needs to reach the socket, not the files: put the
server in a system unit with its own group, and add the agent's user (and the user you
SSH in as) to that group. For a ledger user `ledger`, a group `jh-ledger` and a ledger
at `/srv/ledger`:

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

The directory is `ledger:jh-ledger` mode 0750 and the socket 0660, so members of
`jh-ledger` can call the server and nobody else can. `UMask=0077` keeps the files the
server writes readable by the ledger user alone; keep the ledger's own directory
private (mode 0700) too, so the group reaches the socket and nothing else. Anyone in
the group has the server's full tool access.

Use the
environment instead of host settings with `JOB_HARNESS_REMOTE_URL`. An explicit `--root` still opens a local ledger. Paths in
tool arguments, such as `cv_path` or `vacancy_text_path`, are paths in the server's
ledger. An agent that can't write there saves a job ad, answers file or screenshot with
`save_artifact` (base64, at most 5 MB) and passes the returned path on. It reads a frozen
CV to upload with `read_artifact`. Neither tool can overwrite a file, or reach `config/`
or the coordinator. If the server cannot be reached, the call returns `remote_unavailable`; repeat a
write with the same `idempotency_key` to read its recorded result.

## Sync

`jh sync` checkpoints the SQLite coordinator (`applications/operations/harness.sqlite`)
through Job Harness itself, so no `sqlite3` CLI is needed, then runs `git add -A`,
commits only if something changed, and pushes. It holds the coordinator's exclusive
lock from the checkpoint through the commit, so no write lands between them, and
releases it before the push. If another process (the desktop app, an agent) is
still reading the database so the checkpoint cannot fold everything in, it fails
with `checkpoint_incomplete` instead of committing a stale `harness.sqlite`; the
next run retries. It exits non-zero with the failing step if anything goes wrong;
see `journalctl --user -u job-harness-sync`. The commit uses your git
`user.name` and `user.email`, falling back to `Job Harness` and
`job-harness@localhost` for whichever is not set.

### Move between computers

Use the ledger on one computer at a time. To move it, run `jh sync` where it is
now and stop using it there (on a server, `systemctl --user stop job-harness
job-harness-sync.timer`). On the other computer, `git clone` it the first time
(then `jh setup --workspace PATH`), or run `jh sync --pull` in the copy it already
has. Git is the guard: a copy that missed newer changes cannot push
(`sync_behind`), and `--pull` only fast-forwards, so it never overwrites work
(`sync_diverged` when both copies changed: run `jh sync --keep this` or
`--keep backup`, and the other copy is saved as a `replaced-*` branch).

## Open it from your computer

With `jh` and the desktop app installed locally (macOS or Linux):

```sh
jh open --ssh user@server
```

Add `--identity ~/.ssh/key` if needed, and `--socket PATH` when the ledger's socket
is not the `jh service install` one (for example `/run/job-harness/ledger/serve.sock`).
`jh open` only starts the desktop app (`job-harness-desktop` next to `jh`, then
`/Applications/Job Harness.app`, then `PATH`) with these arguments, in a window of
its own: open a second server (another user on the same host, say) and both stay
open. It remembers the last five servers' arguments (never credentials) in your
host settings, so `jh open` alone, or clicking the app, reopens each in its own
window.

The app keeps its own SSH connection, as T3 Code and Hermes do: one OpenSSH
ControlMaster per window (`ServerAliveInterval=15`, `ServerAliveCountMax=3`,
`BatchMode=yes`, `ExitOnForwardFailure=yes`) with its control socket in a private
0700 folder, and forwards local Unix sockets in that folder to the server's ledger
and agent host sockets with `ssh -O forward`. Nothing listens on a local TCP port, so other users of your
computer cannot reach it. Your `~/.ssh/config`, agent, ProxyJump and known_hosts apply.

The app checks the connection with `ssh -O check` and restarts the master when it
dies, with backoff from 1 to 60 seconds:

- **Connected:** the board is live.
- **Reconnecting:** after about 5 seconds a "Reconnecting…" banner appears. The board
  shows what it last loaded, read-only.
- **Offline:** after 30 seconds the banner says so and offers **Retry**. Changes and
  chat sends are disabled, and nothing is queued for later. The app keeps retrying.

When the connection is back, the board reloads. Quitting the app stops its master.

## Chat with an agent on the server

The app's chat talks to agents **on the server**, where they and their settings
live, through `jh agent-host`. It speaks the
[Agent Client Protocol](https://agentclientprotocol.com) (ACP: JSON-RPC over
stdio), so any ACP agent works: `hermes acp`, `gemini --experimental-acp`, the ACP
adapters for Claude Code and Codex, or your own. Run it as the agent's user:

```sh
jh service install-agents --agent hermes="hermes acp"
```

That writes and starts `job-harness-agents.service`, a systemd user unit running
`jh agent-host --socket $XDG_RUNTIME_DIR/job-harness-agents.sock --agent NAME=COMMAND`
(repeat `--agent` for more; each command runs with `sh -lc`). The socket is mode
0600 in your runtime directory, so only you and SSH sessions logged in as you can
use it. The app forwards it over the same SSH connection as the ledger
(`--agents-socket PATH` for another one) and chats with the first agent that starts.

The host, not the app, owns each turn, as T3 Code's server does:

- A turn goes on while the app is offline or closed. When the app reconnects it
  re-attaches from the last event it showed, so nothing is lost or repeated.
- Each session keeps its last 1000 events (at most 4 MB) for this. An app away for
  longer is told part of the reply is gone, and can reopen the session from the list.
- If the host itself restarts, a turn in flight is lost. Agents that support
  `session/load` (Hermes does) keep the conversation, so you can reopen it.
- A permission request from the agent shows in the chat panel with its options. One
  nobody answers is cancelled after 10 minutes; the turn goes on.
- An agent with no app attached and nothing to do for 30 minutes is stopped, and
  started again on the next message.

What chat offers comes from each agent's `initialize` answer: images when it accepts
image prompts, the session list when it can list and load sessions, fast mode when
a session config option offers `fast`, and models from its model option. The host
declines the client file-system and terminal capabilities: the agent uses its own
tools on the server. With no agent host on the server, the board works as usual and
the chat panel says how to start one.

### The protocol (for other clients and agents)

Any ACP agent on stdio can be added with `--agent`. A client talks to the host with
one JSON object per line on the socket:

| Request | Answer |
|---|---|
| `{"id":1,"op":"agents"}` | `{"id":1,"result":{"agents":[{"name","init"}]}}`, `init` being the agent's `initialize` result (or `"error"`) |
| `{"id":2,"op":"call","agent","method","params"}` | the ACP result or error, e.g. for `session/new`, `session/prompt`, `session/list`, `session/load`, `session/set_config_option` |
| `{"op":"notify","agent","method","params"}` | none; e.g. `session/cancel` |
| `{"op":"respond","agent","request","result"}` | none; answers `session/request_permission` (the first answer wins) |
| `{"id":3,"op":"attach","agent","session","after":N}` | `{"id":3,"result":{"gap","latest"}}`, then each event after `N` (all new ones without `after`): `{"agent","session","seq","msg"}` for the agent's `session/update` and permission requests, `{…,"resolved"}` when one is answered, and `{…,"end"}` with the prompt's result when a turn ends |

The Hermes gateway's own WebSocket protocol could be added later as another way in;
ACP covers chat today.

## Mail and calendar the agent can only ask for

An agent in remote mode can be given Gmail and Google Calendar without being able to
send anything itself. `jh serve` holds the credential and offers one tool, `mail`. What
reaches other people runs only when **you** asked for it: in a desktop chat message you
typed, or by approving that exact ask, both through a login the agent cannot use. Every
ask and outcome is recorded in the ledger. It goes through
[Executor](https://executor.sh), which links your Google accounts; nothing changes on
a server where mail is not connected.

**Connect**, as the ledger's user (the one running `jh serve`):

```sh
sudo -u ledger jh mail connect --account you@example.com
```

It prints an Executor link and code; open it in any browser and approve. The refresh
token goes to that user's `~/.config/job-harness/mail.json` (mode 0600), never into the
ledger, the output or a log. `--dry-run` writes a connection that answers every action
without calling anyone, to try the gate first.

**Call it** from the agent: `jh call mail --input '{"action":ACTION,"input":{...}}'`.
`input` is the action's Executor fields; the account is always the connected one, and an
action that writes takes only its own fields (no `from` alias, no other calendar).

| Actions | Runs |
|---|---|
| `gmail.search`, `gmail.readThread`, `gmail.readMessage`, `gmail.attachment`, `gmail.labels`, `gmail.draft`, `gmail.modify` (no trash or spam), `calendar.agenda`, `calendar.calendars`, `calendar.freeBusy` | always |
| `gmail.send`, `calendar.respond`, `calendar.createEvent` | only when your own chat message asked for it, else kept as an ask for you; need an `idempotency_key` |

**Asked in chat.** Before each message you type reaches the agent, the app hands its text
to the server through the owner login (`said SESSION TEXT`, below); `jh call` names the
chat session from `HERMES_SESSION_ID` or `JOB_HARNESS_SESSION`. A gated action then runs
at once, with no click, only if your latest message in that session, from the last 10
minutes and not used for anything else yet:

- asks for it in words: send, reply, respond or email (not as a noun: "the email from
  Jane" asks for nothing); accept, rsvp or confirm; decline; maybe; book, schedule,
  create, invite or add;
- has no word holding it back or making it a question: not, no, never, any "n't",
  wait, hold, later, draft, without, unless, should, shall, would, whether, if;
- names everyone it reaches: each recipient, cc, bcc and attendee by its whole address; a
  reply's sender may instead be named by name or company; an invitation by its
  organizer or a word of its title.

Each message lets one action run. Text you pasted or quoted, prompts the app writes,
cron jobs and phone chats never count. Anything else becomes an ask, and its card says
why it needed your click (for example "eve@example.com is not named in your message").

A gated call that does not run answers `needs_owner` with the ask's id, preview and the
reason (`why_ask`); a send is also saved as a draft. A send names everyone it reaches (`to`, `cc`, `bcc`; a reply too, and no
`replyAll`), and an invitation answer is shown with the event as your calendar has it. The same `idempotency_key` is the same ask (no second draft), and once you have
answered it returns the recorded outcome. One whose outcome was never recorded answers
`outcome_unknown` and is not tried again. Asking, approving and discarding run one at a
time. At most 20 asks wait, for an hour, in `jh serve`'s memory: a restart or the hour
drops them (a send's draft stays in Gmail).

**Answering asks.** Only the owner socket can, and it believes one local user, checked
with `SO_PEERCRED`:

```sh
jh --root /srv/ledger serve --bind unix:/run/job-harness/ledger/serve.sock \
  --owner owner --owner-socket /run/job-harness/ledger/owner.sock
```

When `jh serve` is in the owner user's group (systemd `SupplementaryGroups=owner`),
`owner.sock` is 0660 in that group, so nobody else can even connect; otherwise it is 0666.
Give that user (`owner`, not the agent's) a shell, no password and only your own
computer's key, with a forced command:

```text
# ~owner/.ssh/authorized_keys
restrict,from="YOUR.COMPUTER.IP",command="jh presence --socket /run/job-harness/ledger/owner.sock" ssh-ed25519 AAAA... you@laptop
```

`jh presence` accepts `pending`, `approve ID`, `discard ID` and `said SESSION BASE64`
and nothing else. The app logs in as the owner with a key of its own, made on first use
at `~/Library/Application Support/Job Harness/owner_ed25519` (`~/.config/job-harness/`
on Linux): put its `.pub` in that line, not a key anything else on your computer uses.
Open the app with `jh open --ssh agent@server --owner owner@server`: when a chat turn ends it
lists the asks through that login and shows the newest in its own card, recipients and
subject first and the body below, exactly as it will be sent; **Send** (or Answer,
Create) runs it, Discard drops it, and the next one follows. The agent's own permission
prompts cannot replace or close that card. Asks from cron jobs or phone chats show after
your next chat turn. The socket directory must let the owner user reach `owner.sock`
(for example mode 0751), while `serve.sock` stays 0660.

Never forward your SSH agent to the agent's login (`AllowAgentForwarding no` for it in
`sshd_config`; the app passes `ForwardAgent=no`): with your agent, the agent's user could
log in as the owner. `from=` stops that too.

The audit is in the ledger's event log as tool `mail_gate` (`jh call list_events`): each
ask with its full request, and for each one that runs a `begun:` event before the call
(saying "approved" or quoting the chat message that asked) and its outcome after it (or
`discarded`); drafts and mailbox changes the agent makes
itself are recorded too.

## Update

Re-run the installer on the server. It replaces the binary in place and, when
`job-harness.service` is running, restarts it:

```sh
curl -fsSL https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.sh | sh
```

Pin a version with `JOB_HARNESS_VERSION=v0.6.0` before `sh`. If a ledger and the
binary disagree on format, every command says which version the ledger needs and
how to install it; there is no automatic conversion. Ledgers that still keep
`applications/operations/state.json` need job-harness 0.2.x.

## Remove

`jh service uninstall` stops and removes the units, including the agent host's. The ledger and its git
history are left as they are.
