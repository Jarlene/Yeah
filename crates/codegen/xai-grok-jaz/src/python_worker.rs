//! Python-side Jaz worker embedded as a script (TASK-006).
//!
//! The script is written to a scratch file and launched as
//! `python -I -u <script>` through [`crate::isolation::isolated_python_command`].
//! It speaks one JSON frame per line with the host side in `eval.rs`.

pub(crate) const WORKER_SCRIPT: &str = r##""""Jaz Python worker: one JSON frame per line on stdin/stdout."""
import ast
import builtins
import ctypes
import json
import math
import sys
import threading
import types

MAX_FRAME = 256 * 1024
MAX_OUTPUT = 8 * 1024

_write_lock = threading.Lock()
_stdout = sys.stdout


def _send(frame):
    data = json.dumps(frame, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    if len(data) >= MAX_FRAME:
        data = json.dumps(
            {"kind": "fault", "error": {"code": "Worker", "message": "frame exceeds limit", "detail": {}}},
            separators=(",", ":"),
        ).encode("utf-8")
    with _write_lock:
        _stdout.buffer.write(data + b"\n")
        _stdout.buffer.flush()


class REPLMemoryError(MemoryError):
    pass


class JazError(RuntimeError):
    def __init__(self, code, message, detail=None):
        super().__init__(message)
        self.code = code
        self.detail = detail or {}


class _Host:
    def __init__(self):
        self._id = 0
        self._pending = {}

    def request(self, request):
        self._id += 1
        request_id = "r%d" % self._id
        event = threading.Event()
        self._pending[request_id] = [event, None]
        _send({"kind": "host_request", "id": request_id, "request": request})
        while True:
            event.wait(0.05)

    def handle_response(self, frame):
        entry = self._pending.pop(frame.get("id"), None)
        if entry is None:
            return
        entry[1] = frame
        entry[0].set()


_host = _Host()


def _encode_value(value):
    """Return (json_value, value_type) per SDD 3.1.4."""
    if value is None:
        return None, "NoneType"
    if isinstance(value, bool):
        return value, "bool"
    if isinstance(value, int):
        if abs(value) > (1 << 53):
            return {"$bigint": str(value)}, "int"
        return value, "int"
    if isinstance(value, float):
        if math.isnan(value):
            return {"$float": "NaN"}, "float"
        if math.isinf(value):
            return {"$float": "Infinity" if value > 0 else "-Infinity"}, "float"
        return value, "float"
    if isinstance(value, str):
        return value, "str"
    if isinstance(value, list):
        items = [_encode_value(item)[0] for item in value]
        return items, "list"
    if isinstance(value, dict):
        return {str(key): _encode_value(item)[0] for key, item in value.items()}, "dict"
    return repr(value), "other"


def _finish(value):
    raise _Finished(value)


class _Finished(Exception):
    def __init__(self, value):
        super().__init__("finished")
        self.value = value


def _finish_json(text):
    try:
        value = json.loads(text)
    except Exception as error:
        raise JazError("RuntimeError", "finish_json received invalid JSON: %s" % error)
    raise _Finished(value)


def _invoke(task, inputs):
    if not isinstance(task, str):
        raise JazError("RuntimeError", "invoke task must be a string")
    if not isinstance(inputs, dict):
        raise JazError("RuntimeError", "invoke inputs must be a JSON object")
    reply = _host.request({"kind": "invoke", "task": task, "inputs": inputs, "depth": 1})
    if reply.get("ok"):
        return reply.get("value")
    error = reply.get("error") or {}
    raise JazError(error.get("code", "SubTurnFailed"), error.get("message", "invoke failed"), error.get("detail") or {})


class _OutputCapture:
    def __init__(self):
        self.lines = []
        self.bytes = 0

    def write(self, text):
        if not isinstance(text, str):
            text = str(text)
        for line in text.splitlines():
            remaining = MAX_OUTPUT - self.bytes
            if remaining <= 0:
                return len(text)
            line = line[:remaining]
            self.lines.append(line)
            self.bytes += len(line) + 1
        return len(text)

    def flush(self):
        pass


def _glob_match(pattern, name):
    """Mirror the host's single-segment `*`/`?` glob match."""
    p, n = 0, 0
    star, mark = -1, 0
    while n < len(name):
        if p < len(pattern) and (pattern[p] == name[n] or pattern[p] == "?"):
            p += 1
            n += 1
        elif p < len(pattern) and pattern[p] == "*":
            star = p
            mark = n
            p += 1
        elif star != -1:
            p = star + 1
            mark += 1
            n = mark
        else:
            return False
    while p < len(pattern) and pattern[p] == "*":
        p += 1
    return p == len(pattern)


def _import_denied(name, policy):
    allowed = policy.get("allowed_imports") or []
    root = name.split(".")[0]
    for pattern in allowed:
        if _glob_match(pattern, name) or _glob_match(pattern, root):
            return False
    return True


def _install_import_guard(policy):
    original = builtins.__import__

    def guarded(name, globals=None, locals=None, fromlist=(), level=0):
        if _import_denied(name, policy):
            raise JazError("PolicyDenied", "import %s is not allowed by the Jaz policy" % name)
        return original(name, globals, locals, fromlist, level)

    builtins.__import__ = guarded


def _type_error_code(error):
    if isinstance(error, SyntaxError):
        return "SyntaxError"
    if isinstance(error, REPLMemoryError):
        return "MemoryLimit"
    if isinstance(error, JazError):
        return error.code
    if isinstance(error, NameError):
        return "NameError"
    return "RuntimeError"


def _execute(source, namespace):
    try:
        tree = ast.parse(source, "<jaz>", "exec")
    except SyntaxError as parse_error:
        raise JazError("SyntaxError", "%s" % parse_error)
    compiled = compile(tree, "<jaz>", "exec")
    exec(compiled, namespace)
    if tree.body and isinstance(tree.body[-1], ast.Expr):
        return eval(compile(ast.Expression(tree.body[-1].value), "<jaz>", "eval"), namespace)
    return None


def _run_eval(frame, namespace):
    code_id = frame.get("code_id", "")
    source = frame.get("source", "")
    timeout_ms = frame.get("timeout_ms") or 30000
    policy = frame.get("policy") or {}
    capture = _OutputCapture()
    saved_stdout, saved_stderr = sys.stdout, sys.stderr
    sys.stdout = capture
    sys.stderr = capture
    main_thread_id = threading.get_ident()

    def _inject_timeout():
        _inject_async_exception(main_thread_id, _TimeoutInterrupt)

    timer = threading.Timer(timeout_ms / 1000.0, _inject_timeout)
    timer.daemon = True
    timer.start()
    value = None
    error = None
    try:
        value = _execute(source, namespace)
    except _Finished as finished:
        value = finished.value
    except _TimeoutInterrupt:
        error = {"code": "Timeout", "message": "cell timed out after %d ms" % timeout_ms, "detail": {"timeout_ms": timeout_ms}}
    except JazError as jaz_error:
        error = {"code": jaz_error.code, "message": str(jaz_error), "detail": jaz_error.detail}
    except Exception as exc:
        error = {"code": _type_error_code(exc), "message": "%s: %s" % (type(exc).__name__, exc), "detail": {}}
    finally:
        timer.cancel()
        sys.stdout, sys.stderr = saved_stdout, saved_stderr
    if error is None:
        encoded, value_type = _encode_value(value)
        _send({
            "kind": "result",
            "code_id": code_id,
            "value": encoded,
            "value_type": value_type,
            "output": capture.lines,
            "error": None,
            "finished": True,
        })
    else:
        _send({"kind": "result", "code_id": code_id, "value": None, "value_type": "NoneType",
               "output": capture.lines, "error": error, "finished": True})


class _TimeoutInterrupt(BaseException):
    pass


def _inject_async_exception(thread_id, exc_type):
    """Raise `exc_type` in `thread_id` on the next bytecode boundary."""
    try:
        set_async = ctypes.pythonapi.PyThreadState_SetAsyncExc
        set_async.argtypes = [ctypes.c_ulong, ctypes.py_object]
        set_async.restype = ctypes.c_int
        return set_async(ctypes.c_ulong(thread_id), exc_type)
    except Exception:
        return 0


def _jaz_loads(text):
    return json.loads(text)


def _jaz_inspect(name, namespace):
    key = "jaz_last" if name == "_" else name
    if key not in namespace:
        raise JazError("NameError", "name '%s' is not defined" % key)
    return namespace[key]


def _variables(namespace):
    result = {}
    for name, value in list(namespace.items()):
        if name.startswith("__") or name in ("finish", "finish_json", "invoke", "REPLMemoryError", "_jaz_vars", "_jaz_loads"):
            continue
        result[name] = type(value).__name__
    return result


def _run_inspect(frame, namespace):
    request_id = frame.get("code_id", "")
    name = frame.get("name", "")
    try:
        value = _jaz_inspect(name, namespace)
        encoded, value_type = _encode_value(value)
        _send({
            "kind": "result",
            "code_id": request_id,
            "value": encoded,
            "value_type": value_type,
            "output": [],
            "error": None,
            "finished": True,
        })
    except JazError as jaz_error:
        _send({
            "kind": "result",
            "code_id": request_id,
            "value": None,
            "value_type": "NoneType",
            "output": [],
            "error": {"code": jaz_error.code, "message": str(jaz_error), "detail": {}},
            "finished": True,
        })


def main():
    policy = {}
    namespace = {"__name__": "__jaz__", "__builtins__": builtins, "_jaz_vars": lambda: _variables(namespace), "_jaz_loads": _jaz_loads, "_jaz_inspect": lambda name: _jaz_inspect(name, namespace)}
    namespace["finish"] = _finish
    namespace["finish_json"] = _finish_json
    namespace["invoke"] = _invoke
    namespace["REPLMemoryError"] = REPLMemoryError
    _send({"kind": "ready", "python": "%d.%d.%d" % sys.version_info[:3],
           "capabilities": ["ast", "match", "typing"]})
    stdin = sys.stdin.buffer
    for raw in stdin:
        try:
            frame = json.loads(raw)
        except Exception as error:
            _send({"kind": "fault", "error": {"code": "Worker", "message": "invalid frame: %s" % error, "detail": {}}})
            continue
        kind = frame.get("kind")
        if kind == "eval":
            _install_import_guard(frame.get("policy") or policy)
            _run_eval(frame, namespace)
        elif kind == "reset":
            namespace = {"__name__": "__jaz__", "__builtins__": builtins, "_jaz_vars": lambda: _variables(namespace), "_jaz_loads": _jaz_loads, "_jaz_inspect": lambda name: _jaz_inspect(name, namespace)}
            namespace["finish"] = _finish
            namespace["finish_json"] = _finish_json
            namespace["invoke"] = _invoke
            namespace["REPLMemoryError"] = REPLMemoryError
            _send({"kind": "ready", "python": "%d.%d.%d" % sys.version_info[:3],
                   "capabilities": ["ast", "match", "typing"]})
        elif kind == "inspect":
            _run_inspect(frame, namespace)
        elif kind == "host_response":
            _host.handle_response(frame)
        elif kind == "cancel":
            # Cross-thread interruption is best-effort here; the host enforces
            # the timeout and restarts the worker.
            continue


if __name__ == "__main__":
    main()
"##;
