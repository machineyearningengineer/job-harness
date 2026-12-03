# Contributing

Contributions are welcome when they fix a reproducible problem or improve an agreed workflow.

## Start with an issue

Search existing issues and PRs first; add new evidence to an existing thread rather than opening a duplicate.

- **Bugs:** use the bug report form with the expected result, what happened, your version and platform, and the smallest fictional reproduction. A focused fix can come with it.
- **Bigger changes** (new capabilities, connectors or dependencies; changes to schemas, storage or recovery; broad UI redesigns): open a change proposal and wait for a maintainer to agree the scope before you start. An open or unanswered proposal is not agreement.
- **Small fixes** (typos, broken links, clear doc corrections, narrow fixes with a reproduction) can go straight to a PR.
- **Security problems:** report privately as described in [SECURITY.md](SECURITY.md). Never put secrets or candidate data in an issue.

## Send one reviewable PR

- Link the issue, or explain the small fix and how to reproduce it.
- Keep it to one change, with its tests, docs and regenerated contracts. Leave unrelated cleanup out.
- Say which checks you ran, on which platform, and what you could not check. Don't call a cross-build a native test or a mock a live integration.
- For visible UI changes, attach before/after screenshots with fictional data, plus a short video (about 30 s) for interactions like dragging or loading. Name the OS you tested.
- Screenshots and recordings must show the real behaviour, with no personal records, account IDs, home paths, tokens or credentials. Label mock-ups.

CI runs only when a maintainer starts it; report your local results (see [DEVELOPMENT.md](docs/DEVELOPMENT.md#ci)).

AI help is fine; the bar is the same. Review the whole diff, check the behaviour and report real results, not generated claims. A person or organisation must stand behind every agent submission and answer questions about it.

Only submit work you have the right to contribute. Contributions are [MIT licensed](LICENSE); keep upstream copyright and license notices.

## What we close

Duplicate, empty, promotional or mass-generated PRs; unsolicited formatting sweeps, speculative rewrites and dependency churn; repeated bumps. Also invented evidence, copied private data, unreviewed patches, and disabled tests or guards used to get a green build.

Dependency bumps for a published advisory are welcome with a reason and checks. Adding or replacing a dependency, or a bump that changes behaviour, needs a change proposal.

## Project boundaries

- Candidate facts, CVs, applications, inbox extracts and bundles never enter this repo. Tests and screenshots use fictional data. Credentials stay in the host; model weights and runtimes are separate downloads.
- CLI, MCP and the app all call the same `Engine::call`. Don't add another source of truth, raw SQL, shell execution or expression evaluation to the engine.
- Keep original sources and exact file bytes, including fields an importer doesn't recognise. Summaries and model proposals stay separate from approved facts.
- Keep schemas versioned, output bounded and idempotency intact. A tool listing or suggested next step never grants permission to contact an employer. See the [tool contract](resources/guides/job-harness-contract.md).
- Keep the [submission rules](docs/ARCHITECTURE.md#key-rules): a begun or unknown submission stays blocked until its outcome is checked, and a cache failure never allows a retry. Storage changes need an explicit migration and compatibility fixtures.

Read [AGENTS.md](AGENTS.md), [ARCHITECTURE.md](docs/ARCHITECTURE.md) and the [tool contract](resources/guides/job-harness-contract.md) before changing behaviour. The owner decides visibility, publishing, paid services and host access.

## Where things live

| Change | Path |
|---|---|
| States, identities, canonical encoding | `crates/harness-domain/` |
| Capabilities, schemas, provenance, recovery | `crates/harness-core/` + `resources/schemas/` |
| MCP, ACP, model endpoints, dashboard | `crates/harness-protocol/` |
| CLI and workspace selection | `crates/harness-cli/` |
| Agent skills | `resources/skills/` |
| Desktop app, local models | `apps/desktop/`, `providers/local/` |
| Checks and release packaging | `xtask/` + `.github/workflows/` |

## Check your change

The normal suite needs no model, account or real workspace; use `jh demo --workspace PATH` with a new folder or a synthetic fixture. Run `make check` for behaviour changes (commands in [DEVELOPMENT.md](docs/DEVELOPMENT.md)), and the package check against a copied binary for packaging or embedded resources.

Regenerate TypeScript contracts with `cargo run -p job-harness-dev --locked -- contracts`; never hand-edit them. For durable operations, test repeated keys, partial failures and interrupted work.

For doc-only PRs, read the rendered text, and run `cargo run -p job-harness-dev --locked -- repository` if links or assets changed.
