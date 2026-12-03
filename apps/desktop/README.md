# Job Harness desktop

A native desktop app built with Rust and [GPUI](https://gpui.rs). It runs the Job Harness core in-process (no web view), on a local workspace or a server over SSH.

## Features

- **Board.** Saved, Applied, Screening and Interviews columns with drag and drop, 5-second `⌘Z` undo, search (`⌘K`) and a hidden Archive.
- **Chat** (`⌘\`). Streams from your agent session (Hermes, Claude Code or Codex) with Stop, queued follow-ups and clickable workspace links. Hermes uses its active profile unless `JOB_HARNESS_HERMES_PROFILE` names one. On a server, chat talks to the server's agents ([details](../../docs/LINUX-SERVER.md#chat-with-an-agent-on-the-server)), and a turn keeps running while the app is offline.
- **Role drawer.** Overview, Brief, Packet and Notes tabs, plus a CV tree (`⌘D`) with Open, Reveal, Copy Path and PDF import.
- **Controls.** Click `0 / 25` to see and adjust daily limits per channel; click the status dot for diagnostics; switch the five permissions in Settings.
- **Local or remote.** Watches a local workspace live, or opens its own SSH connection to a server running `jh serve`, with a read-only board while the connection is down ([details](../../docs/LINUX-SERVER.md#open-it-from-your-computer)).

## Run

```sh
# Local workspace
cargo run --release --manifest-path apps/desktop/Cargo.toml -- --root "$HOME/Career/workspace"

# A server, over SSH
cargo run --release --manifest-path apps/desktop/Cargo.toml -- --ssh user@server [--identity KEY] [--socket PATH]
```

`--remote unix:PATH` opens a socket on this computer. With no arguments it reopens the servers `jh open` used recently (one window each), or else what `jh configure` saved.

## Design rules

- **Corner radii** come from `theme.rs`: `r_xs()` 3.5px (badges, keycaps), `r_sm()` 5px (buttons, rows, pills), `r_md()` 8px (inputs, cards), `r_lg()` 11px (popovers, modals). Don't use other values.
- **Inputs** have no visible border until focused, then show `theme::hairline_strong()`.
- **No middle dots (`·`)** between words; use spacing, brackets or hierarchy.
- **`(i)` buttons** only for settings with hidden side-effects (permissions, caps). Otherwise make the control explain itself (e.g. `10 upcoming →` jumps to those roles).
- **Settings shows only connectors** the selected agent can reach.
- **Expandable board columns** (Interviews, Archive) keep the parent column in place while children slide in.
- **Popovers** open beside their trigger with a 10–12px gap, never on top of it.
- **Chat starts fresh** on launch; earlier chats are read-only links into the agent's own history (no second chat store).
