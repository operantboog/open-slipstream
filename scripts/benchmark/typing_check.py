#!/usr/bin/env python3
"""Check actual background text delivery to a fresh inactive Mac window per case."""

import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import queue
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from typing import NamedTuple

from macos import child, emit


class Case(NamedTuple):
    text: str
    reply: str
    keys: int
    edits: int
    state: str


SHORT = "Azure7"
# The non-BMP character at offset 15 straddles a 16-unit UTF-16 boundary.
LONG = "abcdefghijklmno🌊木HelloWorld🔭SecondHalf"
NORMAL = Case(SHORT, "live", 1, 1, "exact")
BLOCKED = Case(SHORT, "no_field", 0, 0, "empty")
CHANGED = Case(LONG, "unconfirmed", 1, 1, "prefix")
CASES = {
    "window": NORMAL, "field": NORMAL, "web": NORMAL, "replace": NORMAL,
    "unicode": NORMAL._replace(text="Azure🌊火é"),
    "ascii": Case("SampleRow1234567AndAFewMoreLetters", "live", 3, 3, "exact"),
    "long": Case(LONG, "live", 3, 3, "exact"),
    "panel": BLOCKED, "readonly": BLOCKED, "challenge": BLOCKED, "verification": BLOCKED,
    "drop": Case(SHORT, "unconfirmed", 1, 0, "empty"),
    "dropafter": Case(LONG, "unconfirmed", 2, 1, "prefix"),
    "switch": CHANGED, "relabel": CHANGED,
    "transform": Case(SHORT, "unconfirmed", 1, 1, "rewritten"),
}
NO_FIELD = "I couldn't verify an editable field. Select a text field in the target app and try again."
UNCONFIRMED = "I couldn't confirm the edit. Check the field for missing or repeated text before continuing."


class Stopped(Exception):
    """Only fixed diagnostic names may reach the report."""


def classify(case, status, response):
    if not isinstance(response, dict) or response.get("needs_permission"):
        return "unexpected"
    if status == 400 and response.get("executed_live", False) is False:
        if response.get("error") == NO_FIELD:
            return "no_field"
        if response.get("error") == UNCONFIRMED:
            return "unconfirmed"
    if (status == 200 and response.get("executed_live") is True
            and response.get("model_used") == "Local accelerator" and not response.get("error")
            and response.get("dsl_plan") == ["release all", f'text "{case.text}"']):
        return "live"
    return "unexpected"


def score(case, reply, receipt):
    match = re.fullmatch(r"receipt (\d{1,5}) (\d{1,5}) (exact|empty|prefix|rewritten|unexpected)", receipt)
    if not match:
        raise Stopped("invalid_receipt")
    keys, edits, state = match.groups()
    passed = (reply, int(keys), int(edits), state) == case[1:]
    return {"reply": reply, "keys": int(keys), "edits": int(edits), "field": state, "pass": passed}


def message(events, expected=None, timeout=10):
    line = events.get(timeout=timeout)
    if line.startswith("stop "):
        cause = line[5:]
        if cause in {"foreground", "pointer", "secure_input", "permission", "responder", "screen",
                     "window", "selection", "activity", "web", "wrong_field", "routing", "timeout"}:
            raise Stopped(cause)
    if expected is not None and line != expected:
        raise Stopped("fixture_not_ready")
    return line


def isolated_env(root):
    env = {key: os.environ[key] for key in ("PATH", "HOME", "LANG", "USER", "DEVELOPER_DIR")
           if key in os.environ}
    env.update(SLIPSTREAM_APPDATA_ROOT=str(root), TMPDIR=str(root), NO_PROXY="*",
               SLIPSTREAM_SECRETS_DIR=str(root), SLIPSTREAM_MISSIONS_DB=str(root / "test.sqlite"),
               CLANG_MODULE_CACHE_PATH=str(root.parent / "clang-cache"))
    return env


