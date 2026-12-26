#!/usr/bin/env python3
"""Optional offline ONNX text embedding worker for Entry Plug v3.

Runs as a persistent stdio process speaking line-delimited UTF-8 JSON:
  stdin:  {"texts":["..."],"kind":"query"|"passage"}
  stdout: {"vectors":[[float,...],...],"device":"cpu"|"cuda"}
      or: {"error":"<fixed-class>"}

Strict stdout purity: protocol JSON lines only, never diagnostics or logs.
Strict offline mode: local tokenizer.json and model.onnx files only.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import mmap
import os
from pathlib import Path
import sys
from typing import Any, BinaryIO, Optional, Sequence

# --- Bounds and defaults -----------------------------------------------------

DEFAULT_BATCH_SIZE = 16
MIN_BATCH_SIZE = 1
MAX_BATCH_SIZE = 128

DEFAULT_MAX_LENGTH = 512
MIN_MAX_LENGTH = 8
MAX_MAX_LENGTH = 8192

DEFAULT_WINDOW_OVERLAP = 64

DEFAULT_CPU_THREAD_CAP = 4
MAX_CPU_THREAD_CAP = 16

DEFAULT_MAX_LINE_BYTES = 4 * 1024 * 1024  # 4 MiB per request line
DEFAULT_MAX_TEXTS = 128
DEFAULT_MAX_TEXT_CHARS = 131_072
DEFAULT_MAX_TOTAL_CHARS = 1_048_576
DEFAULT_MAX_WINDOWS_PER_REQUEST = 2048

VALID_DEVICES = ("auto", "cuda", "cpu")
VALID_PREFIXES = ("e5", "none")
VALID_KINDS = ("query", "passage")

CUDA_PROVIDER = "CUDAExecutionProvider"
CPU_PROVIDER = "CPUExecutionProvider"

# --- Fixed-class protocol error codes (never include input content) ----------

ERR_INVALID_UTF8 = "invalid_utf8"
ERR_INVALID_JSON = "invalid_json"
ERR_INVALID_REQUEST = "invalid_request"
ERR_INVALID_KIND = "invalid_kind"
ERR_INVALID_TEXTS = "invalid_texts"
ERR_BATCH_TOO_LARGE = "batch_too_large"
ERR_INPUT_TOO_LARGE = "input_too_large"
ERR_TOKENIZATION_ERROR = "tokenization_error"
ERR_INFERENCE_ERROR = "inference_error"
ERR_INTERNAL_ERROR = "internal_error"

ERROR_CLASSES = frozenset(
    {
        ERR_INVALID_UTF8,
        ERR_INVALID_JSON,
        ERR_INVALID_REQUEST,
        ERR_INVALID_KIND,
        ERR_INVALID_TEXTS,
        ERR_BATCH_TOO_LARGE,
        ERR_INPUT_TOO_LARGE,
        ERR_TOKENIZATION_ERROR,
        ERR_INFERENCE_ERROR,
        ERR_INTERNAL_ERROR,
    }
)

# --- ONNX output selection tables --------------------------------------------

DENSE_OUTPUT_NAMES = (
    "dense_vecs",
    "dense_embedding",
    "dense_embeddings",
    "dense_vec",
    "dense_output",
    "dense",
    "sentence_embedding",
    "sentence_embeddings",
    "embeddings",
)

HIDDEN_OUTPUT_NAMES = (
    "last_hidden_state",
    "token_embeddings",
    "hidden_states",
    "sequence_output",
)

SUPPORTED_MODEL_INPUTS = frozenset(
    {"input_ids", "attention_mask", "token_type_ids", "position_ids"}
)

_NUMPY_CACHE: Any = None


class ProtocolError(Exception):
    """Request-level failure mapped to a fixed-class JSON error response."""

    def __init__(self, error_class: str) -> None:
        code = error_class if error_class in ERROR_CLASSES else ERR_INTERNAL_ERROR
        super().__init__(code)
        self.error_class = code


class StartupError(Exception):
    """Startup-level failure carrying only a fixed-class error identifier."""

    def __init__(self, error_class: str) -> None:
        super().__init__(error_class)
        self.error_class = error_class


@dataclass(frozen=True)
class InputLimits:
    """Safety bounds applied to every incoming JSON request."""

    max_line_bytes: int = DEFAULT_MAX_LINE_BYTES
    max_texts: int = DEFAULT_MAX_TEXTS
    max_text_chars: int = DEFAULT_MAX_TEXT_CHARS
    max_total_chars: int = DEFAULT_MAX_TOTAL_CHARS
    max_windows_per_request: int = DEFAULT_MAX_WINDOWS_PER_REQUEST


@dataclass(frozen=True)
class OutputSpec:
    """Selected ONNX output tensor and pooling strategy."""

    name: str
    expects_pooled: bool


@dataclass(frozen=True)
class TokenWindow:
    """One bounded token window belonging to a single input text."""

    text_index: int
    ids: list[int]
    mask: list[int]
    active_count: int


@dataclass(frozen=True)
class EncoderConfig:
    """Validated CLI configuration for the offline encoder worker."""

    tokenizer_path: str
    model_path: str
    device: str = "auto"
    batch_size: int = DEFAULT_BATCH_SIZE
    prefix: str = "e5"
    max_length: Optional[int] = None
    window_overlap: Optional[int] = None
    threads: Optional[int] = None


# --- Environment, path and dependency helpers --------------------------------


def resolve_cpu_threads(requested: Optional[int]) -> int:
    """Compute a bounded CPU thread count for BLAS and ONNX Runtime."""
    detected = max(1, os.cpu_count() or 1)
    if requested is None:
        return max(1, min(DEFAULT_CPU_THREAD_CAP, detected))
    if requested < 1:
        raise StartupError("invalid_arguments")
    return max(1, min(requested, MAX_CPU_THREAD_CAP, detected))


def configure_offline_and_threads(cpu_threads: int) -> None:
    """Enforce offline environment guards and CPU thread caps before imports."""
    os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ["TRANSFORMERS_OFFLINE"] = "1"
    os.environ["HF_DATASETS_OFFLINE"] = "1"
    os.environ["TOKENIZERS_PARALLELISM"] = "false"
    os.environ["ORT_LOG_SEVERITY_LEVEL"] = "3"
    thread_str = str(cpu_threads)
    for var in (
        "OMP_NUM_THREADS",
        "OPENBLAS_NUM_THREADS",
        "MKL_NUM_THREADS",
        "NUMEXPR_NUM_THREADS",
    ):
        os.environ[var] = thread_str


def validate_local_file(path_str: str, missing_error: str) -> Path:
    """Validate that a CLI path refers to an existing local file (never a URI)."""
    if not path_str or "://" in path_str or path_str.replace("\\", "/").startswith("//"):
        raise StartupError(missing_error)
    path = Path(path_str)
    try:
        if not path.is_file() or path.resolve().as_posix().startswith("//"):
            raise StartupError(missing_error)
    except OSError as exc:
        raise StartupError(missing_error) from exc
    return path


# Only traverse ONNX messages that can contain TensorProto. Length-delimited
# weights and strings are skipped in place, never searched for byte signatures.
# Field numbers follow onnx.proto. This checks packaging, not model trust.
_ONNX_CHILDREN = {
    "model": {7: "graph", 20: "training", 25: "function"},
    "training": {1: "graph", 2: "graph"},
    "function": {7: "node", 11: "attribute"},
    "graph": {1: "node", 5: "tensor", 15: "sparse"},
    "node": {5: "attribute"},
    "attribute": {5: "tensor", 6: "graph", 10: "tensor", 11: "graph", 22: "sparse", 23: "sparse"},
    "sparse": {1: "tensor", 2: "tensor"},
    "tensor": {},
}


def _check_onnx(data: mmap.mmap, start: int, end: int, kind: str, depth: int = 0) -> None:
    if depth > 64:
        raise StartupError("invalid_model")
    pos = start

    def varint() -> int:
        nonlocal pos
        value = 0
        for shift in range(0, 64, 7):
            if pos >= end:
                break
            byte = data[pos]
            pos += 1
            value |= (byte & 127) << shift
            if byte < 128:
                return value
        raise StartupError("invalid_model")

    children = _ONNX_CHILDREN[kind]
    graph_seen = False
    while pos < end:
        field, wire = divmod(varint(), 8)
        if field == 0 or field >= 1 << 29 or (field in children and wire != 2):
            raise StartupError("invalid_model")
        # TensorProto.external_data or a non-default data_location. Reject before
        # the runtime has a chance to resolve even a local sibling weight file.
        if kind == "tensor" and (field == 13 or (field == 14 and wire != 0)):
            raise StartupError("external_weights_unsupported")
        if wire == 0:
            value = varint()
            if kind == "tensor" and field == 14 and value != 0:
                raise StartupError("external_weights_unsupported")
        elif wire == 2:
            length = varint()
            if length > end - pos:
                raise StartupError("invalid_model")
            if field in children:
                child = children[field]
                _check_onnx(data, pos, pos + length, child, depth + 1)
                graph_seen |= child == "graph"
            pos += length
        elif wire in (1, 5):
            pos += 8 if wire == 1 else 4
        else:
            raise StartupError("invalid_model")
    if pos != end or (kind == "model" and not graph_seen):
        raise StartupError("invalid_model")


def require_single_file_model(path: Path) -> None:
    try:
        with path.open("rb") as source:
            if not 0 < os.fstat(source.fileno()).st_size < 2**31:
                raise StartupError("invalid_model_size")
            with mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as data:
                _check_onnx(data, 0, len(data), "model")
    except (OSError, ValueError, OverflowError) as exc:
        raise StartupError("invalid_model") from exc


def _require_numpy() -> Any:
    global _NUMPY_CACHE
    if _NUMPY_CACHE is None:
        try:
            import numpy as np  # type: ignore[import-not-found]
        except Exception as exc:
            raise StartupError("missing_dependency") from exc
        _NUMPY_CACHE = np
    return _NUMPY_CACHE


# --- Line-delimited UTF-8 JSON protocol helpers ------------------------------


def read_bounded_line(stream: BinaryIO, max_bytes: int) -> tuple[Optional[bytes], bool]:
    """Read one LF-delimited line up to max_bytes without unbounded buffering.

    Returns:
      (None, False) on clean EOF.
      (line_bytes, False) on a line within max_bytes.
      (None, True) when a line exceeded max_bytes (remainder drained to next LF/EOF).
    """
    raw = stream.readline(max_bytes + 1)
    if not raw:
        return None, False
    if len(raw) <= max_bytes:
        return raw, False
    if not raw.endswith(b"\n"):
        while True:
            chunk = stream.readline(65536)
            if not chunk or chunk.endswith(b"\n"):
                break
    return None, True


def _reject_json_constant(_value: str) -> Any:
    raise ValueError("non-standard JSON constant")


def parse_request_line(raw_line: bytes, limits: InputLimits) -> tuple[list[str], str]:
    """Decode and validate one stdin request line."""
    try:
        text_line = raw_line.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ProtocolError(ERR_INVALID_UTF8) from exc

    try:
        obj = json.loads(text_line, parse_constant=_reject_json_constant)
    except (json.JSONDecodeError, RecursionError, ValueError) as exc:
        raise ProtocolError(ERR_INVALID_JSON) from exc

    if not isinstance(obj, dict):
        raise ProtocolError(ERR_INVALID_REQUEST)

    kind = obj.get("kind")
    if not isinstance(kind, str) or kind not in VALID_KINDS:
        raise ProtocolError(ERR_INVALID_KIND)

    texts = obj.get("texts")
    if not isinstance(texts, list):
        raise ProtocolError(ERR_INVALID_TEXTS)
    if len(texts) > limits.max_texts:
        raise ProtocolError(ERR_BATCH_TOO_LARGE)

    total_chars = 0
    for item in texts:
        if not isinstance(item, str):
            raise ProtocolError(ERR_INVALID_TEXTS)
        try:
            item.encode("utf-8")
        except UnicodeEncodeError as exc:
            raise ProtocolError(ERR_INVALID_UTF8) from exc
        item_len = len(item)
        if item_len > limits.max_text_chars:
            raise ProtocolError(ERR_INPUT_TOO_LARGE)
        total_chars += item_len
        if total_chars > limits.max_total_chars:
            raise ProtocolError(ERR_INPUT_TOO_LARGE)

    return texts, kind


def error_response(error_class: str) -> dict[str, str]:
    """Build a fixed-class error response object without echoing any input."""
    code = error_class if error_class in ERROR_CLASSES else ERR_INTERNAL_ERROR
    return {"error": code}


def write_json_line(stream: BinaryIO, payload: dict[str, Any]) -> None:
    """Serialize one compact UTF-8 JSON object terminated by LF and flush."""
    encoded = (
        json.dumps(
            payload,
            separators=(",", ":"),
            ensure_ascii=True,
            allow_nan=False,
        ).encode("utf-8")
        + b"\n"
    )
    stream.write(encoded)
    stream.flush()


# --- Tokenizer inspection and sliding-window splitting -----------------------


def detect_pad_id(tokenizer: Any, raw_meta: Optional[dict[str, Any]] = None) -> int:
    """Detect the tokenizer's pad token ID (e.g. 1 for XLM-R, 0 for BERT)."""
    pad_cfg = getattr(tokenizer, "padding", None)
    if isinstance(pad_cfg, dict) and isinstance(pad_cfg.get("pad_id"), int):
        return int(pad_cfg["pad_id"])
    if isinstance(raw_meta, dict):
        meta_pad = raw_meta.get("padding")
        if isinstance(meta_pad, dict) and isinstance(meta_pad.get("pad_id"), int):
            return int(meta_pad["pad_id"])
    token_to_id = getattr(tokenizer, "token_to_id", None)
    if callable(token_to_id):
        for candidate in ("<pad>", "[PAD]", "<PAD>", "pad"):
            found = token_to_id(candidate)
            if isinstance(found, int):
                return found
    return 0


