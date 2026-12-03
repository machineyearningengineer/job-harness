# Model probes

Fictional messages and project excerpts for testing [local models](../../docs/MODELS.md). Probes call a provider that is already running; they download nothing and cannot archive, send, apply or change records.

```sh
job-harness-local probe --model embeddinggemma2-text \
  --endpoint http://127.0.0.1:18081/v1 --output gemma-report.json \
  --harness /absolute/path/to/job-harness
job-harness-local probe --model laya-s256 \
  --endpoint http://127.0.0.1:18081/v1 --output laya-report.json \
  --harness /absolute/path/to/job-harness
job-harness-local probe --model kev-0.8b \
  --endpoint http://127.0.0.1:18082/v1 --output kev-report.json \
  --harness /absolute/path/to/job-harness
job-harness-local encoding-check --cache /absolute/model/cache --output encoding-report.json
```

- The **embedding probe** checks 32 vectors of 768 dimensions, five warm queries, one ranking and real CLI index/search anchors.
- **Decision probes** use [triage-fixture.json](triage-fixture.json): six cases, in original and reversed choice order, plus repeats and real CLI triage.
- **`encoding-check`** compares token IDs and pointer positions with [kev-reference-token-ids.json](kev-reference-token-ids.json), recorded from the author's SDK.

`native-*-2026-10-12.json` are the current measurements. Files without `native-` are older runs of the upstream Python/MLX wrappers; their timings are not native measurements, and the old Laya report is annotated because that prototype ignored reversed choice order. No report shows general accuracy or ranks the models.

Older reports use the category code `receipt` for an application confirmation; their recorded data is unchanged (see the [contract](../../resources/guides/job-harness-contract.md)). No weights or SDKs are stored here.
