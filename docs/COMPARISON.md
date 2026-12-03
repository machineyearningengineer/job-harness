# Job Harness compared

How Job Harness compares with Career-Ops, auto-apply bots such as ApplyPilot and AIHawk, and tracking in spreadsheets or Notion.

Most job-search bots are built to send as many applications as possible. Job Harness is built for what comes after you apply: one truthful CV, no double applies, replies and interviews tracked.

| | Job Harness | Career-Ops | Auto-apply bots (ApplyPilot, AIHawk) | Spreadsheets / Notion |
|---|---|---|---|---|
| **Built as** | Rust MCP server, SQLite ledger and native desktop app | Prompt and skill pipeline with a Go TUI | Python scraping and form-filling bot | Rows you keep by hand |
| **Works with** | Any MCP or CLI agent: Claude Code, Codex, Cursor, Hermes, Pi, local models | Claude Code, Codex, OpenCode | One bot loop and provider | You |
| **CV** | One verified master CV with tracks; each submitted version is frozen | A tailored PDF per job from a master CV | Rewritten per job by an LLM, can drift | Copy and paste |
| **Double applies** | Blocked, even when a portal's answer was lost | You submit by hand | Best-effort local logs | Your memory |
| **Interviews and inbox** | Company brief, a one-page brief before each call, inbox triage and debriefs | Scoring rubric, STAR stories, negotiation | Not covered | Loose notes |
| **Pipeline view** | Board and Sankey flow that keep rejected, withdrawn and silent apart | Terminal pipeline | An apply counter | Your own formulas |
| **Your data** | Plain files and SQLite in a folder you own | Local files | Plain-text YAML or env configs | Usually a cloud service |
| **License** | MIT | MIT | AGPL-3.0 / MIT | Proprietary |
