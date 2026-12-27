# extras/semantic · Optional Offline ONNX Embedding Helper

External, optional embedding worker for Entry Plug v3. It runs as a separate Python subprocess invoked by the Rust adapter and keeps the Rust core (`plug` + SQLite FTS5) completely free of ML or Python runtime dependencies.

This helper performs **text-to-vector encoding only**. It contains no retrieval, ranking, or index storage code, and it operates strictly on local model files with no network access.

## Installation

Create an isolated Python 3.9+ environment and install the CPU runtime:

```sh
python -m venv .venv-semantic
pip install -r extras/semantic/requirements.txt
```

For CUDA acceleration, install `onnxruntime-gpu` in place of `onnxruntime` (never install both in the same environment):

```sh
pip install "numpy>=1.24,<3" "tokenizers>=0.15,<1" "onnxruntime-gpu>=1.17,<2"
```

For air-gapped machines, pre-download wheels on a staging machine (`pip download -r extras/semantic/requirements.txt -d ./wheels`) and install offline with `--no-index --find-links ./wheels`.

## Supported models and trust boundary

Use a **trusted single-file ONNX export smaller than 2 GiB**. Every tensor must be embedded in the graph. The worker checks tensor metadata before loading the runtime, including initializers, nested graphs, sparse tensors, functions and training graphs. It rejects external weight references without opening their targets. A file with a sibling weight shard is unsupported even when both files are local. This packaging check does not establish whether a model or Python program is trustworthy.

When using `plug`, keep Python, the worker, tokenizer and model in an administrator- or user-controlled directory outside the content project. Supply absolute local paths. Keep these files unchanged during a run. The vector cache fingerprint covers the worker, tokenizer, model bytes, prefix mode and schema. Restart a running MCP server and run `plug vectors build` after deliberately replacing any of them.

## CLI Usage

```sh
python extras/semantic/encoder.py \
  --tokenizer ./models/multilingual-e5-small/tokenizer.json \
  --model ./models/multilingual-e5-small/model.onnx \
  --device auto \
  --batch-size 16 \
  --prefix e5
```

The following prefix-free example requires a single-file export that already produces a two-dimensional dense sentence vector, such as a quantized BGE-M3 export with `dense_vecs`.

```sh
python extras/semantic/encoder.py \
  --tokenizer ./models/bge-m3/tokenizer.json \
  --model ./models/bge-m3/model.onnx \
  --device auto \
  --batch-size 16 \
  --prefix none
```

### Arguments

| Flag | Default | Description |
| --- | --- | --- |
| `--tokenizer PATH` | required | Local `tokenizer.json` file (URI schemes are rejected). |
| `--model PATH` | required | Local single-file ONNX graph with embedded weights, smaller than 2 GiB. |
| `--device auto\|cuda\|cpu` | `auto` | `auto` prefers `CUDAExecutionProvider` and falls back to `CPUExecutionProvider`; `cuda` requires CUDA; `cpu` forces CPU. |
| `--batch-size N` | `16` | Upper bound (`1..128`) on token windows per ONNX inference call. |
| `--prefix e5\|none` | `e5` | `e5` prepends `query: ` or `passage: `. The `none` mode passes raw text and requires a named 2D dense output. |
| `--max-length N` | auto (`<= 512`) | Maximum tokens per sliding window (`8..8192`, capped to static model input length if fixed). |
| `--window-overlap N` | `64` | Token overlap between consecutive sliding windows. |
| `--threads N` | `min(4, cpus)` | CPU thread cap (`1..16`) applied to ONNX Runtime and BLAS. |

## Persistent Stdio JSON Protocol

The MCP server starts one worker on demand and reuses it for consecutive semantic requests. After eight idle seconds with an explicit CUDA device, or 60 seconds in other modes, the existing I/O thread stops the worker and releases its RAM and GPU memory. The clock starts after each encoder response, so a long calculation can finish. Keyword searches leave that clock alone. The next semantic query pays the model loading cost again. Standalone CLI commands stop the worker on exit.

The worker reads UTF-8 JSON lines from `stdin` until EOF and writes **exactly one compact UTF-8 JSON line** (terminated by `\n`) to `stdout` for each input line. The worker reserves its output pipe before loading native libraries. Diagnostics from Python, file descriptor 1 and the Windows standard output handle go to standard error.

The Rust adapter starts with an empty passage request and waits up to 180 seconds for model loading and provider selection. An empty vector list indicates readiness. Each subsequent query has a 30-second deadline. Passage batches have a 120-second deadline.

### Request

```json
{"texts":["synthetic query example"],"kind":"query"}
```

```json
{"texts":["first synthetic passage","second synthetic passage"],"kind":"passage"}
```

### Success Response

```json
{"vectors":[[0.125,-0.25,...]],"device":"cpu"}
```

- `vectors`: one L2-normalized float vector per input text, in request order (`[]` for `"texts": []`).
- `device`: actual active provider, `"cpu"` or `"cuda"`.

### Error Response

```json
{"error":"invalid_kind"}
```

Errors always use a fixed class identifier and **never echo request inputs, exception messages, or paths**:

- `invalid_utf8` — input line or string contains invalid UTF-8 / lone surrogates.
- `invalid_json` — line is not valid JSON.
- `invalid_request` — top-level JSON value is not an object.
- `invalid_kind` — `kind` is missing or not `"query"` / `"passage"`.
- `invalid_texts` — `texts` is missing, not an array, or contains non-string elements.
- `batch_too_large` — `texts` exceeds the per-request count bound (`128`).
- `input_too_large` — line bytes (`4 MiB`), single text length (`131,072` chars), total request chars (`1,048,576`), or expanded sliding windows (`2,048`) exceed bounds.
- `tokenization_error` — local tokenizer raised an error.
- `inference_error` — ONNX Runtime failed or returned invalid/non-finite outputs.
- `internal_error` — unexpected internal error.

Startup failures (missing local files, missing dependencies, `--device cuda` without CUDA) write a fixed-class `startup_error: <class>` line to `stderr`, write nothing to `stdout`, and exit non-zero.

## Encoding Behavior

- **No silent truncation**: tokenizer built-in truncation and padding are explicitly disabled on load. Texts longer than the window token budget are split into overlapping sliding token windows so every token is encoded.
- **E5 prefixing**: under `--prefix e5`, `query: ` or `passage: ` is prepended; when a long text spans multiple windows, the role prefix tokens are preserved on every window.
- **E5 hidden states** use right padding in length-sorted batches bounded by `--batch-size`. The worker uses `attention_mask` to compute a float64 mean over active tokens. It prefers a named 3D hidden state for E5 and accepts named 2D sentence vectors when hidden states are absent.
- **Window pooling and L2 normalization**: all windows for a text are pooled in natural order (weighted by active token count) and L2-normalized to unit length.
- **Prefix-free exports** must provide a named 2D dense output, such as `dense_vecs` or `sentence_embedding`. The graph must implement any model-specific pooling, including CLS extraction. A hidden-only graph, classifier logits, sparse vectors and `pooler_output` are rejected. The worker also verifies the actual output rank before combining windows.

## Offline Unit Tests

The unit test suite uses synthetic fakes and requires no model files or network access:

```sh
python -m unittest discover -s extras/semantic
```
