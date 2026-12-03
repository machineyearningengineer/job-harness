# Notes and transcripts

Start with whatever you have: rough work notes, an interview summary, a transcript or an approved CV. No questionnaire, microphone or model download is needed.

```sh
jh notes import --input supplied-notes.md --kind personal_notes \
  --link-project context/projects/example.md --key capture-example
jh notes list
jh notes review NOTE_ID --include-original
```

The linked project or application must already exist; leave the link out if unsure. Kinds stay distinct: `personal_notes`, `transcript`, `provider_summary`, `generated_summary`.

Each note keeps its original unchanged. An agent's interpretations are separate **proposals** that cite exact source lines; you accept the items you want, and the rest stay unapproved. The engine checks that citations point at real lines, not that an interpretation is true. Accepting never edits your CV or turns a claim into career evidence.

Dates are kept as you gave them; nothing is guessed. "Technical round next week" does not become a calendar date.

| Field | Meaning |
|---|---|
| `occurred_at` | Exact date/time you supplied |
| `occurred_period` | Rough period, kept as text |
| `recorded_at` | When Job Harness captured it |
| `valid_from` / `valid_to` | Validity you supplied |
| `supersedes` | An earlier note, which stays readable |

## Propose and review

Your agent can write the `propose_note` arguments itself, or a compatible chat model can draft them:

```sh
jh context enrich --note-id NOTE_ID \
  --endpoint http://127.0.0.1:11434/v1 --model GENERATIVE_MODEL --revision MODEL_REVISION \
  --source context/projects/example.md > draft.json
jq '.data.propose_arguments' draft.json | jh call propose_note
jh notes review NOTE_ID --proposal-id PROPOSAL_ID --include-original
```

`enrich` checks citations and writes nothing; it needs a chat model, not the embedding or decision models in [MODELS.md](MODELS.md). `accept_note` needs the current proposal hash, the chosen item IDs and who approved them. The optional dashboard (`gui --allow-local-writes`) shows the original, proposals and citations on one page.

Archiving a note hides it from review and search but keeps everything; direct reads and full bundles still include it.

## Find related history

```sh
jh call context_pack <<'JSON'
{"task":"Prepare a project review","project":"context/projects/example.md","query":"autonomy","limit":8}
JSON
```

Search is exact by default. A context pack returns passages with their dates, line anchors, a reproducible hash and any gaps. Optional [local models](MODELS.md) help when wording differs; they return passages, not conclusions.

## Other sources

Notes from apps like [Google Foresight](https://developers.googleblog.com/google-ai-edge-with-embeddinggemma-2/) or [Granola](https://help.granola.ai/article/granola-mcp) can be pasted or imported; a provider's summary stays labelled as one.

For an audio file, `jh context transcribe --audio FILE` sends it to a transcription endpoint you choose and returns draft text. It never records live or accepts anything automatically. Only synthetic tests cover it; no specific transcription model has been verified.

See also: [everyday workflows](../resources/guides/workflows.md) · [backups](BACKUP.md)
