<div align="center">
  <img src="docs/assets/icon.svg" width="72" height="72" alt="Job Harness">
  <h1>Job Harness</h1>
  <p>Let your AI agent run your job search without applying twice or making things up.</p>
</div>

<p align="center">
  <img src="docs/assets/showcase-brief.png" alt="The Job Harness desktop app with agent chat, application board and interview brief (sample data)" width="100%">
</p>

## How it works

<p align="center">
  <img src="docs/assets/product-flow.svg" alt="Find and vet roles, prepare the CV and brief, review and submit, track honestly" width="100%">
</p>

1. **Find.** It checks the job boards you name and drops roles that miss your salary, location or avoid list, or that you already have.
2. **Prepare.** It tailors your master CV using only facts you approved, and writes a company brief.
3. **Apply.** You choose how much it does alone; each application is capped per day and never retried while its outcome is unknown.
4. **Track.** Replies, interviews and rejections land on one board, with a one-page brief before each interview.

<p align="center">
  <img src="docs/assets/delegation-modes.svg" alt="Three modes: Drafts only (default), Assisted, Autonomous" width="100%">
</p>

<details>
<summary><strong>Watch the walkthrough</strong></summary>
<p align="center"><img src="docs/assets/demo.gif" alt="Animated walkthrough of the desktop app" width="100%"></p>
</details>

## Get started

Paste this into your agent (Claude Code, Codex, Cursor, Hermes or any other):

```text
Read https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/docs/AGENT-SETUP.md and set up Job Harness for me.
```

Or install it yourself on macOS or Linux ([other options](docs/INSTALL.md)):

```sh
curl -fsSL https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.sh | sh
jh setup
```

Or download the app from [Releases](https://github.com/machineyearningengineer/job-harness/releases) and click **Try with sample data** (first time: right-click it and choose **Open**).

## Back up, move, or run it on a server

```sh
jh sync --remote git@github.com:you/my-career.git   # once, to an empty private repository
jh sync                                             # any time after
```

Use your workspace on one computer at a time: `jh sync` here, then `git clone` it into `~/Career/workspace` there and run `jh setup`. Back on a copy you used before, run `jh sync --pull`; if both copies changed, pick one with `jh sync --keep this` or `--keep backup` and the other is saved as a branch.

For an always-on server, follow [docs/LINUX-SERVER.md](docs/LINUX-SERVER.md), then `jh open --ssh you@server` opens it in the app.

## How it compares

| | Job Harness | Career-Ops | Auto-apply bots (ApplyPilot, AIHawk) | Spreadsheets / Notion |
|---|---|---|---|---|
| Works with | Any agent: Claude Code, Codex, Cursor, Hermes, local models | Claude Code, Codex, OpenCode | One bot and provider | You |
| CV | One verified master, tailored without new claims | A tailored PDF per job | Rewritten per job, can drift | Copy and paste |
| Double applies | Blocked, even when a portal's answer was lost | You submit by hand | Best-effort logs | Your memory |
| Interviews | Company brief plus a one-page brief before each call | Rubric, STAR stories, negotiation | Not covered | Loose notes |
| Your data | Plain files in a folder you own | Local files | Plain-text configs | Usually a cloud service |

## What's an agent harness?

<p align="center">
  <a href="https://cdn.jsdelivr.net/gh/machineyearningengineer/job-harness@main/docs/assets/harness-explainer.mp4"><img src="docs/assets/harness-explainer.gif" width="200" alt="An agent on a harness, walked by its wrangler"></a><br>
  <a href="https://cdn.jsdelivr.net/gh/machineyearningengineer/job-harness@main/docs/assets/harness-explainer.mp4">Watch the 30-second explainer</a> by <a href="https://x.com/i/status/2128236547602632704">Josie Kins</a>
</p>

## Learn more

- [What the agent does each day](resources/guides/career-operations.md) · [CVs](docs/CV.md) · [Automation and permissions](docs/AUTOMATION.md)
- [Architecture](docs/ARCHITECTURE.md) · [Tool contract](resources/guides/job-harness-contract.md) · [Development](docs/DEVELOPMENT.md)

MIT licensed.
