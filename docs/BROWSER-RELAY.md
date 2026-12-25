# Browser handoff

[Browser Relay](https://github.com/machineyearningengineer/browser-relay) runs the browser. Job Harness keeps the application record and enforces one submission. Your agent connects to both. Each project installs and upgrades separately.

## Connect once

1. [Install Relay](https://github.com/machineyearningengineer/browser-relay/blob/main/docs/INSTALL.md) on the browser host and on any viewing computer. Put it on PATH. Use a separate host account per candidate.
2. Run `jh browser serve` on the browser host. Keep it running. On Linux, `jh service install-browser` does that as a user service. It uploads only from `~/.local/share/job-harness/approved-uploads` (or `--uploads DIR`). When `jh mcp` runs on the same host, `prepare_application` copies each packet's frozen CV there and returns it as `upload_file`; put nothing else there by hand.
3. On the same host, run `jh connect mcp --servers`. Copy `data.mcpServers` to your agent. It includes the ledger and, when the local jobs socket is available, `jh browser mcp`. Restart the agent after configuration changes. Check `get_status` before inspecting. Relay releases before its tool rename call it `browser_status` and the handoff `browser_handoff`; Job Harness handles both, so update Job Harness before Relay.
4. Use **Browser** in the desktop app for the default jobs session, or run `jh browser view`. A remote desktop connection forwards the viewer over SSH.

Leave `preferred_browser` null in `config/career-ledger.json` to prefer a connected Relay. Set it to your host's adapter name, such as `playwright` or `cdp`, to use that integration instead. Configure that adapter in your host. Headless is a display mode. A bare driver needs its own tools and won't provide Relay's exclusive handoff. Never attach two drivers to the same session.

## Pause one application

For isolation, pass the same record path to every command. The path selects a persistent profile by digest. It grants no authority. Per-run sessions accept `--run-id ID` instead: 1 to 43 lower-case letters, digits or hyphens, such as a ledger-generated run ID. A run ID with capitals or underscores is refused, because Relay's grants cover only sessions named that way; a profile already made under such a name stays in Relay's folder, untouched.

```sh
# Browser host, separate processes
jh browser serve --application applications/example.md
jh browser mcp --application applications/example.md  # agent's stdio command

# Operator's computer
jh browser watch --application applications/example.md --ssh user@host --open
```

`jh browser mcp` speaks to Relay as the agent `job-harness`, and `jh browser watch` and `jh browser status` as `job-harness-watch`, through `BROWSER_RELAY_AGENT` (a name you set yourself is kept). A Relay with built-in grants serves only agents a person granted, so grant both on the browser host:

```sh
browser-relay grant --agent job-harness
browser-relay grant --agent job-harness-watch --observe
```

A grant covers every eligible session on the host (one named in lower-case letters, digits and hyphens), including the one each application gets, and lasts 90 days unless you pass `--days N` (at most 366). `browser-relay grants` shows when each expires; run the same `grant` command again to renew it. Relays without grants ignore the name.

Every browser call also says which agent session made it. `jh browser mcp` passes `ACP_SESSION_TAG`, which `jh` sets for the agents it starts over ACP, or else the `org.job-harness/acp-session` key in the call's `_meta`. Relay reports it as `acpSession` in the control events of a handoff, and keeps it as `caller` with each action in the session's `operations.jsonl`. A tag is 1 to 128 letters, digits, `.`, `_`, `:` or `-`, starting with a letter or digit; Relay drops any other and still runs the call. It is a label and grants nothing: an agent without a grant is refused whatever its tag.

### With latch

[latch](https://github.com/machineyearningengineer/latch) can issue and revoke these grants instead, and keep a receipt of each action with the tag. Job Harness needs no other setting. In a terminal on the browser host, with latch running (`latch up`), grant both agents there:

```sh
latch browser grant job-harness --identity 'jobs,jobs-*' --direct
latch browser grant job-harness-watch --identity 'jobs,jobs-*' --observe --direct
```

Then switch each session over, once it has been served:

```sh
browser-relay latch on --key="$(latch browser key)" --session jobs
latch browser trust HOST_KEY  # the command latch on prints; once per host
```

Restart that session's `jh browser serve`. `browser-relay status --session jobs` then shows `"provider":"latch"`, and `blocked` with the reason while agents are allowed nothing.

- `jobs` is the default session and `jobs-*` every application's and run's, so the grant leaves your other browsers alone. Quote it, or your shell may expand the `*`. Don't grant every session you have: that would include your own logins. A browser you name with `--browser`, such as `mac-chrome`, needs its own name in the list.
- **The switch is per session.** Relay decides for a new application's or run's session until you switch that one too. [browser-relay#172](https://github.com/machineyearningengineer/browser-relay/issues/172) asks for one switch per host. To let nothing in without latch, revoke Relay's own grants: `browser-relay revoke --agent job-harness`, and the same for `job-harness-watch`. A session you have not switched then refuses both agents.
- `--direct` is needed because your agent starts `jh browser mcp` itself, not through latch. Any program running as you could use these agent names.
- A grant lasts 30 days unless you pass `--days N` (at most 365). To change or renew one, revoke it first: `latch browser revoke agent job-harness`. That also cuts the agent off at once in every switched session. Revoking a single `jobs-…` session takes `jobs-*` out of the grants.
- latch decides who may connect. It judges single actions only while a session's action policy is on (`browser-relay policy on`), which is off by default. Receipts are kept either way.
- **From another computer, `watch`, `status` and `mcp` are refused in a switched session.** Relay asks latch on the machine where the command runs, and the session trusts only the browser host's latch. So `--ssh`, and a browser shared with `jh browser duplex`, don't work for them there. Run `jh browser watch` on the browser host, without `--ssh` or `--open`, and open the viewer from your computer: `jh browser view --application applications/example.md --ssh user@host`. The viewer needs no grant.
- If latch stops, agents in a switched session can do nothing until it is back. Relay never falls back to its own grants there.

Omit `--ssh` locally. Use `--identity PATH` with SSH when needed. Watch subscribes to MCP Events, checks for an existing pause (`get_status`, or `browser_status` on an older Relay) and prints an alert. macOS and Linux also attempt a desktop notification. With `--open` it also opens the matching viewer on each pause, one at a time, and keeps listening. It exits only when the session disconnects or Relay answers neither status name, so run it under a service manager that restarts it. Use `jh browser view` to connect directly.

Inspect, use the current epoch and one-use ticket, then call `hand_off` (`browser_handoff` on older Relay) with the epoch and a purpose of `authentication` or `question`. No private text belongs in a notification. The agent can keep preparing other roles in the same run while this browser waits. Use independent sessions within the concurrency limit. Only use `wait: true` for blocking handback or a dedicated approval client.

A CAPTCHA never blocks a run. `jh browser mcp` refuses a `verification` handoff before it reaches Relay, under the old or new tool name or a gateway prefix such as `<route>__hand_off`, so the browser never pauses for one. A workflow script can build a handoff at run time, so Relay checks those: `jh browser mcp` always starts it with `BROWSER_RELAY_WORKFLOW_HANDOFFS=authentication,question`, and a script's handoff for anything else, or with no purpose, ends the run without pausing the browser. `run_workflow` (`browser_run`) works only once Relay's `tools/list` shows that limit. An older Relay ignores the setting, so there it is refused and left out of `tools/list`: use the individual tools instead. A handoff a script is allowed always waits for the person. Relay receives each request as Job Harness read it, and a line Job Harness cannot read as one JSON object is answered with a parse error and goes no further. The agent sets the role aside with `update_application` tracking `blocked: "captcha"` and the page as `blocked_url`. That cancels the role's unstarted reservation and lists it in `review_queue`, `daily_check` and the pipeline's **Do later** section. If Submit had already begun, the attempt stays `outcome_unknown` and is reconciled before any retry. Clear it later in a trusted browser and set `blocked` to null.

After explicit handback, inspect again and compare the form to the prepared packet. A viewer disconnect leaves control paused. A browser restart may lose drafts. Never infer submission from a click or event. Keep `prepare_application`, `begin_submission`, a single submit and `finish_submission` in the ledger. Reconcile any uncertain result before proceeding.

## Passkeys

For a new workflow requiring local credentials, run `jh browser serve --passkeys` on the machine with Chrome and your provider. With a remote agent, use `jh browser duplex --browser mac-chrome --passkeys --ssh user@host` instead. Approve in the actual Chrome window and hand back explicitly.

## Browser identities

A browser that sites already trust can serve the agents of another host. On the Mac, `jh browser serve --browser mac-chrome --passkeys` runs dedicated installed Chrome with its own profile, and `jh browser duplex --browser mac-chrome --ssh user@host` publishes it on the agent host under that name. Run them as two services so a dropped tunnel never closes the browser. Its cookies, passkeys and profile stay on the Mac: only the agent socket and the name cross. `browser-relay list` on the agent host lists it, and `get_status` reports `identity: mac-chrome`.

On the agent host, `jh browser pin --browser mac-chrome` pins it; `jh browser pin` unpins. Each agent reads the pin once, when its browser starts, so a run keeps the browser it started with. `jh browser mcp --browser NAME` selects one for a single agent. A pinned browser that is not reachable is an error, never a fallback to the jobs session. Serve, status and remote commands ignore the pin.

An existing remote tab stays on its host. Use a site's own device flow or [participating-site approval](https://github.com/machineyearningengineer/browser-relay/blob/main/docs/HANDOFF.md#dedicated-approval-client). Universal passkey redirection is unavailable.