def detect_tokenizer_max_length(
    tokenizer: Any, raw_meta: Optional[dict[str, Any]] = None
) -> Optional[int]:
    """Read a sane max_length hint from tokenizer truncation config if present."""
    candidates: list[Any] = []
    trunc_cfg = getattr(tokenizer, "truncation", None)
    if isinstance(trunc_cfg, dict):
        candidates.append(trunc_cfg.get("max_length"))
    if isinstance(raw_meta, dict):
        meta_trunc = raw_meta.get("truncation")
        if isinstance(meta_trunc, dict):
            candidates.append(meta_trunc.get("max_length"))
    for val in candidates:
        if isinstance(val, int) and MIN_MAX_LENGTH <= val <= MAX_MAX_LENGTH:
            return val
    return None


def detect_special_tokens(tokenizer: Any) -> tuple[list[int], list[int]]:
    """Detect BOS/CLS and EOS/SEP IDs inserted by the tokenizer post-processor."""
    empty_sp = list(tokenizer.encode("", add_special_tokens=True).ids)
    for probe in ("hello", "test", "a", "1"):
        without = list(tokenizer.encode(probe, add_special_tokens=False).ids)
        with_sp = list(tokenizer.encode(probe, add_special_tokens=True).ids)
        if not without:
            continue
        w_len = len(without)
        fallback_match: Optional[tuple[list[int], list[int]]] = None
        for idx in range(len(with_sp) - w_len + 1):
            if with_sp[idx : idx + w_len] == without:
                bos = with_sp[:idx]
                eos = with_sp[idx + w_len :]
                if bos + eos == empty_sp:
                    return bos, eos
                if fallback_match is None:
                    fallback_match = (bos, eos)
        if fallback_match is not None:
            return fallback_match
    if len(empty_sp) == 2:
        return [empty_sp[0]], [empty_sp[1]]
    if len(empty_sp) == 1:
        return [empty_sp[0]], []
    return [], []


