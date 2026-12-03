# Daily review rehearsal

Two fictional messages: an application confirmation, and a recruiter asking for a reply about no known application. Nothing here reads real mail.

From this checkout, using a **new folder outside the repo** (macOS/Linux):

```sh
jh --root "$HOME/Career/daily-rehearsal" init
cp examples/daily-review/observations.json "$HOME/Career/daily-rehearsal/applications/evidence/daily-demo.json"
jh --root "$HOME/Career/daily-rehearsal" daily check --observations applications/evidence/daily-demo.json
jh --root "$HOME/Career/daily-rehearsal" call execute_batch --input examples/daily-review/record-review.json
jh --root "$HOME/Career/daily-rehearsal" daily check
```

In PowerShell, use `(Join-Path $HOME "Career/daily-rehearsal")` for `--root` and copy the fixture with:

```powershell
Copy-Item examples/daily-review/observations.json (Join-Path $HOME "Career/daily-rehearsal/applications/evidence/daily-demo.json")
```

1. The first check is read-only.
2. The batch starts a review run, records it (`daily_update` with `action=record_review`) and finishes the run, passing IDs between steps with `$ref`.
3. The last check reads the saved evidence and says no live mailbox was read.

Expect two recruiting messages, one reply request and one archive candidate. Nothing is created, archived, sent or booked: the rehearsal gives no human approval, and its old timestamp would fail the fresh-read check anyway. Rerunning the batch is recognised as a repeat; don't reuse its keys for different input.

For real use, read the [daily review guide](../../resources/guides/daily-review.md). `begin_mail_archive` is always a separate call, never part of a batch.
