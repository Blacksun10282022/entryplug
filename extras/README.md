# Optional tools

- [Semantic retrieval](semantic/README.md) provides the local Python worker for vector indexing and
  semantic queries. Configure trusted absolute paths outside the content project. The Rust binary
  launches the worker on demand. Default keyword search runs without Python or model weights.
- [Benchmarks](bench/README.md) measure command and hook latency in disposable examples.
  Run these scripts separately.

Keep local credentials, machine paths and model weights out of Git. The repository hygiene checks
live in `tests/ratchets_and_noleak.rs`. The worker has its own tests in `semantic/test_encoder.py`.
