# Backup and moving

Two ways to copy a workspace: `jh sync` backs it up to a private git repository, and a `.jhb` bundle is a one-off file export.

## Sync with git

```sh
jh sync --remote <empty-private-git-url>   # once
jh sync                                    # any time after
```

`jh sync` saves the SQLite store (`applications/operations/harness.sqlite`) cleanly, commits whatever changed and pushes. It holds the store's write lock from the save through the commit, so nothing lands in between. If another process is still reading the store, it fails with `checkpoint_incomplete` rather than commit a stale copy; the next run retries. On any failure it exits non-zero and names the step. Commits use your git `user.name` and `user.email`, or `Job Harness` / `job-harness@localhost` if unset.

### Move between computers

Use the workspace on **one computer at a time**.

1. Run `jh sync` where it is now and stop using it there (on a server: `systemctl --user stop job-harness job-harness-sync.timer`).
2. On the other computer, `git clone` it the first time and run `jh setup --workspace PATH`, or run `jh sync --pull` in a copy you used before.

Git stops a stale copy from overwriting newer work: a copy that missed changes cannot push (`sync_behind`), and `--pull` only fast-forwards. If both copies changed (`sync_diverged`), pick one with `jh sync --keep this` or `--keep backup`; the other is saved as a `replaced-*` branch.

## Export a bundle

```sh
jh workspace export --output "$HOME/Career/backup.jhb"
jh --root "$HOME/Career/restored" workspace import --input "$HOME/Career/backup.jhb"
```

| Scope | Contains | Use it for |
|---|---|---|
| `workspace` (default) | Everything: context, content, config, applications, submission history, saved evidence, outputs, original sources | Restoring or moving a search. Keeps the retry blocks on unknown or begun attempts. |
| `profile` | Context, content, answer sources and primary CV; no application history | Starting fresh elsewhere. Refused while any attempt or mail archive is unfinished. |

Neither scope includes generic guides and skills, git history, caches or host settings.

**Bundles are plain, unencrypted ZIP files.** Common credential filenames are filtered out, but nothing scans file contents. Check evidence and source files before sharing, and encrypt the bundle with a separate tool. Never keep credentials or browser sessions in the workspace.

Import is strict. It accepts only known workspace paths and the files the manifest lists, verifies every SHA-256, and refuses symlinks, path traversal, duplicate or case-colliding names, encrypted or Zip64 archives and an interrupted store journal. Limits: 10,000 files, 32 MiB per file, 256 MiB total, 2 MiB manifest. It builds the new workspace beside the target and moves it into place only after every check passes; it never merges into or replaces a non-empty folder, and refuses targets inside the code checkout.

Export waits for in-progress writes; pause your own manual edits while it runs. A full restore keeps all submission and mail-action history. Archive selections you approved before must be approved again, and started or unknown mail changes still need checking in the mailbox. An older backup cannot prove that nothing happened after it was made.

A copy is not live sync: two machines can act independently. Pick one active workspace, and never run several clones of a logged-in VM against the same store.
