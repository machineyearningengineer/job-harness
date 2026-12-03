# Connect an agent

Your agent brings reasoning, browsing, search, mail and calendar; Job Harness brings the career ledger and its safety rules.

## Over MCP (recommended)

```sh
jh setup --workspace "$HOME/Career/workspace"
jh --root "$HOME/Career/workspace" connect mcp
```

Paste the printed `command` and `args` into your agent's MCP config. The default `--tool-profile focused` lists 12 core tools and loads the rest on demand through `inspect_tools`; `--tool-profile full` lists all 40.

## Or over the CLI

```sh
jh --root "$HOME/Career/workspace" call bootstrap --input '{"operation":"daily_check","capabilities":[]}'
jh --root "$HOME/Career/workspace" call review_queue --input '{"limit":10}'
jh --root "$HOME/Career/workspace" call query_batch --input examples/agent/inspect.json
```

Every call returns one JSON object: `schema_version`, `ok`, `data`, `error`, `next`. See [AGENT-SETUP.md](../../docs/AGENT-SETUP.md) and the [tool contract](../../resources/guides/job-harness-contract.md).
