# Agent setup

> **For AI agents (Claude Code, Codex, Hermes, Cursor, Windsurf, OpenCode):** follow these steps in order when a user asks you to set up Job Harness. Keep every external action permission `false` until the user turns one on. Never put career data, CVs or credentials in the `job-harness` software repo.

## 1. Install `jh`

- **macOS / Linux** (prebuilt, SHA-256 checked):
  ```sh
  curl -fsSL https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.sh | sh
  ```
- **Windows** (PowerShell):
  ```powershell
  irm https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.ps1 | iex
  ```
- **From source** (Rust 1.88+, or no prebuilt binary for this machine):
  ```sh
  cargo install --git https://github.com/machineyearningengineer/job-harness job-harness
  ln -sf "$HOME/.cargo/bin/job-harness" "$HOME/.cargo/bin/jh" 2>/dev/null || true
  ```

Check it runs: `jh --help`.

## 2. Create the private workspace

```sh
jh setup --json
```

Use the path the user asks for (`--workspace PATH`); the default is `~/Career/workspace`. Never create it inside a `job-harness` checkout. Setup saves the path, so later commands need no `--root`. It creates:

- `config/career-ledger.json` (all permissions `false`, daily cap `3`)
- `applications/operations/harness.sqlite`
- `applications/approved-answers.md`, `context/`, `content/` and `output/`

## 3. Connect your agent

Use `jh connect mcp --servers` and install the returned `data.mcpServers` entries in your host. The ledger is always included. For browser work on macOS or Linux, prefer [Browser Relay](BROWSER-RELAY.md) when available. Start `jh browser serve` once on the browser host, then regenerate the config. If the user chose another provider, keep it. Plain `jh connect mcp` still prints the ledger entry alone. Its default `--tool-profile focused` lists only the core tools (about 78% fewer schema tokens); the rest load on demand through `inspect_tools`.

| Agent | How to connect |
|---|---|
| **Claude Code** | `claude mcp add job-harness -- "$(which jh)" --root "$HOME/Career/workspace" mcp --tool-profile focused` |
| **Codex CLI** | Add `[mcp_servers.career]` with the `command` and `args` from `jh connect mcp` to `~/.codex/config.toml` |
| **Cursor / Windsurf** | Add the same `command` and `args` under MCP Servers in settings |
| **OpenCode** | Add the stdio command under `mcp` in `opencode.json` |
| **Hermes** | Call `jh --root "$PWD" call <tool> --input '{...}'` from the terminal (no MCP schema tokens) and schedule routines from `config/career-routines.json`. If Hermes runs as a user that cannot read the ledger, drop `--root` and `jh call` goes to the server ([remote mode](LINUX-SERVER.md#agents-without-file-access-remote-mode)). For desktop chat with Hermes on a server, run `jh service install-agents --agent hermes="hermes acp"` as that user ([chat](LINUX-SERVER.md#chat-with-an-agent-on-the-server)) |
| **Any other CLI agent** | Add yourself to `~/.config/job-harness/runtimes.json` (`[{"name":"MyAgent","command":"my-agent --stdin","models":["model-id"]}]`) to appear in the desktop app's agent picker and chat |

## 4. Onboard the user

Ask for these; never invent them:

1. **CV PDF path.** Import it into the workspace and save it as `primary_cv` in `config/career-ledger.json`.
2. **Target roles** (`target_roles`) and optional CV tracks (`cv_tracks`, e.g. `["backend", "product", "ai"]`).
3. **Timezone** (IANA, e.g. `Europe/London`) and **search preferences**: `location_preferences`, `min_base_salary`, `currency`, `exclude_ats`, and optionally `allowed_locations`, `allowed_work_arrangements`, `max_office_days_per_week` (enforced at preparation).
4. **Screening answers** in `applications/approved-answers.md`: work authorisation, notice period, salary expectations, work model, links.
5. **Writing style** in `config/career-ledger.json:communication`: locale, tone, sign-off, phrases to avoid.

Leave all five `permissions` flags `false` until the user turns one on:

- `auto_apply_portal`
- `auto_send_first_contact_email`
- `auto_reply_threads`
- `auto_book_calendar`
- `auto_archive_mail`

Job Harness enforces three in code: `begin_submission` needs `auto_apply_portal` for a portal and `auto_send_first_contact_email` for an email; `begin_mail_archive` needs `auto_archive_mail`. `auto_reply_threads` and `auto_book_calendar` gate no tool, because replies and bookings happen in the host's own mail and calendar tools, so **you** must read and honour them.

## 5. Verify in one call

Batch the startup reads, and never read `applications/pipeline.md` whole:

```sh
jh --root "$HOME/Career/workspace" call query_batch --input '{
  "steps": [
    {"id": "boot", "tool": "bootstrap", "arguments": {"operation": "daily_check", "capabilities": []}},
    {"id": "queue", "tool": "review_queue", "arguments": {"limit": 10}}
  ]
}'
```

Check that `boot.data.clock` matches the user's timezone, `boot.data.daily_budget` shows their daily limit, and `queue.data.needs_attention_now` and `queue.data.urgency_counts` come back without errors.

## 6. Offer a backup (optional)

For a backup, or to use the workspace on another computer or server, ask for the URL of an **empty private** git repository (never create a public one) and run `jh sync --remote URL` once, then `jh sync`. Use the workspace on one computer at a time; see [Backup and moving](BACKUP.md).

Tell the user what you set up, then ask what to start with (finding roles, reviewing the inbox, preparing for an interview).

### Narrow the stdio MCP catalog

Start with `get_workspace` (CLI `bootstrap`). Use `find_application` for stage
filters and `search_workspace` for text. Ask `inspect_tools` for named schemas.
A `via` field identifies operations available inside a batch. Keep reads in
`query_batch` and writes in `execute_batch`. Pass references as individual
fields, never the entire argument object. Calls commit separately.

Launch with `jh mcp --query '?read_only=true&toolsets=workspace,runs'` or
`jh mcp --read-only --toolsets workspace,runs`. Groups are workspace, runs,
applications, inbox and notes. Selecting groups exposes their tools directly.
Groups whose tools need a `run_id` also list `start_run`, `get_run` and `finish_run`.
Use `--tool-profile full` for all enabled tools. A changed workspace
permission applies at the next `get_workspace` or permit call, without a restart, and
the client is told its tool list changed. The engine rechecks permits when used. These filters narrow one
host process. Access to the underlying Unix socket or CLI gives independent
workspace access. Keep credentials in the host.

MCP uses `build_context`, `check_inbox`, `check_workflow` and `save_note` for
the CLI operations `context_pack`, `daily_check`, `workflow_check` and
`intake_note`. For CLI `daily_update`, use `record_mail_review`, `approve_archive`,
`withdraw_archive`, `begin_mail_archive`, `record_archive_outcome` or
`reconcile_archive` directly. Workflow operation values remain unchanged.
Large records and artifacts use `next_offset` with the full file hash. `get_run` pages a long checkpoint: pass `checkpoint_page.next_offset` as
`checkpoint_offset`. Other results over 32 KiB are shortened and marked
`truncated`, with the cut lists and their totals in `omitted`. Batches keep
every step's outcome. One-shot permits always arrive whole. Never repeat an
uncertain external action.
