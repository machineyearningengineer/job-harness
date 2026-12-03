# Architecture

Job Harness keeps career state, enforces the safety rules and runs workflows on your machine. It has no built-in agent and stores no external credentials.

<p align="center">
  <img src="assets/architecture.svg" alt="Job Harness technical system architecture whiteboard" width="100%">
</p>

## Parts

| Part | Path | What it does |
|---|---|---|
| Core | `crates/harness-core` | SQLite store (`applications/operations/harness.sqlite`), duplicate checks, frozen SHA-256 submission packets, daily caps, the `review_queue`, and the tool schemas (`resources/schemas/tools.json`) |
| Transports | `crates/harness-protocol` | stdio MCP server and `jh serve` for remote clients |
| CLI | `crates/harness-cli` | One binary (`job-harness`, alias `jh`) with the skills, guides and schemas built in |
| Desktop app | `apps/desktop` | Optional native window: board, CVs, chat with your agent, local or over SSH |
| Workspace | yours | Markdown/JSON career facts, CVs, briefs and `harness.sqlite`, kept outside this repo |

## Key rules

- **One submit per application.** `prepare_application` → `begin_submission` → one external submit → `finish_submission`. An unclear result becomes `outcome_unknown` and blocks any retry until someone checks what happened.
- **Computed, not stored.** Urgency, `needs_attention_now`, `daily_budget` and CV `track_fit` are worked out on each read. Only submission facts, records and suppression data are saved.
- **Off by default.** All five external action permissions in `config/career-ledger.json` start `false`.
- **No credentials.** Browser sessions, mail and calendar logins and model keys stay in the agent host.

The full tool contract is in [job-harness-contract.md](../resources/guides/job-harness-contract.md).

## Licenses

Job Harness is MIT licensed. Dependencies, fonts, model weights and native runtimes keep their own licenses. Release archives include a third-party inventory and the collected license texts. Model weights and runtimes are never bundled; each is a separate, explicit download (see [MODELS.md](MODELS.md)).
