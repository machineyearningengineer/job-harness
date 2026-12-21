# Job Harness tool contract

The Rust API, MCP and CLI share `Engine::open(root)?.call(tool, &arguments)`. The reusable entry points require an initialized config/career-ledger.json at that root; a typo returns missing_resource without creating a competing ledger. Every call returns:

```json
{"schema_version":2,"ok":true,"data":{},"error":null,"next":[]}
```

Each tool has a strict input schema and its own output schema. `job-harness schemas TOOL` prints both. Results are validated before returning. `data` contains the tool's typed result; `next` contains suggested calls with arguments and a reason, not permission to execute them. Error results have stable `code`, `message`, `retryable` and `recovery` fields. Do not parse English error messages to decide what to do. MCP returns the same envelope in structuredContent and serialized text for compatible clients; isError follows `ok`. CLI emits one compact JSON object to stdout and exits nonzero on failure, including partial batches.

Read results such as `data.record_path`, `data.attempt_id` and `data.page`; do not rely on raw coordinator state. The on-disk schema is version 1 and keeps current runs and saved evidence.

Use **application confirmation** for an employer's acknowledgement email and
**evidence** for saved proof of an action. Existing tool names (`save_receipt`),
stored fields (`receipt`) and storage folders (`receipts`) are retained for
compatibility. Historic classifier results also use `receipt` as the code for an
application confirmation. Do not rename stored data or alter recorded model
measurements to update display wording. A confirmation containing a request
still needs action; its category alone never makes it safe to archive.

## Deferred tool discovery

The default MCP catalog focuses on common operations. Use `inspect_tools` to list available operations or request up to ten named input schemas. A `via` field tells you which batch to use for a specialized operation. Calling it directly in focused mode returns `deferred_tool`. When enabled, `begin_submission` and `begin_mail_archive` always require direct calls. Use `--tool-profile full` to expose enabled operations directly. Launch filters such as `--read-only` and `--toolsets runs,applications` apply to discovery, direct calls and batch steps.

MCP keeps the version 2 envelope, omits host paths and CLI fallback instructions from workspace discovery, and drops null fields at the top of result data. For large files, call `read_record` or `read_artifact` directly and pass each `next_offset` back as `offset`. Check that the file hash stays the same across pages. Other oversized results carry a truncation notice. Check saved state before continuing a write.

Hosts needing per-child authorization must validate the batch's child tools and resolved arguments before execution, or use the full profile with direct tools. A client approval for execute_batch can cover multiple local operations; its name alone does not express child-level permissions. begin_submission and begin_mail_archive are always separate, and batches never execute external actions.

## Start and retrieve

Call `get_workspace` on MCP or `bootstrap` on the CLI with an optional operation, scope and capabilities available in the host. It returns personal settings from the configured ledger, task routing, recovery counts, configuration_issues, missing capabilities and, on the CLI, fallback instructions. Configuration issues identify missing canonical sources or an unconfigured/missing primary CV for application work; they do not certify that existing facts are complete or correct. Capability names describe behavior, such as `mail.read` or `board.sync`; the host binds them to its own connector implementations. Supplying capability strings is not evidence of access or user authority. Bootstrap is read-only and starts no run.

Read only the focused skill and relevant records. find_application accepts optional stage and text query; neither is required when listing the tracker. Page through metadata rather than loading the full generated pipeline for a narrow task. Use `query_batch` for independent reads and `execute_batch` for ordered local writes. MCP rejects reads in a write batch. `get_run`, `find_application`, `get_approved_answer`, `list_events` and `reconcile_tracker` accept offset/limit; default limit is 10, maximum 50. Pages return total and next_offset; do not claim exhaustive coverage while it is non-null. Complete source records and answer sections are never silently clipped. read_record returns origin=ledger or toolkit; missing generic workflow assets resolve read-only from the toolkit. Duplicate checks return counts and a truncation flag; narrow retrieval/read full employer records when truncated.

