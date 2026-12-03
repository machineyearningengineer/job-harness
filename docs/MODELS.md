# Local models (optional)

Job Harness needs no models. The separate `job-harness-local` provider adds local search embeddings and typed decisions (such as triaging an email). Writing stays with your agent. No model output can send, archive or change career facts; every result is a suggestion for review.

## Models

| Model | Weights | Runtime | Verified on |
|---|---:|---|---|
| EmbeddingGemma2 text 270M (search) | 157 MiB | LiteRT-LM 0.18, CPU | macOS arm64 |
| Laya s256 (decisions) | 647 MiB | MediaPipe 1.1 DecisionMaker, CPU | macOS arm64 |
| Kev 0.8B (decisions) | 1.71 GiB | Separate Swift/MLX scorer | Apple Silicon, macOS 26+ |

These are the only supported models. Weights download straight from the publishers at pinned versions and hashes; we host no copies. The catalog is [models.json](../providers/local/models.json), native libraries are in [runtimes.json](../providers/local/runtimes.json), and [summary.json](../providers/local/summary.json) is generated from both.

- **Platforms.** Google publishes runtimes for macOS arm64, Linux x86_64/aarch64 and Windows x86_64 (MediaPipe also Windows arm64); Linux needs glibc 2.28. Only macOS arm64 has actually been tested. There is no Gemma runtime for macOS x86_64 or Windows arm64.
- **Downloads.** Runtimes are separate from weights (macOS: LiteRT-LM 21 MB, MediaPipe 43 MB, Kev Metal kernels 68 MB). `info --runtime ID` lists sizes and hashes for other platforms. The installer extracts only the named native library from the publisher's archive; it never runs pip or Python.
- **Memory** depends on hardware and input. `working_memory_bytes: null` means unknown, not zero.

**Sources and licenses.**
[Gemma](https://huggingface.co/litert-community/embeddinggemma-2-text-270m-litert-lm) (Apache 2.0; 768 dimensions, 2,048 tokens).
[Laya](https://ai.google.dev/edge/mediapipe/solutions/decision_maker) (its [model card](https://huggingface.co/litert-community/laya-LiteRT) says Apache 2.0, but the download itself carries no license metadata; Google publishes no C header, so the adapter pins the exact library hash and ABI as an experimental interface).
[Kev](https://huggingface.co/jaredpalmer/kev-0.8b) on [Qwen 3.5 0.8B](https://huggingface.co/Qwen/Qwen3.5-0.8B-Base) (Apache 2.0), using MIT-licensed [mlx-swift-lm](https://github.com/ml-explore/mlx-swift-lm) and [mlx-swift](https://github.com/ml-explore/mlx-swift).
Exact revisions and SHA-256 for every file are in the catalog.

## Install

```sh
cargo build --release --locked --manifest-path providers/local/native/Cargo.toml
job-harness-local list
job-harness-local info --model laya-s256
job-harness-local info --runtime mediapipe-1.1.0-macos-arm64
```

`info` shows the license, size, platform needs and an approval token. Review it, then:

```sh
job-harness-local download --model laya-s256 --approve TOKEN_FROM_MODEL_INFO
job-harness-local download --runtime mediapipe-1.1.0-macos-arm64 --approve TOKEN_FROM_RUNTIME_INFO
job-harness-local verify --model laya-s256
job-harness-local verify --runtime mediapipe-1.1.0-macos-arm64
job-harness-local serve --decision-model laya-s256
```

Then point a request at it:

```sh
jh context triage --input selected-thread.txt \
  --endpoint http://127.0.0.1:18081/v1 --model laya-s256 --revision gcs-1791231584156797
```

For search, do the same for `embeddinggemma2-text` and its `litert-lm-0.18.0-PLATFORM` runtime, and add `--embedding-model embeddinggemma2-text` to `serve`. `serve` loads only verified files and never downloads.

**Cache.** `~/.cache/job-harness/models` (or `$XDG_CACHE_HOME`; the app-data cache on Windows); override with `--cache /absolute/path`. Files are verified before use, and an interrupted download resumes. For an offline machine, copy the verified model and runtime folders across and run `verify` there. Copy only these public caches, never a workspace or credentials.

### Kev scorer

Kev needs a separately built Swift scorer (Swift 6.2+, tested with 6.4; Apple Silicon, macOS 26+). It is not in the standard provider archive.

```sh
swift build --package-path providers/local/kev-native --build-system native -c release
job-harness-local info --model kev-0.8b
job-harness-local info --runtime kev-metal-0.32.3-macos-arm64
job-harness-local download --model kev-0.8b --approve TOKEN_FROM_MODEL_INFO
job-harness-local download --runtime kev-metal-0.32.3-macos-arm64 --approve TOKEN_FROM_RUNTIME_INFO
job-harness-local serve --decision-model kev-0.8b \
  --kev-sidecar /absolute/path/to/providers/local/kev-native/.build/release/kev-native \
  --kev-metallib /absolute/model/cache/kev-metal-0.32.3-macos-arm64/0.32.3/mlx.metallib
```

`--build-system native` (a deprecated SwiftPM mode) avoids needing a separate Metal compiler. The scorer reads only the checked tensors from Kev's `head.pt`; it never runs pickle code or needs Torch.

## Safety limits

- The server listens only on `127.0.0.1`, checks the Host header and rejects browser origins. It offers `/v1/embeddings`, `/v1/decisions` and a fixed triage-only `/v1/chat/completions`: no free-form generation, streaming, tools or audio.
- Each model runs in a fresh worker process with no inherited API or cloud credentials, a time limit and core dumps off. A failed worker stays stopped until you restart it.
- **This is not a sandbox.** Native libraries still have your file and network access, and any local process can call the loopback port.
- Scores are rubric expectations and confidences are not accuracy guarantees.

## Measurements

Fictional inputs on a 64 GiB Apple Silicon Mac:

| Test | Result | Report |
|---|---:|---|
| Gemma, 32-passage batch | 1,277 ms | [native Gemma](../examples/models/native-gemma-2026-10-12.json) |
| Gemma, warm query | 41–46 ms | same; vectors match the SDK exactly |
| Laya, five questions, warm median | 352 ms | [native Laya](../examples/models/native-laya-2026-10-12.json) |
| Kev, five questions, warm median | 294 ms | [native Kev](../examples/models/native-kev-0.8b-2026-10-12.json) |
| Kev memory (Rust host / Swift scorer) | 182 MB / 1,893 MB | peak RSS |

Six test cases say nothing about general accuracy. Laya still gives some wrong labels and abstains on others. See [examples/models](../examples/models/README.md) for the fixtures.

## Checks

These need no SDKs, weights or network:

```sh
cargo test --locked --manifest-path providers/local/native/Cargo.toml
cargo clippy --locked --manifest-path providers/local/native/Cargo.toml --all-targets -- -D warnings
job-harness-local doctor
```

With verified models installed, `job-harness-local probe --model ID --endpoint URL --output report.json` and `encoding-check --cache DIR --output encoding.json` run real probes; add `--harness /absolute/path/to/job-harness` to include the core.
