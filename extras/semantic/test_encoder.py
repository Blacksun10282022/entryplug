"""Offline unit tests for extras/semantic/encoder.py using synthetic fakes."""

from __future__ import annotations

from dataclasses import dataclass
import io
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile
from typing import Any, Optional, Sequence
import unittest

# Allow running via `python -m unittest discover -s extras/semantic` or directly.
_THIS_DIR = Path(__file__).resolve().parent
if str(_THIS_DIR) not in sys.path:
    sys.path.insert(0, str(_THIS_DIR))

import encoder as enc  # noqa: E402

try:
    import numpy as np  # type: ignore[import-not-found]

    HAS_NUMPY = True
except Exception:
    np = None
    HAS_NUMPY = False


@dataclass
class FakeEncoding:
    ids: list[int]


class FakeTokenizer:
    """Deterministic whitespace tokenizer mimicking XLM-R or BERT special tokens."""

    def __init__(
        self,
        *,
        bos_ids: Sequence[int] = (0,),
        eos_ids: Sequence[int] = (2,),
        pad_id: int = 1,
        pad_token: str = "<pad>",
        truncation_max: Optional[int] = 512,
    ) -> None:
        self._bos = list(bos_ids)
        self._eos = list(eos_ids)
        self._pad_id = pad_id
        self._pad_token = pad_token
        self.padding: Optional[dict[str, Any]] = {"pad_id": pad_id, "direction": "Right"}
        self.truncation: Optional[dict[str, Any]] = (
            {"max_length": truncation_max} if truncation_max is not None else None
        )
        self._vocab: dict[str, int] = {pad_token: pad_id}
        self._next_id = 10
        self.fail_on_substring: Optional[str] = None

    def no_truncation(self) -> None:
        self.truncation = None

    def no_padding(self) -> None:
        self.padding = None

    def token_to_id(self, token: str) -> Optional[int]:
        return self._vocab.get(token)

    def _id_for(self, piece: str) -> int:
        if piece not in self._vocab:
            self._vocab[piece] = self._next_id
            self._next_id += 1
        return self._vocab[piece]

    def encode(self, text: str, add_special_tokens: bool = True) -> FakeEncoding:
        if self.fail_on_substring and self.fail_on_substring in text:
            raise RuntimeError(f"synthetic failure with {text}")
        ids = [self._id_for(part) for part in text.split()]
        if self.truncation is not None:
            cap = int(self.truncation["max_length"])
            if add_special_tokens:
                ids = ids[: max(0, cap - len(self._bos) - len(self._eos))]
            else:
                ids = ids[:cap]
        if add_special_tokens:
            ids = self._bos + ids + self._eos
        return FakeEncoding(ids=ids)


@dataclass
class FakeNodeArg:
    name: str
    shape: Sequence[Any]
    type: str = "tensor(int64)"


class FakeSessionOptions:
    def __init__(self) -> None:
        self.intra_op_num_threads = 0
        self.inter_op_num_threads = 0
        self.execution_mode: Any = None
        self.graph_optimization_level: Any = None
        self.log_severity_level = 0


class FakeExecutionMode:
    ORT_SEQUENTIAL = "ORT_SEQUENTIAL"


class FakeGraphOptLevel:
    ORT_ENABLE_ALL = "ORT_ENABLE_ALL"


class FakeOrtModule:
    """Fake onnxruntime module for testing provider selection and thread caps."""

    ExecutionMode = FakeExecutionMode
    GraphOptimizationLevel = FakeGraphOptLevel

    def __init__(
        self,
        *,
        available_providers: Sequence[str],
        active_providers_on_cuda: Optional[Sequence[str]] = None,
        fail_cuda_init: bool = False,
        fail_cpu_init: bool = False,
    ) -> None:
        self._available = list(available_providers)
        self._active_on_cuda = (
            list(active_providers_on_cuda)
            if active_providers_on_cuda is not None
            else list(available_providers)
        )
        self._fail_cuda_init = fail_cuda_init
        self._fail_cpu_init = fail_cpu_init
        self.calls: list[dict[str, Any]] = []
        self.log_level: Optional[int] = None

    def set_default_logger_severity_level(self, level: int) -> None:
        self.log_level = level

    def SessionOptions(self) -> FakeSessionOptions:  # noqa: N802
        return FakeSessionOptions()

    def get_available_providers(self) -> list[str]:
        return list(self._available)

    def InferenceSession(  # noqa: N802
        self, model_path: str, sess_options: Any = None, providers: Sequence[str] = ()
    ) -> Any:
        prov_list = list(providers)
        self.calls.append(
            {
                "model_path": model_path,
                "sess_options": sess_options,
                "providers": prov_list,
            }
        )
        if enc.CUDA_PROVIDER in prov_list:
            if self._fail_cuda_init:
                raise RuntimeError("CUDA provider init failed")
            active = list(self._active_on_cuda)
        else:
            if self._fail_cpu_init:
                raise RuntimeError("CPU provider init failed")
            active = [enc.CPU_PROVIDER]

        class _Sess:
            def get_providers(self) -> list[str]:
                return active

        return _Sess()