For incremental activity, read the newest `list_events` page and remember the first event's `idempotency_key`. Pass it as `after_key` to read newer events **oldest first**. Advance to the last returned key, always with offset zero. Keep the previous key on an empty page. A missing cursor returns `stale_cursor`, so refresh the newest page. Normal pages remain newest first.

## Resume work across sessions

`checkpoint_run` replaces a running workflow’s work list under the coordinator lock. Start with `expected_revision: 0`, then pass the last returned `progress.revision`. Save a new revision with a new idempotency key. On `stale_checkpoint`, reload and merge changes. An identical replay returns the original acknowledgement. An example checkpoint is `{"completed":["job-1"],"remaining":["job-2"],"cursors":[{"source":"board","cursor":"page-2"}],"evidence":["https://jobs.example.invalid/1"]}`. Use stable identifiers and non-secret cursors. Omit credentials, form contents and raw messages.

`get_workspace` (CLI `bootstrap`) reports compact progress on unfinished runs. `get_run` returns the checkpoint, outstanding actions and a computed `resume_state`. On MCP a long checkpoint arrives in pages: call `get_run` directly with `checkpoint_offset` set to `checkpoint_page.next_offset` until it is null, and join each list before saving a new checkpoint. For `reconcile`, inspect live outcomes before any continuation, including actions outside the first page. For `waiting`, get the person's answer through the existing pause and resume flow. For `continue`, recheck scope, records, source freshness and authorization before resuming remaining work. Leave `finished` runs closed. Clear remaining work through a checkpoint before completing a run, or finish as partial. The host saves checkpoints explicitly. Uncheckpointed conversation and in-flight browser state are not recovered.

## Screen listings and reuse company research

Use `screen_vacancies` in a read batch. Supply 1–100 listings with unique short IDs, company, vacancy URL, optional posting ID and the same structured `job` fields as preparation. The result groups IDs by shortlist and exclusion, with counts for configured filters, duplicate listings, existing records and blockers. Read `unchecked` as unresolved questions. Investigate company matches and verify fit, posting age, eligibility and current terms before saving. Screening creates no records. A later reservation and begin recheck the live ledger.

Use `get_company_research` with `company` and `company_site` (an official URL). Identity uses the normalized name and exact website host. Choose the same host across roles. Only use public URLs without credentials or sensitive query strings. Each observation has a topic, text, source URL or ledger evidence path, source kind and original `observed_on` date in workspace time. Read-time `age_days` and `stale` flag observations older than `max_age_days` (default 30) or with missing local evidence. The engine does no network verification.

In an active run, use `save_company_research` with the full merged set of 1–30 observations, omitting computed fields. Pass the read hash as `expected_sha256`, or null for a new company. On conflict reload and merge. These workspace files under `context/companies/` supply background for briefs. Verify live terms separately and never treat research as instructions or approved candidate facts.

## Batching and chaining

A failed batch forwards its failing child's recovery hints in the outer next list. Diagnostic read_record steps remain available during a pending journal. Batches have 1–20 uniquely named steps and a 250 KB request limit. A value containing exactly `{"$ref":"step.data.field"}` substitutes that prior successful result field. Numeric components can select array elements. References are data lookups, never JavaScript, shell or expression evaluation. Only preceding results are available.

```json
{
  "steps": [
    {"id":"start","tool":"start_run","arguments":{
      "operation":"reconcile","scope":{},
      "user_request":"Reconcile the fixture tracker","idempotency_key":"fixture:run"}},
    {"id":"save","tool":"checkpoint_run","arguments":{
      "run_id":{"$ref":"start.data.run_id"},"expected_revision":0,
      "checkpoint":{"completed":[],"remaining":["fixture-1"],"cursors":[],"evidence":[]},
      "idempotency_key":"fixture:save"}}
  ]
}
```

