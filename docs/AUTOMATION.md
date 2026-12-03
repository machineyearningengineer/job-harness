# Automation and permissions

Job Harness runs no always-on AI process. A scheduler runs a cheap local check and wakes your agent only when something needs it.

## How background runs work

1. **A scheduler runs the check.** `launchd` (macOS), a `systemd` timer (Linux) or your agent's scheduler (`hermes cron`, T3 Code scheduled tasks) runs `jh call daily_check --input '{}'`, for example every 15 minutes in work hours. It takes about 15 ms and uses no model tokens.
2. **The agent wakes only for real work.** An interview within 90 minutes, a new email to sort or a scheduled window opening starts one bounded run of your agent (Hermes, Claude Code, Codex or Pi).
3. **Sleep is handled.**
   - When a Mac sleeps, `launchd` runs missed jobs as soon as it wakes.
   - **Keep Mac awake during runs** (Settings) wraps each agent turn in `caffeinate -di`, then lets the Mac sleep again.
   - For 24/7 runs, use a small server: see [LINUX-SERVER.md](LINUX-SERVER.md).

## Delegation modes

Settings → Delegation sets the permission flags in `config/career-ledger.json`. Every workspace starts in **Drafts only**.

| Mode | Portal applications | First-contact emails | Recruiter replies | Inbox archive |
|---|---|---|---|---|
| **Drafts only** (default) | Prepared, not sent | Drafted | Drafted | Off |
| **Assisted** (recommended) | Sent, within the daily cap | Drafted | Drafted | On, after checking confirmations |
| **Autonomous** | Sent, within the daily cap | Sent, if nothing was sent to them before | Sent, after checking the live Sent folder | On, after checking confirmations |

### Always yours, in every mode

- Choosing or changing interview times
- Interviews, negotiating and accepting offers
- CAPTCHAs, MFA and login walls. In a live session the agent hands you the tab; unattended, it stops and records `outcome_unknown` and never retries blindly.
- Passing one-time credentials (see [SECRETS.md](SECRETS.md))