class FakeInferenceSession:
    """Deterministic fake ONNX session emitting 3D hidden states or 2D dense vectors."""

    def __init__(
        self,
        *,
        inputs: Sequence[FakeNodeArg],
        outputs: Sequence[FakeNodeArg],
        dim: int = 4,
        mode: str = "hidden_3d",
        inject_nan_in_padding: bool = False,
        inject_nan_in_output: bool = False,
    ) -> None:
        self._inputs = list(inputs)
        self._outputs = list(outputs)
        self._dim = dim
        self._mode = mode
        self._inject_nan_in_padding = inject_nan_in_padding
        self._inject_nan_in_output = inject_nan_in_output
        self.run_calls: list[dict[str, Any]] = []

    def get_inputs(self) -> list[FakeNodeArg]:
        return list(self._inputs)

    def get_outputs(self) -> list[FakeNodeArg]:
        return list(self._outputs)

    def run(self, output_names: Sequence[str], feeds: dict[str, Any]) -> list[Any]:
        input_ids = feeds["input_ids"]
        attention_mask = feeds["attention_mask"]
        self.run_calls.append(
            {
                "output_names": list(output_names),
                "shape": tuple(input_ids.shape),
                "input_ids": input_ids.copy(),
                "attention_mask": attention_mask.copy(),
                "feed_names": sorted(feeds.keys()),
                "dtypes": {k: str(v.dtype) for k, v in feeds.items()},
            }
        )
        batch, seq_len = input_ids.shape
        hidden = np.zeros((batch, seq_len, self._dim), dtype=np.float32)
        for b in range(batch):
            for s in range(seq_len):
                tid = int(input_ids[b, s])
                # Deterministic token-dependent vector across dimensions.
                hidden[b, s, tid % self._dim] = float((tid % 13) + 1)
                hidden[b, s, (tid + 1) % self._dim] = 0.5
                if self._inject_nan_in_padding and int(attention_mask[b, s]) == 0:
                    hidden[b, s, :] = np.nan

        if self._mode == "dense_2d":
            mask_f = (attention_mask != 0).astype(np.float32)[:, :, np.newaxis]
            masked = np.where(mask_f > 0, hidden, 0.0)
            denom = np.maximum(np.sum(mask_f, axis=1), 1.0)
            dense = np.sum(masked, axis=1) / denom
            norms = np.linalg.norm(dense, axis=-1, keepdims=True)
            dense = dense / np.where(norms > 0, norms, 1.0)
            if self._inject_nan_in_output:
                dense[0, 0] = np.nan
            return [dense.astype(np.float32)]

        if self._inject_nan_in_output:
            hidden[0, 0, 0] = np.nan
        return [hidden]