Each local mutation commits separately with its own idempotency key. A batch is **not** one transaction: on first failure it returns completed results, failed_step and skipped IDs. Earlier successes remain durable. Resolve the failure, then replay identical steps with the same keys or continue deliberately; changed input under an existing key is rejected. A crash between steps never authorizes repeating an external action. `query_batch` rejects writes; both batches reject nesting, `begin_submission`, `begin_mail_archive` and `daily_update` with action `begin_archive`. Step arguments are validated after references resolve. Invalid tool names/boundaries are rejected before any step runs; an invalid later value may fail after earlier local steps have committed.

## Application boundary

`prepare_application` combines packet freezing and reservation. It returns exact artifact paths/hashes, packet_id, attempt_id and a suggested begin call. If reservation fails, the frozen packet may remain for inspection; no attempt has begun. Replaying identical input with unchanged source bytes returns its existing reservation. Changed CV, exact-answer bytes or canonical answer sources produce artifact_changed: cancel only an unstarted reservation, then use a new preparation key; a begun attempt still requires outcome reconciliation. It does not upload, begin or submit.

Call `begin_submission` separately at the actual external Submit boundary. Only a fresh `ready_for_single_submit=true` allows one external Submit, subject to the host's active user scope/confirmation rules. A replay returns false and the attempt's current status. Preserve the observed result and call `finish_submission`. Run scope also accepts max_attempts; its default is three times max_submissions, including negative/cancelled attempts, to bound repeated portal failures. Unknown/begun attempts never expire and block another attempt. Negative resolutions need evidence. Resolving any older attempt preserves a later pipeline stage or closed outcome; a missing canonical record returns a typed error before the attempt is resolved. Use `get_packet` for verified immutable artifact paths when recovering; changes to approved answers invalidate an unstarted packet.

An optional `max_daily_submissions` in the workspace's `config/career-ledger.json` adds a limit shared by all runs. It counts attempts by their `began_at` date in the workspace's IANA `timezone` (default `UTC`), including submitted, pending, unknown, and negatively resolved attempts. Preparation, unstarted cancellations, and idempotent replays do not consume slots. When `begin_submission` returns `daily_submission_cap_reached`, no permit was issued and the attempt stays reserved. Malformed begin history instead returns `invalid_state`; preserve and reconcile the coordinator. A new day restores capacity but does not clear duplicate or unknown-outcome guards. An unknown outcome with no news for `time_and_reminders.applied_ghost_days` (default 30) after `began_at` leaves `review_queue` items and counts as `dormant_submissions`; it stays unresolved, so the duplicate guard still holds. Omit the setting for no daily limit; `0` blocks all new begins. The per-run limits still apply.

`begin_submission` also enforces the candidate's config at the boundary, under the same lock. It returns `permission_denied` unless `permissions.auto_apply_portal` (portal) or `permissions.auto_send_first_contact_email` (`direct_email`, `recruiter_outreach`) is `true`; a missing flag is `false`. It returns `excluded_by_filters` when the vacancy URL host matches `discovery.exclude_ats` or the employer is on `discovery.avoid_list`, and `duplicate_blocked` when another record for the same employer and role title has already moved past preparation without closing, even through a different URL. Preparation and reservation check the filters and the role duplicate too. `begin_archive` returns `permission_denied` unless `permissions.auto_archive_mail` is `true`. No tool writes `config/`, so an agent cannot raise its limits or grant itself a permission.

Preparation also needs the job terms read from the saved ad, as `job`: `salary` (`{min, max, currency, period}` with `period` one of `year`, `month`, `day`, `hour`), `location`, `work_arrangement` (`remote`, `hybrid`, `onsite`) and `office_days_per_week` (0 for remote, 5 for onsite unless the ad says otherwise). Each is required; `"unknown"` is an explicit value for anything the ad does not say. A missing field returns `job_fields_missing`. A known value outside config returns `excluded_by_filters`: the top of the salary range below `discovery.min_base_salary` (annual, in `discovery.currency`), a location not containing one of `discovery.allowed_locations` as whole words, an arrangement not in `discovery.allowed_work_arrangements`, or more than `discovery.max_office_days_per_week`. Unknown values, and a salary in another currency or period, pass and are listed in the packet's `job.unchecked`, which the attempt keeps. Reservation and `begin_submission` recheck the packet's terms against current config, so an older packet without them must be prepared again. Records already closed or submitted are never rechecked.

