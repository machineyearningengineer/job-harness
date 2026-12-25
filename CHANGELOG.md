# Changelog

## Unreleased

- **Relay workflows are back, without CAPTCHA pauses.** `jh browser mcp` lists and runs `run_workflow` when Browser Relay shows that it limits a script to `authentication` and `question` handoffs. Any other handoff ends the run without pausing the browser. On an older Relay, workflows are still refused.
- **latch can decide for the jobs browsers.** [Browser handoff](docs/BROWSER-RELAY.md#with-latch) shows the two grants that cover the default, per-application and per-run sessions and nothing else. CI now tests them, and the caller tag in latch's receipts, against a real latch and Browser Relay.

## 0.8.3 — Setting changes without restarts

- **Permission changes apply straight away.** Turn a submission or archive permission on or off, and a running MCP session follows at the next `get_workspace` or permit call. Clients are told that the tool list changed. Launch filters still apply, and the engine still checks every permit.
- **A remote outage is waited out once.** In an MCP session, each call to a stopped `jh serve` used to wait 30 seconds. Calls in a row now share one 30-second wait, then report the outage within about two seconds. An ordinary restart is still waited out.
- **Shortened pages never skip a row.** In 0.8.1 and 0.8.2, a large batch of long lists could drop a page's rows but still move `next_offset` past the first one. It now restarts at that row. A shortened `list_notes` page also says `has_more`.
- **More batch mistakes are caught before anything runs:** too many or too few list items beside a `$ref`, and incomplete or malformed references. Plain text that reads `$ref` is accepted. Step IDs are limited to 100 characters, so results always fit in 32 KiB.

If you use 0.8.2, update and restart your MCP clients. Tool names are unchanged.

## 0.8.2 — Named agents for Browser Relay

- **`jh browser --run-id` takes lower-case letters, digits and hyphens only.** Relay's grants cover only sessions named that way. Ledger-generated run IDs already fit; a run ID restored from an older workspace backup may not, so pick a new, unused one. A browser profile made earlier under a run ID with capitals or underscores stays in Relay's folder, untouched; `--browser NAME` still opens it, though no grant can cover it once Relay enforces grants.
- **Browser routes name their agent for Relay's grants.** `jh browser mcp` sets `BROWSER_RELAY_AGENT=job-harness`, and `jh browser watch` and `jh browser status` set `job-harness-watch`, unless you set one. Update Job Harness before Relay starts enforcing grants, then run `browser-relay grant --agent job-harness` and `browser-relay grant --agent job-harness-watch --observe` on the browser host. Older Relays ignore the variable.

## 0.8.1 — MCP results you can rely on

- **Large results keep their content.** 0.8.0 replaced any result over 32 KiB with a notice. Batches now keep every step's outcome and share the space between steps. `get_workspace` keeps your settings, and `get_run` pages long checkpoints with `checkpoint_offset`. Shortened results list what was cut in `omitted`, and `next_offset` continues from the first missing row.
- **Refusals give the real reason.** A tool that is switched off, filtered out or renamed says which setting, toolset or replacement applies.
- **Batch errors name the step, tool and field**, with a link to the schema. Every step's arguments and references are checked before anything runs.
- **`--toolsets applications` and `--toolsets inbox` work alone.** They include `start_run`, `get_run` and `finish_run`. The default catalog also lists `start_run`.
- **Startup is steadier.** If the workspace can't be read at launch, permitted submission and archive tools stay listed and are checked on each call. If a remote `jh serve` is down, the MCP server still starts within about five seconds.
- **`review_queue` works with queued archives.** It failed whenever an approved archive was waiting.
- **Inbox checks are faster.** Application records are read once per check instead of once per message.
- **Update Job Harness before Browser Relay.** Relay renamed its MCP tools. `jh browser mcp` and `jh browser watch` now work with the old and new names, and a CAPTCHA handoff is refused under either. Relay workflows (`run_workflow`) are refused too, because their handoffs always wait.
- `rebuild_pipeline` is no longer marked destructive, because it only regenerates a derived file.

If you use 0.8.0, update and restart your MCP clients. Tool names are unchanged.

## 0.8.0 — Smaller, scoped MCP catalogs

- Agents can look up applications, search the workspace and read files directly. A fresh workspace advertises 16 tools, with about 69% fewer catalog bytes.
- Limit a session with `jh mcp --read-only` or `--toolsets workspace,runs`. Discovery and batch calls respect the same limits. Restart the MCP server after changing permit settings.
- **MCP client migration**. Start with `get_workspace`, use `query_batch` for reads and `execute_batch` for writes, and replace `daily_update` with the individual mail tools. CLI names are unchanged.
- Read large records and artifacts in pages using `next_offset`. Oversized results flag truncation. One-shot permits remain available in the original response.

## 0.7.1 — Apply runs that don't stall

- **CAPTCHAs never block a run:** a verification check no longer pauses the shared browser. The agent sets the role aside (`update_application` with `blocked: captcha` and `blocked_url`), its reservation is freed, and it waits in `review_queue` for you.
- **Pick the browser a host's agents use:** `jh browser mcp --browser NAME` connects to a named browser, such as Chrome on your Mac (`mac-chrome`). `jh browser pin --browser NAME` makes it the default for that host's agents. An unreachable pinned browser is an error, never a silent fallback to `jobs`.
- **The jobs browser is a service:** `jh service install-browser [--uploads DIR]` installs and enables `job-harness-browser.service`. Each packet's frozen CV is copied into the browser's upload folder, so the agent uploads exactly the file it froze.
- **Handoffs reach you:** application sessions are linked to Browser Relay and notify on a control handoff. `jh browser watch --open` keeps watching after the first pause and opens the viewer on each one.
- **Agents can ask you questions:** an agent's question (for example Claude's AskUserQuestion) reaches the Job Harness chat as a form, and `pause_run`/`resume_run` let a run wait for your answer instead of rerunning.
- **Hosts update themselves:** the agent host switches to a new build once idle and chats reconnect to it. A chat that reads slowly keeps its turn, and a new `jh acp` can take over a turn its dropped client left open. Idle agent sessions are closed so their MCP servers are freed.
- **Mail in pages:** the mail skills use `mail.search`, `mail.read`, `mail.modify` and `mail.send`, read in full only mail that changes a record, and change a page in one batch.
- **Smaller, clearer agent calls:** `bootstrap` returns the count of unresolved attempts instead of the rows, `read_record` says to batch with `query_batch`, refusals name the exact scope flag that lets an apply run submit, and invalid tool calls say how to fix them.
- **Workflow files hold only overrides:** setup writes an empty override file, so later default changes reach existing workspaces.
- **Resume saved work.** Agents can save work lists, evidence and source cursors with `checkpoint_run`. In Notifications & Activity, **Resume in Chat** asks your agent to check the latest ledger and continue local work. Questions and uncertain submissions still need resolution.
- **Screen a page of vacancies.** `screen_vacancies` checks up to 100 listings against filters and existing records. Unknown terms stay visible. Reuse sourced observations across briefs with `get_company_research` and `save_company_research`.
- **Recent activity loads incrementally.** SQLite pages the event log, and the desktop requests only newer events on refresh. Coordinator writes now sync the transaction log before returning a submission permit.

