# Secrets, connectors and browsers

Job Harness never stores passwords, portal logins or API tokens in your workspace, git history, database or chat. Your agent host owns search, mail, calendar and browsing; Job Harness owns career state and the safety rules.

## One-time secrets

When an agent needs a short-lived credential, such as a portal password or a verification code:

1. **Emailed codes first.** If the code goes to an inbox the agent can already read, it fetches the code itself instead of asking you.
2. **Ask only when it must.** For a password, SMS or authenticator code, or an inbox it cannot read, it asks you. The request expires (default 5 minutes); if you don't answer, the agent pauses that one role and carries on with the rest.
3. **Use the host's secret card if there is one** (for example T3 Code's `request_secret`).
4. **Otherwise use `jh secret`** (desktop app or any CLI agent).

```text
Agent requests a secret (label, reason, fields, TTL; never the value)
  → you enter it in the desktop Secret window or `jh secret fulfill <id>` (masked input)
  → one 0600 file per field, with a countdown
  → agent reads it once (`jh secret read <id> <field>`)
  → the file is overwritten with zeros and deleted
```

- Values never appear in prompts, tool arguments, notes or request metadata.
- Files live in owner-only temp storage (`$TMPDIR/job-harness-secrets-<user>/`, folder 0700, files 0600), outside your workspace.
- Single use by default: the last read wipes the file.
- Default lifetime 300 s, maximum 900 s; unread secrets are wiped when they expire.
- While a secret is live, the desktop app shows a countdown badge with **Destroy**.

```sh
jh secret request \
  --label "Workday Sign-In" \
  --reason "Sign in to submit Senior Backend Engineer application" \
  --url "https://company.wd3.myworkdayjobs.com" \
  --field "email:Email:text" \
  --field "password:Password:secret" \
  --ttl 300
jh secret fulfill <request_id>         # you, with hidden input
jh secret read <request_id> email      # the agent
jh secret read <request_id> password   # last field: wiped after this read
jh secret list
jh secret revoke <request_id>
```

## Recommended connectors

Every connector is optional and swappable.

| Need | Default | Alternatives |
|---|---|---|
| Agent | Codex CLI, Claude Code or Hermes, using their own login | Cursor, OpenCode, a local OpenAI-compatible server |
| Career ledger (required) | `jh connect mcp` | `jh` CLI |
| Mail and calendar | A shared MCPorter gateway (Gmail + Google Calendar) | A Gmail or Outlook MCP in one agent |
| Web search | The agent's built-in search | Exa, Brave, Tavily or Firecrawl MCP for bulk scouting |
| Browser (job portals) | Your host's built-in browser, Hermes `browser_*` or Playwright MCP | Chrome DevTools on a dedicated job-search profile |
| Passwords and codes | The host's `request_secret` or `jh secret` | Logging in yourself in the dedicated browser profile |

Register mail and calendar once in MCPorter (`~/.mcporter/mcporter.json` or `~/.config/mcporter/mcporter.json`) so they keep working when you switch agents. A connector registered in one agent only (`~/.claude.json`, `~/.codex/config.toml`) shows as **In Claude only** / **In Codex only** in Settings → Tools & connectors.

## Search first, browser only when needed

Use web search and fetch for reading (most turns): it is fast, cheap and carries no login risk. Use a real browser only for JavaScript-heavy pages, filling application forms (Ashby, Greenhouse, Lever, Workday) or signed-in sites (LinkedIn, Wellfound).

## Browser sessions

**Never copy or export your personal browser's cookies.** On macOS that triggers Keychain prompts and looks like malware, and it would expose your bank, email and password manager to prompt injection from job listings.

Instead:

1. **Use a dedicated job-search profile:** Playwright or Chromium with its own `--user-data-dir` (e.g. `~/.local/share/job-harness/browser-profile`). Sign in once, by hand, to only the job sites you want automated.
2. **Hand over for MFA, OAuth and CAPTCHAs:** the agent pauses, you finish the login in that tab, and it carries on.
3. **Or attach to one tab** you choose (e.g. through a Chrome DevTools MCP), never the whole browser.