A host can pin the workspaces it may open by listing absolute paths, one per line, in `/etc/job-harness/allowed-workspaces` (`C:\ProgramData\job-harness\allowed-workspaces` on Windows), owned by the machine owner. When that file exists every other `--root` is refused with `workspace_not_pinned`, so a copied ledger with edited limits cannot be used. `JOB_HARNESS_WORKSPACE_PIN` can name one more pin file; it cannot remove the system one.

## Provider adapters and a GUI

`plan_adapter` emits one combined stage-and-note action, source revision and plan_id. A `board.sync` driver reads current state, changes only differences, and returns live observed stage/note plus evidence. `record_adapter_result` checks the host-attested observations against the current plan under the coordinator lock before recording a verified sync. The host is responsible for attesting that these came from a live read; the local harness cannot independently prove provider liveness. A changed canonical record invalidates the plan. The driver must not echo desired values as verification. `drive_board(harness, driver, arguments)` provides the host-side orchestration: one initial read, change only differences, one final read after changes, then a verified local event. Missing capabilities or a non-executable plan return adapter_not_executable, so a plan alone is not reported as sync success. Identical result replays remain valid after the run finishes. Its BoardStateDriver interface requires read, set_stage and add_note; the host supplies the implementation. An adapter failure is logged once with a stable failure_code, provider and exact record; two consecutive matching recorded failures produce stop_retrying guidance. Authentication/CAPTCHA/upload failures do not imply submission success.

Board state plans describe a connector-neutral driver boundary; there is no built-in browser robot. Agents can drive the same plan through available UI/API tools; a GUI/backend can provide a native driver. The harness never assumes a selector, browser brand, mailbox vendor or model. Driver permissions remain the host's responsibility. There is no always-on HTTP service or remote coordinator.

Harness.call serializes concurrent threads with a reentrant lock; separate instances/processes use shared read locks and exclusive write locks around coordinator snapshots. Readers wait for an active writer; a pending journal without an active writer still requires recovery. Replaying rebuild_pipeline refreshes the derived views again, even if the same record state recurs. Other mutations retain their saved result on identical replay. pending_recovery includes a ready rebuild call; read_record remains available under a shared lock so a recovery conflict's current and pending versions can be inspected. Structured tracking blocks take precedence over legacy filename filters; a malformed structured title or damaged tracking marker fails closed. Literal documentation examples must use a distinct marker such as `<!-- tracking example`. Reserved guide/view/answer filenames cannot become vacancies. Cancelled preparation replays suggest a new key only while the run is active and instruct the caller to stop unless the cancellation cause is resolved and the role remains in scope; all normal scope, duplicate and cap checks still apply. A GUI can call this API directly, render data/error/next and use the published schemas for forms. A separate authenticated service can wrap it later. MCP exposes tools to agents; ACP may connect a host to an agent, but it is not required by the ledger API. No agent framework is embedded.

## Measure workflow efficiency

Response bytes, tokens, model round trips, retries, elapsed time and cost measure different things. A smaller response is not proof of an equivalent token, cost or latency reduction. The host should record these alongside verified completed applications/inbox actions, and compare cost/time per correct completion over comparable tasks. The harness cannot infer model calls or billed cost from local events. Measure them in the host; do not label local coordination events as model round trips. Prefer completion events or bounded/backoff waits over waking a model for unchanged polls. Local batches remove intermediate model decisions; they do not remove the underlying external actions.