- **A run can wait for you:** `pause_run` parks an apply run on a question only you can answer, such as a required form choice. Its reservation stays, nothing can be submitted, and `bootstrap` puts the question first in the next session. `resume_run` records your answer and the same run carries on, so a question no longer costs a rerun.
- **Builds say which commit they are:** `jh --version` and `jh serve`'s health print the commit, such as `0.7.0 (23f0e3d)`. When a `jh serve` older than its client rejects a tool, the error names both builds and says to update the server, instead of a bare `unknown_tool`. `get_run` shows a run's answered `decisions`, and `finish_run` says evidence may be `[]`.

## 0.7.0 — Simple to set up, back up and move

- **`jh setup`** makes `~/Career/workspace` by default and says what it did and what to run next.
- **`jh sync --remote URL`** backs a new workspace up in one step. A stale copy's push is refused, `jh sync --pull` takes over only by fast-forward, and when both copies changed, `jh sync --keep this|backup` picks one and saves the other as a `replaced-*` branch.
- **`jh open` remembers the last five servers** and reopens each in its own window; a second `jh open --ssh` opens beside the first.
- **Old unknowns go quiet:** an application whose outcome is unknown and silent for `applied_ghost_days` (default 30) leaves the daily list and is counted as `dormant_submissions`. It stays unresolved, so it is still never applied to twice.
- **Shorter README and docs:** backups and bundles are now `docs/BACKUP.md`, connectors and browser sessions are in `docs/SECRETS.md`, and `docs/INTAKE.md` is `docs/NOTES.md`.
- An empty `XDG_CONFIG_HOME` counts as unset.

