# Development

Needs Rust 1.88+ (pinned in `rust-toolchain.toml`).

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo run -p job-harness-dev --locked -- repository        # links, assets, private data
cargo run -p job-harness-dev --locked -- contracts --check
```

`make check` runs the core set; `make check-package`, `make check-desktop` and `make check-models` cover packaging and the optional parts. The desktop app and model provider have their own manifests:

```sh
cargo test --manifest-path apps/desktop/Cargo.toml --locked
cargo test --manifest-path providers/local/native/Cargo.toml --locked
```

**Your real workspace is safe.** Source builds and `jh` commands run inside this checkout use a sibling development workspace (`../job-harness-development/workspace`) and ignore `JOB_HARNESS_WORKSPACE` and your saved default. Pass `--root PATH` to use another workspace.

## CI

Every pull request runs the Linux checks and the `browser-relay` job. For more, dispatch `.github/workflows/ci.yml` and pick `platforms` (`linux` by default, `macos`, `windows` or `all`) plus optional `desktop`, `models` and `packaging` checks.

The `browser-relay` job builds the Browser Relay and latch commits pinned as `RELAY_COMMIT` and `LATCH_COMMIT` and runs `jh browser serve`, `mcp` and `watch` against them and a real Chromium, under a temporary `HOME`: once with Relay's own grants, once with latch deciding. `make check` skips those tests. Change a pin in a pull request to adopt a newer Relay or latch. To run them yourself in a disposable Linux container or VM, put `browser-relay` and `latch` on PATH, set `BROWSER_RELAY_FULL` to a Chromium, then:

```sh
cargo test --locked -p job-harness --test browser_relay -- --ignored --test-threads=1
```

## Release

1. Bump `version` in `Cargo.toml`, `apps/desktop/Cargo.toml` and `providers/local/native/Cargo.toml`, and refresh the lockfiles.
2. Add `docs/releases/vX.Y.Z.md` and update `CHANGELOG.md`.
3. Pass the checks above, commit and push `main`.
4. Test the release: dispatch `.github/workflows/release.yml` on `main` with `tag=vX.Y.Z` and `dry_run=true`. It builds every target and publishes nothing.
5. Push tag `vX.Y.Z`, then dispatch `.github/workflows/release.yml` with `tag=vX.Y.Z` and `confirm_full_release=true`. It builds all five targets and publishes checksummed archives (`SHA256SUMS`).
