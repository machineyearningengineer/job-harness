# Install

| Platform | Command |
|---|---|
| macOS / Linux | `curl -fsSL https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.sh \| sh` |
| Windows (PowerShell) | `irm https://raw.githubusercontent.com/machineyearningengineer/job-harness/main/scripts/get.ps1 \| iex` |
| Homebrew | `brew install machineyearningengineer/tap/job-harness` (desktop app: `brew install --cask machineyearningengineer/tap/job-harness-desktop`) |
| Cargo (Rust 1.88+) | `cargo install --git https://github.com/machineyearningengineer/job-harness job-harness` |
| A cloned checkout | `./scripts/install.sh` (Windows: `./scripts/install.ps1`) |

The installers download a prebuilt binary and check its SHA-256. Archives and `SHA256SUMS` for macOS, Linux and Windows are on [GitHub Releases](https://github.com/machineyearningengineer/job-harness/releases). To update, run the installer again.

## Set up a workspace

Keep your career workspace outside any software checkout:

```sh
jh setup          # ~/Career/workspace, or --workspace PATH
jh status
jh connect mcp
```

`jh` picks the workspace from `--root PATH`, then `JOB_HARNESS_WORKSPACE`, then the default saved in `~/.config/job-harness/settings.json`.

## Next

- Connect an agent: [AGENT-SETUP.md](AGENT-SETUP.md)
- Back up or move: [BACKUP.md](BACKUP.md)
- Run on a server: [LINUX-SERVER.md](LINUX-SERVER.md)
- Optional: [desktop app](../apps/desktop/README.md), [CV builder](CV.md), [local models](MODELS.md)
