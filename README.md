<div align="center">
  <img src="docs/assets/icon.svg" width="72" height="72" alt="Job Harness">
  <h1>Job Harness</h1>
  <p>A private job-search tracker your AI agent works in. It remembers every application, keeps your CV truthful and stops double-applies. Everything stays in one folder you own.</p>
</div>

<p align="center">
  <img src="docs/assets/showcase-brief.png" alt="The Job Harness desktop app with agent chat, application board and interview brief (sample data)" width="100%">
</p>

## Get started

Pick one.

**Ask your agent** (Claude Code, Codex, Cursor, Hermes or any other). Paste this:

```text
Read https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/docs/AGENT-SETUP.md and set up Job Harness for me.
```

**Or install it yourself** (macOS or Linux):

```sh
curl -fsSL https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.sh | sh
jh setup
```

`jh setup` makes your workspace in `~/Career/workspace` and says how to connect your agent. Homebrew, Windows and other options: [docs/INSTALL.md](docs/INSTALL.md).

**Or just open the app.** Download Job Harness from [Releases](https://github.com/machineyearningengineer/job-harness/releases) and click **Try with sample data**. It is unsigned, so the first time right-click it and choose **Open**.

## Every day

Ask your agent what needs attention today, or open the app.

## Back up, move, or run it on a server

```sh
jh sync --remote git@github.com:you/my-career.git   # once, to an empty private repository
jh sync                                             # any time after
```

Use your workspace on one computer at a time. To move it, run `jh sync`, then on the other computer `git clone` it into `~/Career/workspace` and run `jh setup`. Coming back to a copy you used before: `jh sync --pull`.

To keep it on an always-on server, follow [docs/LINUX-SERVER.md](docs/LINUX-SERVER.md). Then `jh open --ssh you@server` opens it in the app, and clicking the app reopens it.

## Learn more

- [What the agent does each day](resources/guides/career-operations.md) · [CVs](docs/CV.md) · [Automation and permissions](docs/AUTOMATION.md)
- [Architecture](docs/ARCHITECTURE.md) · [Tool contract](resources/guides/job-harness-contract.md) · [Development](docs/DEVELOPMENT.md)

MIT licensed.