def load_local_tokenizer(path: Path) -> tuple[Any, dict[str, Any]]:
    """Load a local tokenizer.json strictly offline and disable built-in truncation."""
    try:
        raw_text = path.read_text(encoding="utf-8")
        raw_meta = json.loads(raw_text)
    except Exception as exc:
        raise StartupError("tokenizer_load_failed") from exc
    if not isinstance(raw_meta, dict):
        raise StartupError("tokenizer_load_failed")

    try:
        from tokenizers import Tokenizer  # type: ignore[import-not-found]
    except Exception as exc:
        raise StartupError("missing_dependency") from exc

    try:
        tokenizer = Tokenizer.from_file(str(path))
    except Exception as exc:
        raise StartupError("tokenizer_load_failed") from exc

    return tokenizer, raw_meta


def build_windows_for_text(
    text_index: int,
    content_ids: Sequence[int],
    prefix_ids: Sequence[int],
    bos_ids: Sequence[int],
    eos_ids: Sequence[int],
    pad_id: int,
    max_length: int,
    window_overlap: Optional[int],
    max_windows: Optional[int] = None,
) -> list[TokenWindow]:
    """Split token IDs into overlapping bounded windows without ever truncating."""
    bos = list(bos_ids)
    eos = list(eos_ids)
    content = list(content_ids)
    content_budget = max_length - len(bos) - len(eos)
    if content_budget < 1:
        raise ProtocolError(ERR_INTERNAL_ERROR)

    if len(content) <= content_budget:
        if max_windows is not None and max_windows < 1:
            raise ProtocolError(ERR_INPUT_TOO_LARGE)
        seq = bos + content + eos
        if not seq:
            return [TokenWindow(text_index=text_index, ids=[pad_id], mask=[0], active_count=0)]
        return [
            TokenWindow(
                text_index=text_index,
                ids=seq,
                mask=[1] * len(seq),
                active_count=len(seq),
            )
        ]

    # Multi-window path: preserve E5 role prefix on every window when present.
    pref = list(prefix_ids)
    if pref and len(pref) < content_budget and content[: len(pref)] == pref:
        active_prefix = pref
        body = content[len(pref) :]
        body_cap = content_budget - len(pref)
    else:
        active_prefix = []
        body = content
        body_cap = content_budget

    raw_overlap = (
        min(DEFAULT_WINDOW_OVERLAP, body_cap // 4)
        if window_overlap is None
        else max(0, window_overlap)
    )
    eff_overlap = min(raw_overlap, body_cap - 1) if body_cap > 1 else 0
    step = body_cap - eff_overlap

    windows: list[TokenWindow] = []
    start = 0
    total_body = len(body)
    while start < total_body:
        if max_windows is not None and len(windows) >= max_windows:
            raise ProtocolError(ERR_INPUT_TOO_LARGE)
        end = min(start + body_cap, total_body)
        seq = bos + active_prefix + body[start:end] + eos
        windows.append(
            TokenWindow(
                text_index=text_index,
                ids=seq,
                mask=[1] * len(seq),
                active_count=len(seq),
            )
        )
        if end >= total_body:
            break
        start += step

    return windows


# --- ONNX Runtime session, output selection and tensor math ------------------


def _output_rank(output_meta: Any) -> Optional[int]:
    shape = getattr(output_meta, "shape", None)
    if isinstance(shape, (list, tuple)) and len(shape) > 0:
        return len(shape)
    return None


def select_output_spec(outputs: Sequence[Any], prefix_mode: str) -> OutputSpec:
    """E5 uses token-level masked means. Other models must export pooled dense vectors."""
    if prefix_mode == "e5":
        for name in HIDDEN_OUTPUT_NAMES:
            for output in outputs:
                if output.name.lower() == name and _output_rank(output) == 3:
                    return OutputSpec(name=output.name, expects_pooled=False)
    for name in DENSE_OUTPUT_NAMES:
        for output in outputs:
            if output.name.lower() == name and _output_rank(output) == 2:
                return OutputSpec(name=output.name, expects_pooled=True)
    raise StartupError("unsupported_model_outputs")


def detect_static_dims(inputs: Sequence[Any]) -> tuple[Optional[int], Optional[int]]:
    """Detect fixed static batch size or sequence length from ONNX input_ids shape."""
    for inp in inputs:
        if getattr(inp, "name", None) != "input_ids":
            continue
        shape = getattr(inp, "shape", None)
        if not isinstance(shape, (list, tuple)) or len(shape) < 2:
            return None, None
        batch_dim = shape[0] if isinstance(shape[0], int) and shape[0] > 0 else None
        seq_dim = shape[1] if isinstance(shape[1], int) and shape[1] > 0 else None
        return batch_dim, seq_dim
    return None, None


def validate_model_inputs(inputs: Sequence[Any]) -> None:
    """Ensure the ONNX model expects only supported transformer text inputs."""
    names = [str(getattr(inp, "name", "")) for inp in inputs]
    if "input_ids" not in names:
        raise StartupError("unsupported_model_inputs")
    for name in names:
        if name not in SUPPORTED_MODEL_INPUTS:
            raise StartupError("unsupported_model_inputs")


def create_onnx_session(
    model_path: Path,
    device_request: str,
    cpu_threads: int,
    ort_module: Any = None,
) -> tuple[Any, str]:
    """Create a local ONNX Runtime session with auto CUDA->CPU fallback and CPU thread cap."""
    if device_request not in VALID_DEVICES:
        raise StartupError("invalid_arguments")

    if ort_module is None:
        try:
            import onnxruntime as ort_module  # type: ignore[import-not-found]
        except Exception as exc:
            raise StartupError("missing_dependency") from exc

    if hasattr(ort_module, "set_default_logger_severity_level"):
        try:
            ort_module.set_default_logger_severity_level(3)
        except Exception:
            pass

    def build_options() -> Any:
        opts = ort_module.SessionOptions()
        opts.intra_op_num_threads = cpu_threads
        opts.inter_op_num_threads = 1
        if hasattr(ort_module, "ExecutionMode"):
            opts.execution_mode = ort_module.ExecutionMode.ORT_SEQUENTIAL
        if hasattr(ort_module, "GraphOptimizationLevel"):
            opts.graph_optimization_level = ort_module.GraphOptimizationLevel.ORT_ENABLE_ALL
        opts.log_severity_level = 3
        return opts

    available = list(ort_module.get_available_providers())
    has_cuda = CUDA_PROVIDER in available

    if device_request == "cpu":
        try:
            session = ort_module.InferenceSession(
                str(model_path),
                sess_options=build_options(),
                providers=[CPU_PROVIDER],
            )
        except Exception as exc:
            raise StartupError("model_load_failed") from exc
        return session, "cpu"

    if device_request == "cuda":
        if not has_cuda:
            raise StartupError("cuda_unavailable")
        try:
            session = ort_module.InferenceSession(
                str(model_path),
                sess_options=build_options(),
                providers=[CUDA_PROVIDER],
            )
        except Exception as exc:
            raise StartupError("cuda_unavailable") from exc
        active = list(session.get_providers())
        if CUDA_PROVIDER not in active:
            raise StartupError("cuda_unavailable")
        return session, "cuda"

    # device_request == "auto": prefer CUDA, cleanly fall back to CPU if absent or failing.
    if has_cuda:
        try:
            session = ort_module.InferenceSession(
                str(model_path),
                sess_options=build_options(),
                providers=[CUDA_PROVIDER, CPU_PROVIDER],
            )
            active = list(session.get_providers())
            return session, ("cuda" if CUDA_PROVIDER in active else "cpu")
        except Exception:
            pass

    try:
        session = ort_module.InferenceSession(
            str(model_path),
            sess_options=build_options(),
            providers=[CPU_PROVIDER],
        )
    except Exception as exc:
        raise StartupError("model_load_failed") from exc
    return session, "cpu"


def pad_window_batch(
    windows: Sequence[TokenWindow],
    pad_id: int,
    fixed_seq_len: Optional[int],
    np_mod: Any,
) -> tuple[Any, Any]:
    """Right-pad a batch of windows and build matching attention masks."""
    batch_len = len(windows)
    max_seq = max(len(w.ids) for w in windows)
    seq_len = fixed_seq_len if fixed_seq_len is not None else max_seq
    if seq_len < max_seq:
        raise ProtocolError(ERR_INFERENCE_ERROR)

    input_ids = np_mod.full((batch_len, seq_len), pad_id, dtype=np_mod.int64)
    attention_mask = np_mod.zeros((batch_len, seq_len), dtype=np_mod.int64)

    for row_idx, win in enumerate(windows):
        n = len(win.ids)
        input_ids[row_idx, :n] = win.ids
        attention_mask[row_idx, :n] = win.mask

    return input_ids, attention_mask


def _numpy_dtype_for_onnx(type_str: str, np_mod: Any) -> Any:
    low = type_str.lower()
    if "int32" in low:
        return np_mod.int32
    if "float16" in low:
        return np_mod.float16
    if "float" in low:
        return np_mod.float32
    return np_mod.int64


def prepare_feeds(
    input_specs: Sequence[Any],
    input_ids: Any,
    attention_mask: Any,
    np_mod: Any,
) -> dict[str, Any]:
    """Map padded tensors onto the model's declared ONNX input names and dtypes."""
    feeds: dict[str, Any] = {}
    for spec in input_specs:
        name = str(spec.name)
        dtype = _numpy_dtype_for_onnx(str(getattr(spec, "type", "tensor(int64)")), np_mod)
        if name == "input_ids":
            feeds[name] = input_ids.astype(dtype, copy=False)
        elif name == "attention_mask":
            feeds[name] = attention_mask.astype(dtype, copy=False)
        elif name == "token_type_ids":
            feeds[name] = np_mod.zeros(input_ids.shape, dtype=dtype)
        elif name == "position_ids":
            seq_len = input_ids.shape[1]
            pos = np_mod.arange(seq_len, dtype=dtype)
            feeds[name] = np_mod.broadcast_to(pos, input_ids.shape).copy()
        else:
            raise ProtocolError(ERR_INFERENCE_ERROR)
    return feeds


def masked_mean_pool(hidden: Any, attention_mask: Any, np_mod: Any) -> Any:
    """Compute masked mean over sequence axis in float64, ignoring padded slots."""
    hidden_f = np_mod.asarray(hidden, dtype=np_mod.float64)
    mask_bool = np_mod.asarray(attention_mask) != 0
    if hidden_f.ndim != 3 or mask_bool.ndim != 2:
        raise ProtocolError(ERR_INFERENCE_ERROR)
    if hidden_f.shape[0] != mask_bool.shape[0] or hidden_f.shape[1] != mask_bool.shape[1]:
        raise ProtocolError(ERR_INFERENCE_ERROR)

    mask_3d = mask_bool[:, :, np_mod.newaxis]
    masked_hidden = np_mod.where(mask_3d, hidden_f, 0.0)
    if not bool(np_mod.isfinite(masked_hidden).all()):
        raise ProtocolError(ERR_INFERENCE_ERROR)

    summed = np_mod.sum(masked_hidden, axis=1)
    counts = np_mod.sum(mask_3d.astype(np_mod.float64), axis=1)
    safe_counts = np_mod.maximum(counts, 1.0)
    return summed / safe_counts


def l2_normalize(vectors: Any, np_mod: Any) -> Any:
    """Row-wise L2 normalization in float64 with safe handling of zero vectors."""
    arr = np_mod.asarray(vectors, dtype=np_mod.float64)
    norms = np_mod.linalg.norm(arr, axis=-1, keepdims=True)
    safe_norms = np_mod.where(norms > 0.0, norms, 1.0)
    return arr / safe_norms


# --- Encoder orchestrator ----------------------------------------------------


class OnnxTextEncoder:
    """Offline ONNX text encoder with bounded batching and sliding-window pooling."""

    def __init__(
        self,
        *,
        tokenizer: Any,
        session: Any,
        device: str,
        prefix: str,
        batch_size: int,
        max_length: int,
        window_overlap: Optional[int],
        pad_id: int,
        bos_ids: Sequence[int],
        eos_ids: Sequence[int],
        output_spec: OutputSpec,
        static_seq_len: Optional[int] = None,
        limits: Optional[InputLimits] = None,
        np_mod: Any = None,
    ) -> None:
        self.tokenizer = tokenizer
        self.session = session
        self.device = device
        self.prefix = prefix
        self.batch_size = batch_size
        self.max_length = max_length
        self.window_overlap = window_overlap
        self.pad_id = pad_id
        self.bos_ids = list(bos_ids)
        self.eos_ids = list(eos_ids)
        self.output_spec = output_spec
        self.static_seq_len = static_seq_len
        self.limits = limits if limits is not None else InputLimits()
        self._np = np_mod if np_mod is not None else _require_numpy()
        self._input_specs = list(session.get_inputs())
        self._prefix_ids: dict[str, list[int]] = {}
        if self.prefix == "e5":
            for kind in VALID_KINDS:
                self._prefix_ids[kind] = list(
                    self.tokenizer.encode(f"{kind}:", add_special_tokens=False).ids
                )

    @classmethod
    def from_config(
        cls,
        cfg: EncoderConfig,
        limits: Optional[InputLimits] = None,
        ort_module: Any = None,
    ) -> "OnnxTextEncoder":
        cpu_threads = resolve_cpu_threads(cfg.threads)
        configure_offline_and_threads(cpu_threads)

        tok_path = validate_local_file(cfg.tokenizer_path, "tokenizer_not_found")
        model_path = validate_local_file(cfg.model_path, "model_not_found")

        require_single_file_model(model_path)
        np_mod = _require_numpy()
        tokenizer, raw_meta = load_local_tokenizer(tok_path)

        pad_id = detect_pad_id(tokenizer, raw_meta)
        tok_max_len = detect_tokenizer_max_length(tokenizer, raw_meta)

        # Always disable built-in tokenizer truncation and padding so we never silently truncate.
        tokenizer.no_truncation()
        tokenizer.no_padding()
        bos_ids, eos_ids = detect_special_tokens(tokenizer)

        session, active_device = create_onnx_session(
            model_path=model_path,
            device_request=cfg.device,
            cpu_threads=cpu_threads,
            ort_module=ort_module,
        )

        inputs = list(session.get_inputs())
        outputs = list(session.get_outputs())
        validate_model_inputs(inputs)
        output_spec = select_output_spec(outputs, cfg.prefix)
        static_batch, static_seq = detect_static_dims(inputs)

        # Resolve window length without exceeding static model dimensions.
        if cfg.max_length is not None:
            max_length = cfg.max_length
        elif tok_max_len is not None:
            max_length = min(DEFAULT_MAX_LENGTH, tok_max_len)
        else:
            max_length = DEFAULT_MAX_LENGTH

        if static_seq is not None:
            max_length = min(max_length, static_seq)

        min_required = len(bos_ids) + len(eos_ids) + 1
        if max_length < min_required:
            raise StartupError("invalid_arguments")

        eff_batch_size = cfg.batch_size
        if static_batch is not None:
            eff_batch_size = min(eff_batch_size, static_batch)

        return cls(
            tokenizer=tokenizer,
            session=session,
            device=active_device,
            prefix=cfg.prefix,
            batch_size=eff_batch_size,
            max_length=max_length,
            window_overlap=cfg.window_overlap,
            pad_id=pad_id,
            bos_ids=bos_ids,
            eos_ids=eos_ids,
            output_spec=output_spec,
            static_seq_len=static_seq,
            limits=limits,
            np_mod=np_mod,
        )

    def _format_text(self, text: str, kind: str) -> str:
        if self.prefix == "e5":
            return f"{kind}: {text}"
        return text

    def _run_window_batch(self, batch_windows: Sequence[TokenWindow]) -> Any:
        np_mod = self._np
        input_ids, attention_mask = pad_window_batch(
            batch_windows,
            pad_id=self.pad_id,
            fixed_seq_len=self.static_seq_len,
            np_mod=np_mod,
        )
        feeds = prepare_feeds(self._input_specs, input_ids, attention_mask, np_mod)
        try:
            raw_outputs = self.session.run([self.output_spec.name], feeds)
        except Exception as exc:
            raise ProtocolError(ERR_INFERENCE_ERROR) from exc

        if not raw_outputs:
            raise ProtocolError(ERR_INFERENCE_ERROR)

        out = np_mod.asarray(raw_outputs[0])
        expected_rank = 2 if self.output_spec.expects_pooled else 3
        if out.ndim != expected_rank or out.shape[0] != len(batch_windows):
            raise ProtocolError(ERR_INFERENCE_ERROR)

        if out.ndim == 3:
            if self.prefix != "e5" or out.shape[2] < 1:
                raise ProtocolError(ERR_INFERENCE_ERROR)
            vecs = masked_mean_pool(out, attention_mask, np_mod)
        elif out.ndim == 2:
            if out.shape[1] < 1:
                raise ProtocolError(ERR_INFERENCE_ERROR)
            vecs = np_mod.asarray(out, dtype=np_mod.float64)
            if not bool(np_mod.isfinite(vecs).all()):
                raise ProtocolError(ERR_INFERENCE_ERROR)
        else:
            raise ProtocolError(ERR_INFERENCE_ERROR)

        return vecs

    def encode(self, texts: list[str], kind: str) -> list[list[float]]:
        """Encode a list of texts into L2-normalized embedding vectors."""
        if kind not in VALID_KINDS:
            raise ProtocolError(ERR_INVALID_KIND)
        if not texts:
            return []

        np_mod = self._np
        prefix_ids = self._prefix_ids.get(kind, []) if self.prefix == "e5" else []
        all_windows: list[TokenWindow] = []

        for text_idx, text in enumerate(texts):
            formatted = self._format_text(text, kind)
            try:
                content_ids = list(
                    self.tokenizer.encode(formatted, add_special_tokens=False).ids
                )
            except Exception as exc:
                raise ProtocolError(ERR_TOKENIZATION_ERROR) from exc

            remaining_windows = self.limits.max_windows_per_request - len(all_windows)
            text_windows = build_windows_for_text(
                text_index=text_idx,
                content_ids=content_ids,
                prefix_ids=prefix_ids,
                bos_ids=self.bos_ids,
                eos_ids=self.eos_ids,
                pad_id=self.pad_id,
                max_length=self.max_length,
                window_overlap=self.window_overlap,
                max_windows=remaining_windows,
            )
            all_windows.extend(text_windows)

        # Length-sort windows for minimal right padding inside each bounded inference batch.
        order = sorted(range(len(all_windows)), key=lambda idx: len(all_windows[idx].ids))
        window_vectors: list[Any] = [None] * len(all_windows)
        dim: Optional[int] = None

        for offset in range(0, len(order), self.batch_size):
            batch_indices = order[offset : offset + self.batch_size]
            batch_windows = [all_windows[i] for i in batch_indices]
            batch_vecs = self._run_window_batch(batch_windows)
            if dim is None:
                dim = int(batch_vecs.shape[1])
            elif int(batch_vecs.shape[1]) != dim:
                raise ProtocolError(ERR_INFERENCE_ERROR)
            for local_i, orig_idx in enumerate(batch_indices):
                window_vectors[orig_idx] = batch_vecs[local_i]

        if dim is None or dim < 1:
            raise ProtocolError(ERR_INFERENCE_ERROR)

        # Pool all windows per text in natural window order, weighted by active tokens.
        pooled_sums = np_mod.zeros((len(texts), dim), dtype=np_mod.float64)
        pooled_weights = np_mod.zeros((len(texts), 1), dtype=np_mod.float64)

        for win, vec in zip(all_windows, window_vectors):
            weight = float(win.active_count)
            if weight > 0.0:
                pooled_sums[win.text_index] += vec * weight
                pooled_weights[win.text_index, 0] += weight

        safe_weights = np_mod.maximum(pooled_weights, 1.0)
        pooled = pooled_sums / safe_weights
        normalized = l2_normalize(pooled, np_mod)
        if not bool(np_mod.isfinite(normalized).all()):
            raise ProtocolError(ERR_INFERENCE_ERROR)

        return normalized.tolist()


# --- Persistent stdio server loop & CLI --------------------------------------


def serve_stdio(
    encoder: Any,
    stdin_stream: BinaryIO,
    stdout_stream: BinaryIO,
    limits: Optional[InputLimits] = None,
) -> int:
    """Serve persistent line-delimited JSON requests until EOF."""
    active_limits = limits if limits is not None else InputLimits()
    while True:
        raw_line, too_large = read_bounded_line(stdin_stream, active_limits.max_line_bytes)
        if too_large:
            try:
                write_json_line(stdout_stream, error_response(ERR_INPUT_TOO_LARGE))
            except BrokenPipeError:
                return 0
            continue
        if raw_line is None:
            return 0

        try:
            texts, kind = parse_request_line(raw_line, active_limits)
            vectors = encoder.encode(texts, kind)
            response: dict[str, Any] = {"vectors": vectors, "device": encoder.device}
        except ProtocolError as exc:
            response = error_response(exc.error_class)
        except Exception:
            response = error_response(ERR_INTERNAL_ERROR)

        try:
            write_json_line(stdout_stream, response)
        except BrokenPipeError:
            return 0


def _bounded_int(min_value: int, max_value: int, label: str) -> Any:
    def _parse(raw: str) -> int:
        try:
            value = int(raw)
        except ValueError as exc:
            raise argparse.ArgumentTypeError(f"{label} must be an integer") from exc
        if value < min_value or value > max_value:
            raise argparse.ArgumentTypeError(
                f"{label} must be between {min_value} and {max_value}"
            )
        return value

    return _parse


def parse_args(argv: Optional[Sequence[str]] = None) -> EncoderConfig:
    """Parse and bound CLI arguments."""
    parser = argparse.ArgumentParser(
        prog="encoder.py",
        description="Optional offline ONNX embedding worker for Entry Plug v3.",
    )
    parser.add_argument(
        "--tokenizer",
        required=True,
        dest="tokenizer_path",
        metavar="PATH",
        help="Path to local tokenizer.json file.",
    )
    parser.add_argument(
        "--model",
        required=True,
        dest="model_path",
        metavar="PATH",
        help="Path to local model.onnx file.",
    )
    parser.add_argument(
        "--device",
        choices=VALID_DEVICES,
        default="auto",
        help="Execution provider preference: auto (prefer CUDA, fallback CPU), cuda, or cpu.",
    )
    parser.add_argument(
        "--batch-size",
        type=_bounded_int(MIN_BATCH_SIZE, MAX_BATCH_SIZE, "--batch-size"),
        default=DEFAULT_BATCH_SIZE,
        help=f"Maximum token windows per ONNX inference call (default: {DEFAULT_BATCH_SIZE}).",
    )
    parser.add_argument(
        "--prefix",
        choices=VALID_PREFIXES,
        default="e5",
        help="E5 supports masked mean or dense output. None requires an exported 2D dense output.",
    )
    parser.add_argument(
        "--max-length",
        type=_bounded_int(MIN_MAX_LENGTH, MAX_MAX_LENGTH, "--max-length"),
        default=None,
        help=f"Maximum tokens per sliding window (default: auto up to {DEFAULT_MAX_LENGTH}).",
    )
    parser.add_argument(
        "--window-overlap",
        type=_bounded_int(0, MAX_MAX_LENGTH - 1, "--window-overlap"),
        default=None,
        help=(
            "Token overlap between consecutive sliding windows "
            f"(default: min({DEFAULT_WINDOW_OVERLAP}, window_budget // 4))."
        ),
    )
    parser.add_argument(
        "--threads",
        type=_bounded_int(1, MAX_CPU_THREAD_CAP, "--threads"),
        default=None,
        help=f"CPU thread cap for ONNX Runtime (default: min({DEFAULT_CPU_THREAD_CAP}, cpu_count)).",
    )

    ns = parser.parse_args(argv)
    return EncoderConfig(
        tokenizer_path=ns.tokenizer_path,
        model_path=ns.model_path,
        device=ns.device,
        batch_size=ns.batch_size,
        prefix=ns.prefix,
        max_length=ns.max_length,
        window_overlap=ns.window_overlap,
        threads=ns.threads,
    )


def protocol_output() -> BinaryIO:
    """Keep the JSON pipe private, including for libraries writing to OS stdout."""
    sys.stdout.flush()
    proto = os.fdopen(os.dup(1), "wb")
    os.dup2(2, 1)
    sys.stdout = sys.stderr
    if os.name == "nt":
        # A Windows DLL can bypass the CRT descriptor table via GetStdHandle.
        import ctypes
        import msvcrt

        handle = ctypes.c_void_p(msvcrt.get_osfhandle(1))
        if not ctypes.windll.kernel32.SetStdHandle(-11, handle):
            raise OSError("stdout redirection failed")
    return proto


def main(argv: Optional[Sequence[str]] = None) -> int:
    cfg = parse_args(argv)

    # Preserve binary stdio channels and shield stdout from any library chatter.
    proto_in = sys.stdin.buffer
    try:
        with protocol_output() as proto_out:
            encoder = OnnxTextEncoder.from_config(cfg)
            return serve_stdio(encoder, proto_in, proto_out)
    except KeyboardInterrupt:
        return 130
    except StartupError as exc:
        sys.stderr.write(f"startup_error: {exc.error_class}\n")
    except Exception:
        sys.stderr.write("startup_error: internal_error\n")
    sys.stderr.flush()
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