class ProtocolAndCliTests(unittest.TestCase):
    def test_parse_args_defaults_and_bounds(self) -> None:
        cfg = enc.parse_args(["--tokenizer", "tok.json", "--model", "model.onnx"])
        self.assertEqual(cfg.device, "auto")
        self.assertEqual(cfg.batch_size, 16)
        self.assertEqual(cfg.prefix, "e5")
        self.assertIsNone(cfg.max_length)
        self.assertIsNone(cfg.window_overlap)
        self.assertIsNone(cfg.threads)

        cfg2 = enc.parse_args(
            [
                "--tokenizer",
                "tok.json",
                "--model",
                "model.onnx",
                "--device",
                "cpu",
                "--batch-size",
                "8",
                "--prefix",
                "none",
                "--max-length",
                "256",
                "--window-overlap",
                "32",
                "--threads",
                "2",
            ]
        )
        self.assertEqual(cfg2.device, "cpu")
        self.assertEqual(cfg2.batch_size, 8)
        self.assertEqual(cfg2.prefix, "none")
        self.assertEqual(cfg2.max_length, 256)
        self.assertEqual(cfg2.window_overlap, 32)
        self.assertEqual(cfg2.threads, 2)

        with self.assertRaises(SystemExit):
            enc.parse_args(
                ["--tokenizer", "t.json", "--model", "m.onnx", "--batch-size", "0"]
            )
        with self.assertRaises(SystemExit):
            enc.parse_args(
                ["--tokenizer", "t.json", "--model", "m.onnx", "--batch-size", "999"]
            )

    def test_validate_local_file_rejects_uris_and_missing(self) -> None:
        with self.assertRaises(enc.StartupError) as ctx:
            enc.validate_local_file("https://example.invalid/model.onnx", "model_not_found")
        self.assertEqual(ctx.exception.error_class, "model_not_found")

        with self.assertRaises(enc.StartupError) as ctx2:
            enc.validate_local_file("hf://org/model", "tokenizer_not_found")
        self.assertEqual(ctx2.exception.error_class, "tokenizer_not_found")

        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "tokenizer.json"
            with self.assertRaises(enc.StartupError):
                enc.validate_local_file(str(p), "tokenizer_not_found")
            p.write_text("{}", encoding="utf-8")
            self.assertEqual(enc.validate_local_file(str(p), "tokenizer_not_found"), p)

    def test_resolve_cpu_threads_is_capped(self) -> None:
        default_t = enc.resolve_cpu_threads(None)
        self.assertGreaterEqual(default_t, 1)
        self.assertLessEqual(default_t, enc.DEFAULT_CPU_THREAD_CAP)
        high_t = enc.resolve_cpu_threads(999)
        self.assertLessEqual(high_t, enc.MAX_CPU_THREAD_CAP)
        with self.assertRaises(enc.StartupError):
            enc.resolve_cpu_threads(0)

    def test_parse_request_validation_and_error_classes(self) -> None:
        limits = enc.InputLimits(
            max_line_bytes=512, max_texts=2, max_text_chars=10, max_total_chars=15
        )
        texts, kind = enc.parse_request_line(
            b'{"texts":["alpha","beta"],"kind":"query"}\n', limits
        )
        self.assertEqual(texts, ["alpha", "beta"])
        self.assertEqual(kind, "query")

        cases = [
            (b"\xff\xfe\n", enc.ERR_INVALID_UTF8),
            (b'{"texts":["\\ud800"],"kind":"query"}\n', enc.ERR_INVALID_UTF8),
            (b"{not-json}\n", enc.ERR_INVALID_JSON),
            (b"\n", enc.ERR_INVALID_JSON),
            (b'{"texts":["a"],"kind":"query","x":NaN}\n', enc.ERR_INVALID_JSON),
            (b'["list"]\n', enc.ERR_INVALID_REQUEST),
            (b'{"texts":["a"],"kind":"other"}\n', enc.ERR_INVALID_KIND),
            (b'{"texts":["a"]}\n', enc.ERR_INVALID_KIND),
            (b'{"texts":"not-a-list","kind":"query"}\n', enc.ERR_INVALID_TEXTS),
            (b'{"texts":[123],"kind":"passage"}\n', enc.ERR_INVALID_TEXTS),
            (b'{"texts":["a","b","c"],"kind":"query"}\n', enc.ERR_BATCH_TOO_LARGE),
            (b'{"texts":["01234567890"],"kind":"query"}\n', enc.ERR_INPUT_TOO_LARGE),
            (b'{"texts":["12345678","12345678"],"kind":"query"}\n', enc.ERR_INPUT_TOO_LARGE),
        ]
        for raw, expected_err in cases:
            with self.assertRaises(enc.ProtocolError) as ctx:
                enc.parse_request_line(raw, limits)
            self.assertEqual(ctx.exception.error_class, expected_err)

    def test_serve_stdio_compact_lines_oversized_recovery_and_no_input_leak(self) -> None:
        sentinel = "PRIVATE_SENTINEL_VALUE_42"

        class _StubEncoder:
            device = "cpu"

            def encode(self, texts: list[str], kind: str) -> list[list[float]]:
                if any("BOOM" in t for t in texts):
                    raise RuntimeError(f"internal detail {sentinel}")
                return [[1.0, 0.0] if kind == "query" else [0.0, 1.0] for _ in texts]

        limits = enc.InputLimits(max_line_bytes=120, max_texts=4)
        oversized = (
            b'{"texts":["' + (b"x" * 200) + sentinel.encode("utf-8") + b'"],"kind":"query"}\n'
        )
        lines = b"".join(
            [
                b'{"texts":["hello"],"kind":"query"}\n',
                oversized,
                f'{{"texts":["{sentinel}"],"kind":"wrong"}}\n'.encode("utf-8"),
                f'{{"texts":["BOOM {sentinel}"],"kind":"passage"}}\n'.encode("utf-8"),
                b'{"texts":[],"kind":"passage"}\n',
                b'{"texts":["ok"],"kind":"passage"}\n',
            ]
        )
        stdin_buf = io.BytesIO(lines)
        stdout_buf = io.BytesIO()
        rc = enc.serve_stdio(_StubEncoder(), stdin_buf, stdout_buf, limits=limits)
        self.assertEqual(rc, 0)

        raw_out = stdout_buf.getvalue()
        self.assertNotIn(b"\r", raw_out)
        self.assertNotIn(sentinel.encode("utf-8"), raw_out)

        out_lines = raw_out.decode("utf-8").splitlines()
        self.assertEqual(len(out_lines), 6)
        for line in out_lines:
            # Compact JSON has no whitespace outside string values.
            self.assertNotIn(" ", line)

        parsed = [json.loads(line) for line in out_lines]
        self.assertEqual(parsed[0], {"vectors": [[1.0, 0.0]], "device": "cpu"})
        self.assertEqual(parsed[1], {"error": enc.ERR_INPUT_TOO_LARGE})
        self.assertEqual(parsed[2], {"error": enc.ERR_INVALID_KIND})
        self.assertEqual(parsed[3], {"error": enc.ERR_INTERNAL_ERROR})
        self.assertEqual(parsed[4], {"vectors": [], "device": "cpu"})
        self.assertEqual(parsed[5], {"vectors": [[0.0, 1.0]], "device": "cpu"})