def trial(engine, executable, root, name):
    case = CASES[name]
    env = isolated_env(root)
    disabled = "http://127.0.0.1:1/v1"
    (root / "credentials.json").write_text(json.dumps({
        "selected_envelope": "local", "local_server_url": disabled, "local_model": "no-model",
        "system1_mode": "api", "system1_base_url": disabled, "system1_enabled": False,
    }))
    board = root / ("Field" + secrets.token_hex(5))
    shutil.copy2(executable, board)
    with child([board, name, case.text], env, stdin=subprocess.PIPE) as (fixture, events):
        message(events, f"ready {fixture.pid}")
        with child([engine, "serve", "--port", "0"], env) as (server, lines):
            line = lines.get(timeout=18)
            port = re.fullmatch(r"Slipstream local IPC listening on http://127\.0\.0\.1:(\d{1,5})", line)
            if not port or not 0 < int(port[1]) < 65536:
                raise Stopped("engine_not_ready")
            if not events.empty():
                message(events, "idle")
            fixture.stdin.write("arm\n")
            fixture.stdin.flush()
            message(events, "armed")
            if fixture.poll() is not None or server.poll() is not None or not events.empty():
                raise Stopped("activity")
            payload = {"target": board.name, "prompt": "Type " + case.text, "mode": "background"}
            conn = http.client.HTTPConnection("127.0.0.1", int(port[1]), timeout=10)
            try:
                start = time.monotonic()
                conn.request("POST", "/api/execute", json.dumps(payload), {"Content-Type": "application/json"})
                answer = conn.getresponse()
                reply = classify(case, answer.status, json.loads(answer.read()))
                elapsed = (time.monotonic() - start) * 1000
            finally:
                conn.close()
            # Detect late or repeated keys even after an HTTP refusal.
            try:
                message(events, "idle", timeout=1.3)
            except queue.Empty:
                pass
            fixture.stdin.write("finish\n")
            fixture.stdin.flush()
            result = score(case, reply, message(events))
            if server.poll() is not None:
                raise Stopped("engine_exited")
            return {"http": answer.status, "http_ms": round(elapsed, 2), **result}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(engine, root, names):
    source = Path(__file__).with_name("TypingBoard.swift")
    fixture_hash = digest(source)
    executable = root / "TypingBoard"
    subprocess.run(["swiftc", "-O", "-module-cache-path", root.parent / "swift-cache",
                    source, "-o", executable], env=isolated_env(root), check=True)
    signature = digest(engine)
    passed = attempted = 0
    for name in names:
        attempted += 1
        try:
            if digest(engine) != signature:
                raise Stopped("engine_changed")
            with tempfile.TemporaryDirectory(dir=root) as case_root:
                row = trial(engine, executable, Path(case_root), name)
        except Stopped as error:
            row = {"pass": False, "stop": str(error)}
        except (OSError, ValueError, queue.Empty, http.client.HTTPException):
            row = {"pass": False, "stop": "transport_or_timeout"}
        emit({"case": name, "engine_sha256": signature, **row})
        passed += int(row["pass"])
        if "stop" in row or row["reply"] == "unexpected":
            break
    emit({"summary": True, "engine_sha256": signature, "board_sha256": fixture_hash,
          "driver_sha256": digest(Path(__file__)),
          "planned": len(names), "attempted": attempted, "passed": passed})
    return 0 if passed == len(names) else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", required=True, type=Path)
    parser.add_argument("--case", choices=["all", *CASES], default="all")
    args = parser.parse_args()
    if sys.platform != "darwin" or not os.getenv("SLIPSTREAM_APPDATA_ROOT"):
        parser.error("requires macOS and an explicit SLIPSTREAM_APPDATA_ROOT for scratch data")
    if not args.engine.is_absolute() or not args.engine.is_file() or not os.access(args.engine, os.X_OK):
        parser.error("--engine must be the absolute path of an executable Slipstream engine")
    scratch = Path(os.environ["SLIPSTREAM_APPDATA_ROOT"]) / "response-benchmark"
    scratch.mkdir(parents=True, exist_ok=True)
    names = list(CASES) if args.case == "all" else [args.case]
    with tempfile.TemporaryDirectory(dir=scratch) as root:
        return run(args.engine, Path(root), names)


if __name__ == "__main__":
    sys.exit(main())