## 0.6.0 — Mail the agent can only ask for

- **`mail` in `jh serve`:** Gmail and Google Calendar through Executor, with the credential held by the server's user (`jh mail connect --account EMAIL`, a device-code sign-in; `--dry-run` to try it). Reading, drafting and archiving always run. `gmail.send`, `calendar.respond` and `calendar.createEvent` run only when the owner asked for them: in the chat message they just typed (relayed by the app through the owner login, plainly asking for that action and naming everyone it reaches, once per message), or by approving the ask it otherwise becomes (a send is also saved as a draft) answered `needs_owner` with the reason. Writes take only their own fields. Every ask, approval and outcome is recorded in the ledger (`mail_gate` events). Without a connection nothing changes.
- **The owner approves the exact ask:** `jh serve --owner USER --owner-socket PATH` believes only USER (checked with `SO_PEERCRED`) on that socket; `jh presence` is that user's SSH forced command (`pending`, `approve ID`, `discard ID`, `said SESSION BASE64`). With the owner's group the socket is 0660 in it. `jh open --owner owner@server` makes the desktop app relay each typed message and show the newest ask after a chat turn, in its own card with what it will send and why it needed a click; the agent's permission prompts cannot replace it. The app uses its own key for that login (`owner_ed25519`, made on first use).

## 0.5.3 — The board opens in under a second