class SingleFileAndProtocolTests(unittest.TestCase):
    def test_require_inline_tensors_in_graphs_attributes_and_functions(self) -> None:
        def integer(value: int) -> bytes:
            return bytes([value]) if value < 128 else bytes([128 | value & 127]) + integer(value >> 7)

        def field(number: int, content: bytes) -> bytes:
            return integer(number * 8 + 2) + integer(len(content)) + content

        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "graph.onnx"
            # TensorProto.raw_data is opaque. Even a byte pattern that looks like
            # an external pointer in a real weight buffer must not trigger a rejection.
            external = field(13, field(1, b"location") + field(2, b"weights.bin"))
            inline = field(9, external * 10) + b"\x70\x00"
            path.write_bytes(field(7, field(5, inline)))
            enc.require_single_file_model(path)
            for tensor in (external, b"\x70\x01"):
                node = field(5, field(5, tensor))
                for model in (
                    field(7, field(5, tensor)),
                    field(7, field(15, field(1, tensor))),
                    field(7, field(1, node)),
                    field(7, field(1, field(5, field(6, field(5, tensor))))),
                    field(7, b"") + field(25, field(7, node)),
                    field(7, b"") + field(20, field(1, field(5, tensor))),
                ):
                    path.write_bytes(model)
                    with self.assertRaises(enc.StartupError) as caught:
                        enc.require_single_file_model(path)
                    self.assertEqual(caught.exception.error_class, "external_weights_unsupported")
            for malformed in (b"", b"\x80" * 32, b"\x3a\x01\x7a", b"\x3a\x04\x00", field(1, b"")):
                path.write_bytes(malformed)
                with self.assertRaises(enc.StartupError):
                    enc.require_single_file_model(path)

    def test_external_weights_rejected_before_dependencies_load(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "graph.onnx"
            path.write_bytes(b"\x3a\x04\x2a\x02\x70\x01")
            result = subprocess.run(
                [sys.executable, "-I", "-B", "-S", str(_THIS_DIR / "encoder.py"),
                 "--tokenizer", str(path), "--model", str(path)],
                capture_output=True, timeout=10, check=False,
            )
            self.assertEqual(result.returncode, 1)
            self.assertEqual(result.stdout, b"")
            self.assertIn(b"startup_error: external_weights_unsupported", result.stderr)

    def test_only_protocol_json_reaches_the_pipe_despite_native_output(self) -> None:
        # A subprocess keeps descriptor replacement out of the test runner.
        script = """
import encoder, os, sys
class Worker:
    device = 'cpu'
    def __init__(self, cfg):
        print('python chatter')
        os.write(1, b'native chatter')
        if os.name == 'nt':
            import ctypes
            win = ctypes.windll.kernel32
            win.GetStdHandle.restype = ctypes.c_void_p
            stream = ctypes.c_void_p(win.GetStdHandle(-11))
            written = ctypes.c_ulong()
            assert win.WriteFile(stream, b'win32 chatter', 13, ctypes.byref(written), None)
    def encode(self, texts, kind):
        return [[1.0] for _ in texts]
encoder.OnnxTextEncoder.from_config = Worker
sys.exit(encoder.main(['--tokenizer','synthetic','--model','synthetic']))
"""
        run = subprocess.run(
            [sys.executable, "-B", "-S", "-c", script], cwd=_THIS_DIR,
            input=b'{"texts":[],"kind":"passage"}\n{"texts":["sample"],"kind":"query"}\n',
            capture_output=True, timeout=10, check=True,
        )
        self.assertIn(b"python chatter", run.stderr)
        self.assertIn(b"native chatter", run.stderr)
        if sys.platform == "win32":
            self.assertIn(b"win32 chatter", run.stderr)
        lines = [json.loads(line) for line in run.stdout.splitlines()]
        self.assertEqual(lines, [{"device":"cpu","vectors":[]}, {"device":"cpu","vectors":[[1.0]]}])


class DeviceAndOutputSelectionTests(unittest.TestCase):
    def test_auto_prefers_cuda_and_caps_cpu_threads(self) -> None:
        fake_ort = FakeOrtModule(
            available_providers=[enc.CUDA_PROVIDER, enc.CPU_PROVIDER],
            active_providers_on_cuda=[enc.CUDA_PROVIDER, enc.CPU_PROVIDER],
        )
        _, device = enc.create_onnx_session(
            Path("model.onnx"), "auto", cpu_threads=3, ort_module=fake_ort
        )
        self.assertEqual(device, "cuda")
        self.assertEqual(len(fake_ort.calls), 1)
        self.assertEqual(fake_ort.calls[0]["sess_options"].intra_op_num_threads, 3)
        self.assertEqual(fake_ort.calls[0]["sess_options"].inter_op_num_threads, 1)
        self.assertEqual(fake_ort.log_level, 3)

    def test_auto_falls_back_to_cpu_when_cuda_missing_or_failing(self) -> None:
        ort_no_cuda = FakeOrtModule(available_providers=[enc.CPU_PROVIDER])
        _, dev1 = enc.create_onnx_session(
            Path("model.onnx"), "auto", cpu_threads=2, ort_module=ort_no_cuda
        )
        self.assertEqual(dev1, "cpu")
        self.assertEqual(ort_no_cuda.calls[0]["providers"], [enc.CPU_PROVIDER])

        ort_cuda_raises = FakeOrtModule(
            available_providers=[enc.CUDA_PROVIDER, enc.CPU_PROVIDER],
            fail_cuda_init=True,
        )
        _, dev2 = enc.create_onnx_session(
            Path("model.onnx"), "auto", cpu_threads=2, ort_module=ort_cuda_raises
        )
        self.assertEqual(dev2, "cpu")
        self.assertEqual(len(ort_cuda_raises.calls), 2)
        self.assertEqual(ort_cuda_raises.calls[1]["providers"], [enc.CPU_PROVIDER])

        ort_cuda_silent_drop = FakeOrtModule(
            available_providers=[enc.CUDA_PROVIDER, enc.CPU_PROVIDER],
            active_providers_on_cuda=[enc.CPU_PROVIDER],
        )
        _, dev3 = enc.create_onnx_session(
            Path("model.onnx"), "auto", cpu_threads=2, ort_module=ort_cuda_silent_drop
        )
        self.assertEqual(dev3, "cpu")

    def test_explicit_cuda_and_cpu_modes(self) -> None:
        ort_no_cuda = FakeOrtModule(available_providers=[enc.CPU_PROVIDER])
        with self.assertRaises(enc.StartupError) as ctx:
            enc.create_onnx_session(
                Path("model.onnx"), "cuda", cpu_threads=2, ort_module=ort_no_cuda
            )
        self.assertEqual(ctx.exception.error_class, "cuda_unavailable")

        ort_cuda_dropped = FakeOrtModule(
            available_providers=[enc.CUDA_PROVIDER, enc.CPU_PROVIDER],
            active_providers_on_cuda=[enc.CPU_PROVIDER],
        )
        with self.assertRaises(enc.StartupError) as ctx2:
            enc.create_onnx_session(
                Path("model.onnx"), "cuda", cpu_threads=2, ort_module=ort_cuda_dropped
            )
        self.assertEqual(ctx2.exception.error_class, "cuda_unavailable")

        ort_both = FakeOrtModule(available_providers=[enc.CUDA_PROVIDER, enc.CPU_PROVIDER])
        _, dev = enc.create_onnx_session(
            Path("model.onnx"), "cpu", cpu_threads=4, ort_module=ort_both
        )
        self.assertEqual(dev, "cpu")
        self.assertEqual(ort_both.calls[0]["providers"], [enc.CPU_PROVIDER])

    def test_select_output_spec_for_e5_and_bgem3(self) -> None:
        bgem3_multi = [
            FakeNodeArg("dense_vecs", ["batch", 1024]),
            FakeNodeArg("sparse_weights", ["batch", "seq", 1]),
            FakeNodeArg("colbert_vecs", ["batch", "seq", 1024]),
        ]
        spec = enc.select_output_spec(bgem3_multi, "none")
        self.assertEqual(spec, enc.OutputSpec(name="dense_vecs", expects_pooled=True))

        bgem3_hidden_only = [FakeNodeArg("last_hidden_state", ["batch", "seq", 1024])]
        # Prefix-free hidden-only exports need model-specific pooling.
        with self.assertRaises(enc.StartupError):
            enc.select_output_spec(bgem3_hidden_only, "none")

        e5_with_pooler = [
            FakeNodeArg("last_hidden_state", ["batch", "seq", 384]),
            FakeNodeArg("pooler_output", ["batch", 384]),
        ]
        self.assertEqual(
            enc.select_output_spec(e5_with_pooler, "e5"),
            enc.OutputSpec(name="last_hidden_state", expects_pooled=False),
        )
        with self.assertRaises(enc.StartupError):
            enc.select_output_spec(e5_with_pooler, "none")
        for name in ("pooler_output", "sparse_weights", "logits", "unknown"):
            with self.assertRaises(enc.StartupError):
                enc.select_output_spec([FakeNodeArg(name, ["batch", 64])], "none")

        both_hidden_and_dense = [
            FakeNodeArg("last_hidden_state", ["batch", "seq", 1024]),
            FakeNodeArg("dense_vecs", ["batch", 1024]),
        ]
        self.assertEqual(
            enc.select_output_spec(both_hidden_and_dense, "none"),
            enc.OutputSpec(name="dense_vecs", expects_pooled=True),
        )
        self.assertEqual(
            enc.select_output_spec(both_hidden_and_dense, "e5"),
            enc.OutputSpec(name="last_hidden_state", expects_pooled=False),
        )


class WindowingAndSpecialTokenTests(unittest.TestCase):
    def test_detect_special_tokens_bert_xlmr_and_bare(self) -> None:
        tok_xlmr = FakeTokenizer(bos_ids=[0], eos_ids=[2], pad_id=1)
        self.assertEqual(enc.detect_special_tokens(tok_xlmr), ([0], [2]))

        tok_bert = FakeTokenizer(bos_ids=[101], eos_ids=[102], pad_id=0, pad_token="[PAD]")
        self.assertEqual(enc.detect_special_tokens(tok_bert), ([101], [102]))

        tok_bare = FakeTokenizer(bos_ids=[], eos_ids=[], pad_id=0)
        self.assertEqual(enc.detect_special_tokens(tok_bare), ([], []))

    def test_sliding_windows_never_truncate_and_preserve_e5_prefix(self) -> None:
        prefix = [50, 51]
        body = list(range(100, 120))  # 20 body tokens
        content = prefix + body

        windows = enc.build_windows_for_text(
            text_index=0,
            content_ids=content,
            prefix_ids=prefix,
            bos_ids=[0],
            eos_ids=[2],
            pad_id=1,
            max_length=10,  # content_budget=8, body_cap=6
            window_overlap=2,  # step=4
        )
        self.assertGreater(len(windows), 1)
        seen_body: set[int] = set()
        prev_body: Optional[list[int]] = None
        for win in windows:
            self.assertLessEqual(len(win.ids), 10)
            self.assertEqual(win.ids[0], 0)
            self.assertEqual(win.ids[-1], 2)
            self.assertEqual(win.ids[1:3], prefix)
            cur_body = win.ids[3:-1]
            seen_body.update(cur_body)
            if prev_body is not None:
                self.assertEqual(prev_body[-2:], cur_body[:2])
            prev_body = cur_body
        self.assertEqual(seen_body, set(body))

    def test_sliding_windows_enforce_max_windows_bound(self) -> None:
        with self.assertRaises(enc.ProtocolError) as ctx:
            enc.build_windows_for_text(
                text_index=0,
                content_ids=list(range(100, 200)),
                prefix_ids=[],
                bos_ids=[0],
                eos_ids=[2],
                pad_id=1,
                max_length=10,
                window_overlap=2,
                max_windows=3,
            )
        self.assertEqual(ctx.exception.error_class, enc.ERR_INPUT_TOO_LARGE)

    def test_empty_input_without_special_tokens_uses_zero_mask(self) -> None:
        windows = enc.build_windows_for_text(
            text_index=0,
            content_ids=[],
            prefix_ids=[],
            bos_ids=[],
            eos_ids=[],
            pad_id=1,
            max_length=8,
            window_overlap=2,
        )
        self.assertEqual(len(windows), 1)
        self.assertEqual(windows[0].ids, [1])
        self.assertEqual(windows[0].mask, [0])
        self.assertEqual(windows[0].active_count, 0)


@unittest.skipUnless(HAS_NUMPY, "numpy not installed in test environment")
class NumericalAndEncoderTests(unittest.TestCase):
    def test_right_padding_and_masked_mean_ignore_pad_and_nan(self) -> None:
        w1 = enc.TokenWindow(text_index=0, ids=[0, 10, 2], mask=[1, 1, 1], active_count=3)
        w2 = enc.TokenWindow(
            text_index=1, ids=[0, 10, 11, 12, 2], mask=[1, 1, 1, 1, 1], active_count=5
        )
        ids, mask = enc.pad_window_batch([w1, w2], pad_id=1, fixed_seq_len=None, np_mod=np)
        self.assertEqual(ids.tolist(), [[0, 10, 2, 1, 1], [0, 10, 11, 12, 2]])
        self.assertEqual(mask.tolist(), [[1, 1, 1, 0, 0], [1, 1, 1, 1, 1]])

        hidden = np.array(
            [
                [[3.0, 0.0], [3.0, 6.0], [0.0, 6.0], [np.nan, 999.0], [np.inf, -999.0]],
                [[2.0, 0.0], [2.0, 0.0], [2.0, 0.0], [2.0, 0.0], [2.0, 10.0]],
            ],
            dtype=np.float32,
        )
        pooled = enc.masked_mean_pool(hidden, mask, np)
        self.assertAlmostEqual(float(pooled[0, 0]), 2.0, places=10)
        self.assertAlmostEqual(float(pooled[0, 1]), 4.0, places=10)
        self.assertAlmostEqual(float(pooled[1, 0]), 2.0, places=10)
        self.assertAlmostEqual(float(pooled[1, 1]), 2.0, places=10)

        normed = enc.l2_normalize(pooled, np)
        for row in normed:
            self.assertAlmostEqual(float(np.linalg.norm(row)), 1.0, places=12)

        zero_normed = enc.l2_normalize(np.zeros((1, 3), dtype=np.float64), np)
        self.assertEqual(zero_normed.tolist(), [[0.0, 0.0, 0.0]])

    def test_e5_encoder_prefix_sliding_windows_and_batch_bound(self) -> None:
        tok = FakeTokenizer(bos_ids=[0], eos_ids=[2], pad_id=1, truncation_max=8)
        tok.no_truncation()
        tok.no_padding()
        sess = FakeInferenceSession(
            inputs=[
                FakeNodeArg("input_ids", ["batch", "seq"], "tensor(int64)"),
                FakeNodeArg("attention_mask", ["batch", "seq"], "tensor(int64)"),
                FakeNodeArg("token_type_ids", ["batch", "seq"], "tensor(int32)"),
            ],
            outputs=[
                FakeNodeArg("last_hidden_state", ["batch", "seq", 4]),
                FakeNodeArg("pooler_output", ["batch", 4]),
            ],
            dim=4,
            mode="hidden_3d",
            inject_nan_in_padding=True,
        )
        model = enc.OnnxTextEncoder(
            tokenizer=tok,
            session=sess,
            device="cpu",
            prefix="e5",
            batch_size=2,
            max_length=8,
            window_overlap=2,
            pad_id=1,
            bos_ids=[0],
            eos_ids=[2],
            output_spec=enc.select_output_spec(sess.get_outputs(), "e5"),
            np_mod=np,
        )

        # Prefix must affect query vs passage embeddings under --prefix e5.
        q_vec = model.encode(["synthetic topic"], "query")[0]
        p_vec = model.encode(["synthetic topic"], "passage")[0]
        self.assertNotEqual(q_vec, p_vec)
        self.assertAlmostEqual(math.sqrt(sum(v * v for v in q_vec)), 1.0, places=10)

        # Changing tail tokens far past max_length=8 MUST change the pooled vector.
        shared_head = " ".join(f"tok{i}" for i in range(18))
        long_a = f"{shared_head} tailalpha tailalpha tailalpha"
        long_b = f"{shared_head} tailbeta tailgamma taildelta"
        sess.run_calls.clear()
        vecs = model.encode([long_a, "short", long_b], "passage")
        self.assertEqual(len(vecs), 3)
        self.assertNotEqual(vecs[0], vecs[2])
        for v in vecs:
            self.assertAlmostEqual(math.sqrt(sum(x * x for x in v)), 1.0, places=10)

        # Every ONNX call must respect batch_size=2 and pass token_type_ids as int32.
        self.assertGreater(len(sess.run_calls), 2)
        for call in sess.run_calls:
            self.assertEqual(call["output_names"], ["last_hidden_state"])
            self.assertLessEqual(call["shape"][0], 2)
            self.assertIn("token_type_ids", call["feed_names"])
            self.assertEqual(call["dtypes"]["token_type_ids"], "int32")

    def test_bgem3_dense_output_when_prefix_none(self) -> None:
        tok = FakeTokenizer(bos_ids=[0], eos_ids=[2], pad_id=1)
        tok.no_truncation()
        tok.no_padding()
        sess = FakeInferenceSession(
            inputs=[
                FakeNodeArg("input_ids", ["batch", "seq"]),
                FakeNodeArg("attention_mask", ["batch", "seq"]),
            ],
            outputs=[
                FakeNodeArg("dense_vecs", ["batch", 6]),
                FakeNodeArg("sparse_weights", ["batch", "seq", 1]),
                FakeNodeArg("colbert_vecs", ["batch", "seq", 6]),
            ],
            dim=6,
            mode="dense_2d",
        )
        output_spec = enc.select_output_spec(sess.get_outputs(), "none")
        self.assertEqual(output_spec.name, "dense_vecs")
        self.assertTrue(output_spec.expects_pooled)

        model = enc.OnnxTextEncoder(
            tokenizer=tok,
            session=sess,
            device="cuda",
            prefix="none",
            batch_size=4,
            max_length=8,
            window_overlap=2,
            pad_id=1,
            bos_ids=[0],
            eos_ids=[2],
            output_spec=output_spec,
            np_mod=np,
        )

        # With --prefix none, query and passage on identical text yield identical vectors.
        v_q = model.encode(["synthetic document text"], "query")[0]
        v_p = model.encode(["synthetic document text"], "passage")[0]
        self.assertEqual(v_q, v_p)
        self.assertEqual(len(v_q), 6)
        self.assertAlmostEqual(math.sqrt(sum(x * x for x in v_q)), 1.0, places=10)

        # Long text still spans multiple windows and pools dense outputs into a unit vector.
        long_text = " ".join(f"word{i}" for i in range(20))
        sess.run_calls.clear()
        v_long = model.encode([long_text], "passage")[0]
        self.assertAlmostEqual(math.sqrt(sum(x * x for x in v_long)), 1.0, places=10)
        for call in sess.run_calls:
            self.assertEqual(call["output_names"], ["dense_vecs"])

        # End-to-end stdio response reports active device "cuda".
        in_buf = io.BytesIO(b'{"texts":["synthetic"],"kind":"query"}\n')
        out_buf = io.BytesIO()
        enc.serve_stdio(model, in_buf, out_buf)
        resp = json.loads(out_buf.getvalue().decode("utf-8"))
        self.assertEqual(resp["device"], "cuda")
        self.assertEqual(len(resp["vectors"]), 1)
        self.assertEqual(len(resp["vectors"][0]), 6)

    def test_static_seq_len_and_nonfinite_inference_error(self) -> None:
        tok = FakeTokenizer(bos_ids=[0], eos_ids=[2], pad_id=1)
        tok.no_truncation()
        tok.no_padding()
        sess_static = FakeInferenceSession(
            inputs=[
                FakeNodeArg("input_ids", ["batch", 12]),
                FakeNodeArg("attention_mask", ["batch", 12]),
            ],
            outputs=[FakeNodeArg("last_hidden_state", ["batch", 12, 4])],
            dim=4,
            mode="hidden_3d",
        )
        static_batch, static_seq = enc.detect_static_dims(sess_static.get_inputs())
        self.assertIsNone(static_batch)
        self.assertEqual(static_seq, 12)

        model = enc.OnnxTextEncoder(
            tokenizer=tok,
            session=sess_static,
            device="cpu",
            prefix="e5",
            batch_size=4,
            max_length=12,
            window_overlap=2,
            pad_id=1,
            bos_ids=[0],
            eos_ids=[2],
            output_spec=enc.select_output_spec(sess_static.get_outputs(), "e5"),
            static_seq_len=static_seq,
            np_mod=np,
        )
        model.encode(["short"], "query")
        self.assertEqual(sess_static.run_calls[0]["shape"], (1, 12))

        sess_nan = FakeInferenceSession(
            inputs=[
                FakeNodeArg("input_ids", ["batch", "seq"]),
                FakeNodeArg("attention_mask", ["batch", "seq"]),
            ],
            outputs=[FakeNodeArg("dense_vecs", ["batch", 4])],
            dim=4,
            mode="dense_2d",
            inject_nan_in_output=True,
        )
        bad_model = enc.OnnxTextEncoder(
            tokenizer=tok,
            session=sess_nan,
            device="cpu",
            prefix="none",
            batch_size=4,
            max_length=8,
            window_overlap=2,
            pad_id=1,
            bos_ids=[0],
            eos_ids=[2],
            output_spec=enc.select_output_spec(sess_nan.get_outputs(), "none"),
            np_mod=np,
        )
        with self.assertRaises(enc.ProtocolError) as ctx:
            bad_model.encode(["hello"], "query")
        self.assertEqual(ctx.exception.error_class, enc.ERR_INFERENCE_ERROR)


if __name__ == "__main__":
    unittest.main()
