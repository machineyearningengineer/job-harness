# Browser handoff

[Browser Relay](https://github.com/machineyearningengineer/browser-relay) is an optional companion. The ledger has no browser or cookie access. Use a separate browser host account for each candidate. A cooperating agent must use the relay exclusively for this session. Direct browser access bypasses its control checks.

## Start on the browser host

Install the [relay](https://github.com/machineyearningengineer/browser-relay#quick-start) on PATH. Run these commands in separate terminals, or manage the first as a user service.

```sh
jh browser serve
jh browser view
```

Use the desktop **Browser** button or **Open browser handoff** in the command palette for the default jobs session. If the desktop was opened over SSH, it forwards the viewer through the existing private connection. For a standalone viewer use `jh browser view --ssh user@host` and optionally `--identity PATH`. Keep the viewer process running while attached.

To separate concurrent runs, append the same `--run-id ID` to serve, view, status and mcp. Use the ID returned by start_run. Each name selects a separate persistent profile. A session name provides no submission authority. The desktop button targets the unscoped jobs session only.

## Connect an agent

Configure a second stdio MCP server alongside the ledger. The browser host owns the browser, including uploads. To share approved files, pass `--uploads /path/to/approved` to serve. Expose only a dedicated directory of reviewed files.

```json
{"mcpServers":{"jobs-browser":{"command":"jh","args":["browser","mcp"]}}}
```

Call browser_inspect, then act using the returned epoch and latest ticket. Use browser_handoff when a human must drive. The viewer takes control and explicitly hands it back. A disconnect during human control pauses the session. After handback, inspect the current page and compare it to the prepared packet before acting. An operator might already have submitted.

Browser Relay records whether an action ran. Only employer evidence can confirm an application. Keep prepare_application, begin_submission, a single submit and finish_submission in the ledger. Treat any ambiguous submission as outcome_unknown and reconcile it. A browser restart can preserve cookies while losing unsaved page state.

## Local browser, remote agent

Run `jh browser serve` locally, then `jh browser duplex --ssh user@host`. Use the printed Browser Relay MCP command on the agent host for this connection. Watch with the local viewer. Closing the tunnel disconnects the agent. Reinspect on reconnect. A live form stays on the machine where it opened.