- **Reading a large ledger is ~10× faster:** every board read parses each record's dates, and each parse compiled three regular expressions; the patterns are now compiled once. Records are read straight from the `applications/` listing instead of re-resolving every path. On a synthetic 1,500-record ledger, `bootstrap` and `review_queue` each drop from ~500 ms to ~40 ms.
- **The board no longer reloads itself:** reading the ledger opens SQLite, which creates and removes its `-wal`/`-shm` files; `jh serve` reported those as changes, so each board load triggered the next, about every 3 s. The change feed (and the desktop's local watcher) now ignores SQLite's side files and the workspace lock; writes still notify.
- **The desktop app loads at once:** the board's three reads go out together, the first load starts as soon as the server answers instead of on the next 800 ms tick, and chat asks for the server's agent the moment the SSH link is up instead of after 5 s.
- **Nothing jumps while it loads:** the title shows the server's name from the first frame (remembered from the last launch) in a fixed-width slot, so the search box stays put, and the chat header keeps the Fast and history buttons in place, disabled, until the agent answers.
- **Release reruns never move the tap back:** the Homebrew job leaves the tap alone when it already points at a newer version.

## 0.5.2 — Chat and the SSH link no longer hang

- **Every chat turn ends:** `jh agent-host` logs a turn's end even when its prompt fails before reaching the agent (one that cannot start, for example). Each end names its turn, so a cancelled turn's late end no longer ends the next one. An attach that resumes past the host's latest event, or from another run of the host (`boot` in the attach answer), reports a gap, so the app stops waiting for a turn that a restart lost. A client that falls too far behind is disconnected and reattaches from its last event, instead of waiting on a feed that had stopped; each client's queue is bounded.
- **Sessions come back after an agent restart:** when an agent was stopped while idle or exited, the host reopens the session a call names (`session/resume`, else `session/load`) before sending it, and does not log the history that reopening replays. Logs of an agent stopped while idle are freed, and attaching to an agent the host does not run is refused.
- **The SSH connection cannot freeze:** the app's `ssh` master writes its messages to a file in its private folder instead of a pipe nobody read, which once full stopped the master; `-O check`, forwards and the socket path lookup give up after 15 s. Agent host requests time out after 150 s and attaching after 15 s. Answering a permission prompt while offline says so and keeps the prompt.
- **Private from the first instant:** `jh serve` and `jh agent-host` create their sockets under a umask, so they are never open to more users than their final mode (0660, 0600) allows, not even before it is set; the units `jh service install` and `install-agents` write set `UMask=0077`. The app's tunnel folder is created 0700 in one step and refused if it exists and is not its own. The server's shell expands only the leading `${XDG_RUNTIME_DIR:-/run/user/$(id -u)}` of a socket path; the rest is taken as written.
- **`get.sh` replaces the binary atomically:** it installs beside the old one and renames over it, so `jh` is never missing during an update.

## 0.5.1 — Desktop chat fixes

- **Fast mode per workspace:** the desktop app remembers fast mode for each workspace (its folder, or the server it reaches over SSH) instead of once for every window, so turning it on for one workspace no longer opens the next with it on. An existing global setting is ignored.
- **Readable model names:** agents name models "Provider · model", so the model list showed the same truncated provider on every row. Rows now lead with the model, the provider muted beside it. The chat header shows the current model's short name on one line, shortened with an ellipsis to fit even the narrowest panel, instead of wrapping into the icons.
- **Ledger health dot:** grey until the board's first read, rather than green over an empty board.
- **Evidence errors say what evidence takes:** a note passed as `evidence` (to `finish_run` and the other tools that check it) is refused with "Evidence lists workspace file paths or http(s) URLs; put notes in the summary." An agent that got only the path error left its run open, which kept the ledger health red.
- **`jh` ends quietly when its reader goes away:** `jh status --json | head -c 1` no longer panics with "failed printing to stdout: Broken pipe".

## 0.5.0 — A server over SSH, chat that survives disconnects

- **Unix socket only:** `jh serve --bind unix:PATH` is the only way to serve a ledger; its file permissions decide who may call. The TCP listener, the bearer token (`JOB_HARNESS_SERVE_TOKEN`, `JOB_HARNESS_SERVE_TOKEN_FILE`), `jh configure --token-file` and the desktop's `--token-file` are gone. `jh service install` serves `$XDG_RUNTIME_DIR/job-harness/serve.sock`. **Breaking:** re-run `jh service install`, and `jh configure --remote unix:PATH` for agents in remote mode.
- **The desktop app keeps its own SSH connection:** `jh open --ssh user@server` only starts the app, which runs one supervised OpenSSH ControlMaster (keepalives, `-O check`, backoff from 1 to 60 s) and forwards the server's sockets to private local ones. When the link drops, a "Reconnecting…" banner appears after about 5 s and the board stays as last seen, read-only; after 30 s it says Offline and offers Retry. Changes and chat sends are disabled meanwhile, and nothing is queued. `--port` and the local TCP tunnel are gone.
- **Chat through `jh agent-host`:** chat on a server talks to any [ACP](https://agentclientprotocol.com) agent (`hermes acp`, `gemini --experimental-acp`, the Claude Code and Codex ACP adapters) kept running by `jh agent-host` as the agent's user (`jh service install-agents --agent NAME=COMMAND`). A turn goes on while the app is offline and is replayed from where the app left off, without loss or repeats. Session list, images, fast mode, model choice and permission prompts follow what each agent supports. `jh open --hermes-profile` and `--hermes-path` are gone; with no agent host on the server the board works and the chat panel says how to start one.

## 0.4.6 — `jh serve` no longer hangs

- **SQLite 3.53.2:** `jh serve` opens the ledger per call, and the bundled SQLite 3.51.1 could deadlock threads opening and closing it at once; every call then hung while `/health` still answered. rusqlite 0.40 bundles 3.53.2, which has the fix (SQLite 3.51.2).

## 0.4.5 — Desktop chat on the server

- **Chat runs where the agent lives:** opened with `jh open --ssh user@server`, the desktop app's chat runs that server's Hermes over SSH (`ssh -T user@server -- hermes chat ...`, prompt on stdin) instead of a local Hermes. New `jh open --hermes-profile NAME` and `--hermes-path PATH`. Over SSH, chat refuses attachments and does not list past sessions or the fast-mode setting, which live on the server.
- **No assumed Hermes profile:** without `JOB_HARNESS_HERMES_PROFILE` the app passes no `-p`, so Hermes uses its own active profile, and reads that profile's models and sessions. A hardcoded profile name that no longer existed made chat fail.
- **`jh open` runs the desktop binary directly** (next to `jh`, then `/Applications/Job Harness.app`), so the app inherits `JOB_HARNESS_SERVE_TOKEN` and two servers can be open at once. With `--identity`, ssh uses only that key.

## 0.4.4 — Remote mode, hardened

- **`jh serve` takes requests up to 8 MiB**, enough for `save_artifact`'s 5 MB; axum's 2 MiB default refused larger saves. In remote mode, a request the server rejects (HTTP 4xx without an envelope, such as 413) now returns a non-retryable `invalid_arguments` instead of `remote_unavailable`.
- **Desktop token and settings:** `--token-file` now wins over `JOB_HARNESS_SERVE_TOKEN`, empty values are ignored, and an unreadable or empty token file stops the app with the reason instead of failing later as `unauthorized`. Without arguments the app opens the remote saved by `jh configure --remote`, and reads settings from `XDG_CONFIG_HOME` when it is set.

## 0.4.3 — Fixes from an outside audit

- **`jh sync` never commits a stale database:** it takes the exclusive coordinator lock for the checkpoint, `git add` and commit, fails with `checkpoint_incomplete` when a reader keeps the WAL from folding in completely, and releases the lock before `git push`. Workspace export uses the same exclusive checkpoint. A missing `user.name` or `user.email` is filled in on its own, keeping whichever the owner set.
- **The version check no longer touches newer ledgers:** `schema_version` is read on a read-only connection first, so a ledger from a newer job-harness is refused before any pragma or table change.
- **`channel` is required** by `prepare_application` and `prepare_packet`; `begin_submission` refuses a packet without one instead of assuming portal, so an email never takes the portal permit or cap. Prepare reservations made without a channel again.
- **Filters match what people write:** `exclude_ats` entries with dots (`myworkdayjobs.com`, `jobs.lever.co`) match that host and its subdomains; `avoid_list` ignores legal suffixes (`Acme Ltd`, `Acme, Inc.`); a `job.salary` needs `min` or `max` (or `"unknown"`); empty `allowed_locations` or `allowed_work_arrangements` mean unset; duplicate roles are found across `Acme—Engineer`, `Acme: Engineer` and `Acme | Engineer`.
- **The workspace pin covers every command:** CLI root selection checks it as well as `Engine::open`, so `jh sync`, pipeline, workspace, cv, source, document and status honour it. A `JOB_HARNESS_WORKSPACE_PIN` that names a missing file now refuses instead of allowing everything.
- **Config validation follows the schema only**, so `disabled_cv_tracks` (written by the desktop app) no longer breaks export. The config docs state that `auto_reply_threads` and `auto_book_calendar` gate no tool.
- **Installers and release:** `get.sh` and `get.ps1` find the latest stable release from the `/releases/latest` redirect instead of the rate-limited API, which could also pick a prerelease. The release's Homebrew step fails on a missing tap file or an unchanged checksum and skips prereleases.
- **Smaller fixes:** `jh demo` no longer suggests the removed `gui` command; `jh configure --remote` names a missing token file; docs fixes.

## 0.4.2 — The desktop board over a server

- **Desktop shows roles in remote mode:** connected to a `jh serve`, the board was always empty because it listed roles with a blank `find_application` query, which the server refuses. It now reads the server's `applications/pipeline.json`, as the local view does.
- **`read_artifact` returns files over 750 KB:** its declared output capped `content_base64` at the default one million characters, so larger files failed with `internal_contract_error` despite the documented 10 MB limit.

## 0.4.1 — Agents that can only ask

- **Remote mode for agents:** `jh configure --remote URL --token-file PATH` (or `JOB_HARNESS_REMOTE_URL` and `JOB_HARNESS_SERVE_TOKEN_FILE`) makes `jh call` and `jh mcp` send every tool call to a `jh serve` instead of opening files, so an agent can run as a user with no access to the ledger. **`jh serve` now always requires a bearer token**, even on loopback. Set `JOB_HARNESS_SERVE_TOKEN_FILE`, or `JOB_HARNESS_SERVE_TOKEN`; `jh service install` creates one. The desktop app and `jh open` take `--token-file`. New `save_artifact` and `read_artifact` let such an agent hand over a job ad, answers or screenshot, and fetch a frozen CV to upload. Both work on immutable content-addressed files only.
- **Job terms checked at preparation:** `prepare_packet` and `prepare_application` need `job` (salary, location, work arrangement, office days per week) read from the saved ad, with `"unknown"` as an explicit value; a missing field returns `job_fields_missing`. Known values below `discovery.min_base_salary` or outside the new optional `allowed_locations`, `allowed_work_arrangements` and `max_office_days_per_week` return `excluded_by_filters`, at preparation, reservation and begin. An unknown salary passes and is noted in the packet's `job.unchecked`. Reservations made before this release must be prepared again; closed records are not rechecked.

## 0.4.0 — Native desktop, Linux server & first release since 0.2.0

- **Native GPUI desktop app and headless `jh serve`:** replaces the web/Tauri GUI; the desktop app opens a local folder or a remote `jh serve` (`--remote URL`).
- **Linux server:** `jh service install|uninstall` (systemd user units for `jh serve` plus a 15-minute `jh sync`), `jh sync` (SQLite checkpoint, commit if changed, push) and `jh open --ssh` (SSH tunnel + desktop app, titled with the server's `folder · user@host`). Guide: `docs/LINUX-SERVER.md`.
- **Version check:** ledgers in the 0.2.x `state.json` format, or with a newer coordinator schema, fail with the version they need instead of a bare error; `jh serve` refuses them at startup. Re-running `get.sh` updates and restarts a running service.
- **Release fixes:** dispatching the release without confirmation now fails instead of silently skipping; Linux desktop (`libc` pin for `xattr`), Windows and repository-audit build failures fixed. v0.3.0 was tagged but never released.
- **Safety rules enforced in code:** `begin_submission` and `begin_archive` now refuse (`permission_denied`) unless the matching config permission is `true`, as the fail-closed defaults always promised. Preparation, reservation and begin refuse excluded ATS hosts and avoided employers (`excluded_by_filters`) and a second application to the same employer and role through another URL (`duplicate_blocked`). An optional host pin (`/etc/job-harness/allowed-workspaces`) refuses every other workspace (`workspace_not_pinned`).

## 0.3.0 — SQLite WAL, derived attention & 1-line installs

- **SQLite WAL coordinator (`harness.sqlite`):** Replaced `state.json` with normalized SQLite WAL tables, indexes, and delta writes. Read-only queries use `idx_events_tool` instead of loading full event history.
- **Deterministic derived primitives:** Added `bootstrap.data.daily_budget` (total + per-channel daily caps), `review_queue` urgency tiers (`urgent_now` / `upcoming` / `background`), `needs_attention_now`, `next_upcoming_interview`, `quiet_applied_count`, and `cv_tracks` gap detection (`track_fit`).
- **Performance:** Cached pipeline regexes and schemas with `LazyLock`/`OnceLock` and removed redundant 18 MB state clones on reads.
- **Permissions, timing & voice defaults:** Added explicit 5-switch fail-closed `permissions`, `daily_channel_limits`, `time_and_reminders` (90-minute default interview prep lead time), `communication` voice/anti-pattern config, and `target_roles` / `cv_tracks`.
- **Cleaner binary & setup:** Removed unused ACP transport (`-640` lines in `Cargo.lock`, smaller binary), fixed `intake::list` ignoring non-note files, added verified 1-line installers (`scripts/get.sh`, `scripts/get.ps1`), and added `docs/AGENT-SETUP.md`.

## 0.2.0 — Native Rust engine

- Native Rust CLI, focused/full stdio MCP server, embedded guides/skills, SQLite exact search, source-preserving note intake, Typst CV builder, local web UI (`jh gui`), and optional desktop/local-model packages.

## 0.1.0 — Workspace foundation

- Initial typed career ledger, deduplication, immutable SHA-256 submission packets, daily caps, and focused agent skills.
