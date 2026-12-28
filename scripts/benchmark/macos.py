#!/usr/bin/env python3
"""Measure actual button callbacks on a private AppKit board. See docs/performance.md."""

import argparse
import contextlib
import hashlib
import http.client
import json
import math
import os
import platform
from pathlib import Path
import queue
import re
import secrets
import statistics
import subprocess
import sys
import tempfile
import threading
import time


@contextlib.contextmanager
def child(command, env, *, stdin=subprocess.DEVNULL):
    with subprocess.Popen(command, env=env, stdin=stdin,
                          stdout=subprocess.PIPE, text=True) as process:
        lines = queue.Queue()

        def read():
            for line in process.stdout:
                lines.put(line.rstrip())
            lines.put("exited")

        threading.Thread(target=read, daemon=True).start()
        try:
            yield process, lines
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    process.kill()


def emit(row):
    print(json.dumps(row, allow_nan=False), flush=True)


def summary(rows, seconds, reason):
    hits = [r for r in rows if "hit_ms" in r]
    counted = [r for r in hits if not seconds or r["since_start_ms"] <= seconds * 1000]
    samples = sorted(r["hit_ms"] for r in counted)
    report = {"completed": bool(samples) and reason is None, "failure": reason,
              "attempts": len(rows), "confirmed": len(hits), "in_time": len(counted),
              "misses": sum(r.get("miss", False) for r in rows),
              "unconfirmed": len(rows) - len(hits),
              "rechecked": sum("(rechecked)" in (r.get("route") or "") for r in rows),
              "cursor_changed": sum(r.get("drift", False) for r in rows)}
    if samples:
        report.update(first_ms=counted[0]["hit_ms"], mean_ms=statistics.mean(samples),
                      median_ms=statistics.median(samples), max_ms=samples[-1],
                      last_hit_ms=counted[-1]["since_start_ms"])
        for p in (95, 99):
            report[f"p{p}_ms"] = samples[math.ceil(p * len(samples) / 100) - 1]
    # Only report an observed one-minute total. Never scale a short run.
    if seconds == 60 and report["completed"]:
        report["clicks_in_one_minute"] = len(samples)
    return report


REPEAT_STOPS = ("square-still", "square-jitter")
SQUARE_STOPS = ("square-duplicate", "square-disabled", "square-unsafe", "square-empty",
                "square-secure", *REPEAT_STOPS)
BAR_ENTRY = "bundled command bar in WKWebView"
BAR_CASES = ("surface", "web-surface", "free", "square-window")
SQUARE_CASES = (*BAR_CASES, *SQUARE_STOPS)
STOP_CASES = ("duplicate", "disabled", "unsafe", "secure", "over-budget", "overlap", *SQUARE_STOPS)
PALETTE = ("red", "orange", "yellow", "green", "blue", "purple")


def intended_stop(case, cue, row):
    if case in REPEAT_STOPS:
        return (cue == "visual" and row.get("attempt") == 2 and row["status"] == 200
                and not row["live"] and row.get("refusal") == "unchanged")
    if case not in STOP_CASES or row["status"] != 400 or row["live"]:
        return False
    if case in {"secure", "square-secure"}:
        return row.get("refusal") == "protected-field"
    if case == "over-budget":
        return row.get("refusal") == "scan-limit"
    expected = "visual-unverified" if cue == "visual" else "control-ambiguous"
    return row.get("refusal") == expected


BAR_REFUSALS = frozenset({
    "capture-unavailable", "screen-permission", "accessibility-unavailable",
    "target-changed", "protected-field", "secure-input-active", "visual-unverified",
    "cancelled", "permission", "confirmation", "unchanged", "halted", "unclassified",
})


class CommandBar:
    """Only the test app name and a fixed prompt can reach the bundled form."""

    def __init__(self, process, lines, target):
        self.process, self.lines, self.target = process, lines, target
        if lines.get(timeout=15) != "ready":
            raise RuntimeError("command bar did not initialize")

    def execute(self, payload):
        if payload != {"prompt": "Click the blue square", "target": self.target, "mode": "background"}:
            raise RuntimeError("unexpected command bar request")
        self.process.stdin.write("visual\n")
        self.process.stdin.flush()
        receipt = self.lines.get(timeout=12)
        if receipt == "exited":
            code = self.process.wait(timeout=2)
            detail = {
                7: "could not submit the command",
                9: "rejected an unexpected response",
                10: "exceeded its time limit",
                12: "was no longer visible",
            }.get(code, "closed unexpectedly")
            raise RuntimeError("command bar " + detail)
        result = json.loads(receipt)
        if not isinstance(result, dict) or type(result.get("status")) is not int:
            raise RuntimeError("invalid command bar receipt")
        status, live, reason = result["status"], result.get("executed_live"), result.get("refusal")
        if live is False and status in (200, 400, 409, 503) and isinstance(reason, str) and reason in BAR_REFUSALS:
            # Only retain a bounded code on failure. Still wait for the target
            # so a contradictory click can never be scored as a clean stop.
            return status, {"executed_live": False, "bar_refusal": reason}
        if live is not True or status != 200 or reason is not None or "bar_refusal" in result:
            raise RuntimeError("invalid command bar receipt")
        return status, result


def command(conn, name, cue, row, *, case="standard"):
    colour = "green"
    if case == "grid" or case in SQUARE_CASES:
        colour = "blue"
        row["colour"] = colour
    elif case == "palette":
        colour = PALETTE[(row["attempt"] - 1) % len(PALETTE)]
        row["colour"] = colour
    shape = "square" if case in SQUARE_CASES else "button"
    payload = {"prompt": "Click Target" if cue == "label" else f"Click the {colour} {shape}",
               "target": name, "mode": "background"}
    start = time.monotonic()
    if isinstance(conn, CommandBar):
        status, result = conn.execute(payload)
    else:
        conn.request("POST", "/api/execute", json.dumps(payload), {"Content-Type": "application/json"})
        response = conn.getresponse()
        status, result = response.status, json.loads(response.read())
    # Deliberately omit model text, prompts, screenshots and app/window details.
    # Record only allowlisted failure categories, never arbitrary server text.
    error = result.get("error", "")
    if isinstance(conn, CommandBar) and "bar_refusal" in result:
        row["refusal"] = result["bar_refusal"]
    elif "secure input is active" in error.lower():
        row["refusal"] = "secure-input-active"
    elif "Screen Recording permission" in error:
        row["refusal"] = "screen-permission"
    elif "could not capture the window" in error:
        row["refusal"] = "capture-unavailable"
    elif "contains a protected field" in error:
        row["refusal"] = "protected-field"
    elif "exceeds the control scan limit" in error:
        row["refusal"] = "scan-limit"
    elif "could not read the window controls" in error:
        row["refusal"] = "accessibility-unavailable"
    elif "one safe, enabled button" in error:
        row["refusal"] = "visual-unverified"
    elif "disabled, protected or ambiguous" in error or "overlaps another control" in error:
        row["refusal"] = "control-ambiguous"
    elif "window controls could not be fully verified" in error:
        row["refusal"] = "incomplete-snapshot"
    elif "Failed to revalidate controls" in error or "Accessibility" in error:
        row["refusal"] = "accessibility-unavailable"
    elif "no safe click position" in error or "could not verify" in error:
        row["refusal"] = "unverified-target"
    elif "changed" in error:
        row["refusal"] = "target-changed"
    elif "Cancelled" in error:
        row["refusal"] = "cancelled"
    elif result.get("executed_live") is not True:
        if result.get("needs_permission"):
            row["refusal"] = "permission"
        elif result.get("summary", "").startswith("Confirmation required"):
            row["refusal"] = "confirmation"
        elif result.get("summary", "") == "Stopped: Paused · That action had no visible effect.":
            row["refusal"] = "unchanged"
        elif result.get("summary", "").startswith("Stopped"):
            row["refusal"] = "halted"
    row.update(http_ms=(time.monotonic() - start) * 1000, status=status,
               live=result.get("executed_live") is True,
               route=result.get("gear_used"), engine_ms=result.get("elapsed_ms"),
               stages=result.get("telemetry"))


def trial(args, board, env, conn, engine):
    rows = []
    reason = None
    seconds = args.seconds
    timeout = (seconds or args.count * 10) + 20
    started = None
    duration = 0
    with child([board, args.cue, str(args.seed), str(timeout), args.case], env) as (process, lines):
        try:
            if lines.get(timeout=8) != "ready 0":
                raise RuntimeError("board failed to present first cue")
            started = time.monotonic()
            deadline = started + seconds if seconds else None
            while not args.count or len(rows) < args.count:
                if deadline and time.monotonic() >= deadline:
                    break
                if process.poll() is not None or (engine and engine.poll() is not None):
                    raise RuntimeError("a process exited early")
                row = {"attempt": len(rows) + 1}
                rows.append(row)
                if conn:
                    command(conn, board.name, args.cue, row, case=args.case)
                    if args.case in STOP_CASES and (args.case not in REPEAT_STOPS or len(rows) == 2):
                        # A crashed or unavailable engine must never pass an abstention test.
                        valid = intended_stop(args.case, args.cue, row)
                        try:
                            lines.get(timeout=0.5)
                        except queue.Empty:
                            quiet = True
                        else:
                            quiet = False
                        ok = valid and quiet and process.poll() is None and engine.poll() is None
                        flag = "no_repeat_input" if args.case in REPEAT_STOPS else "no_input"
                        emit({"summary": {"completed": ok, flag: quiet, **row}})
                        return 0 if ok else 1
                wait = 1.5 if conn else (max(0, deadline - time.monotonic()) if deadline else 15)
                try:
                    down = lines.get(timeout=wait)
                except queue.Empty:
                    if not conn and deadline and time.monotonic() >= deadline:
                        rows.pop()
                        break
                    if conn and not row["live"]:
                        category = row.get("refusal", "unclassified")
                        raise RuntimeError(f"request declined ({row['status']}, {category})")
                    raise RuntimeError("no mouse-down received")
                if down == "down":
                    message = lines.get(timeout=2).split()
                elif not conn and down.startswith("hit "):
                    row["callback_without_mouse_down"] = True
                    message = down.split()
                else:
                    raise RuntimeError("unexpected input before press")
                if message[0] != "hit":
                    row["miss"] = message[0] == "miss"
                    raise RuntimeError("incorrect or missing button callback")
                row.update(hit_ms=float(message[1]), since_start_ms=float(message[2]),
                           drift=message[3] == "1")
                if lines.get(timeout=2) != f"ready {len(rows)}":
                    raise RuntimeError("unexpected callback count")
                if conn and (not row["live"] or row["status"] != 200):
                    raise RuntimeError("dispatch and callback disagree")
                if conn and row["drift"]:
                    raise RuntimeError("physical cursor changed during background run")
                emit(row)
                if seconds and row["since_start_ms"] >= seconds * 1000:
                    break
            duration = (time.monotonic() - started) * 1000
            if conn:
                try:
                    lines.get(timeout=0.15)
                except queue.Empty:
                    pass
                else:
                    raise RuntimeError("unexpected extra callback or input")
        except (queue.Empty, OSError, http.client.HTTPException, RuntimeError, ValueError) as error:
            reason = str(error) or type(error).__name__
            if rows:
                emit({"failed_attempt": rows[-1]})
    report = summary(rows, seconds, reason)
    report.update(timed_ms=duration, load_after=os.getloadavg())
    emit({"summary": report})
    return 0 if report["completed"] else 1


def run(args, root):
    # Path("./slipstream") loses the slash. Hash and launch the same absolute
    # file so the subprocess cannot pick a different engine from PATH.
    engine_path = None
    if not args.manual:
        engine_path = args.engine.resolve(strict=True)
        if not engine_path.is_file() or not os.access(engine_path, os.X_OK):
            raise ValueError("--engine must point to an executable file")
    # Restrict both providers to a deliberately unavailable loopback endpoint.
    # Never load saved settings, provider keys, dialogue, or mission databases.
    env = {k: os.environ[k] for k in ("PATH", "HOME", "LANG", "USER", "DEVELOPER_DIR")
           if k in os.environ}
    env.update(SLIPSTREAM_APPDATA_ROOT=str(root), TMPDIR=str(root),
               SLIPSTREAM_SECRETS_DIR=str(root), SLIPSTREAM_MISSIONS_DB=str(root / "bench.sqlite"),
               CLANG_MODULE_CACHE_PATH=str(root.parent / "clang-cache"))
    disabled = "http://127.0.0.1:1/v1"
    (root / "credentials.json").write_text(json.dumps({
        "selected_envelope": "local", "local_server_url": disabled,
        "system1_mode": "api", "system1_base_url": disabled, "system1_enabled": True,
    }))
    board = root / ("Cue" + secrets.token_hex(5))
    source = Path(__file__).with_name(
        "BrowserBoard.swift" if args.case in {"web", "web-surface"} else "ResponseBoard.swift")
    compiler = ["swiftc", "-O", "-module-cache-path", root.parent / "swift-cache", "-o"]
    subprocess.run([*compiler, board, source], env=env, check=True)
    entry = {}
    if args.command_bar:
        shell = Path(__file__).with_name("Bar.swift")
        host = root / "IsolatedBar"
        subprocess.run([*compiler, host, shell], env=env, check=True)
        entry = {"entry": BAR_ENTRY, "shell_sha256": hashlib.sha256(shell.read_bytes()).hexdigest()}
    emit({"case": args.case, "cue": args.cue, "seed": args.seed, "count": args.count, "seconds": args.seconds,
          "driver": "external" if args.manual else "Slipstream",
          "board_sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
          "engine_sha256": hashlib.sha256(engine_path.read_bytes()).hexdigest() if engine_path else None,
          "macos": platform.mac_ver()[0], "arch": platform.machine(),
          "logical_cpus": os.cpu_count(), "load_before": os.getloadavg(), **entry})
    if args.manual:
        return trial(args, board, env, None, None)
    with child([engine_path, "serve", "--port", "0"], env) as (engine, lines):
        line = lines.get(timeout=15)
        match = re.fullmatch(r"Slipstream local IPC listening on http://127\.0\.0\.1:(\d+)", line)
        if not match:
            raise RuntimeError("could not verify temporary engine address")
        if args.command_bar:
            with child([host, match[1], board.name], env, stdin=subprocess.PIPE) as (panel, replies):
                bar = CommandBar(panel, replies, board.name)
                return trial(args, board, env, bar, engine)
        conn = http.client.HTTPConnection("127.0.0.1", int(match[1]), timeout=12)
        with contextlib.closing(conn):
            return trial(args, board, env, conn, engine)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--engine", type=Path, help="path to the release slipstream binary")
    mode.add_argument("--manual", action="store_true", help="show board only, for external input")
    parser.add_argument("--command-bar", action="store_true",
                        help="submit the visual square command in an isolated, visible WKWebView")
    length = parser.add_mutually_exclusive_group()
    length.add_argument("--count", type=int)
    length.add_argument("--seconds", type=int)
    parser.add_argument("--cue", choices=("label", "visual"), default="label")
    parser.add_argument("--seed", type=int, default=1593)
    parser.add_argument("--case", choices=("standard", "moving", "palette", "window", "dense", "icon",
                                          "web", "grid", "surface", "web-surface", "free", "square-window", *STOP_CASES),
                        default="standard")
    args = parser.parse_args()
    if args.command_bar and (args.manual or args.case not in BAR_CASES or (args.seconds or 0) > 60):
        parser.error("--command-bar requires --engine, a visual square case and at most 60 seconds")
    if args.case in {"palette", "grid", *SQUARE_CASES} and args.cue != "visual":
        parser.error(f"the {args.case} case requires --cue visual")
    if args.case in STOP_CASES:
        if args.manual or args.count is not None or args.seconds is not None or (args.cue != "visual" and
                                                        args.case not in ("disabled", "duplicate", "overlap")):
            parser.error("stop cases require --engine, no duration/count and an applicable cue")
        args.count = 2 if args.case in REPEAT_STOPS else 1
    if args.count is None and args.seconds is None:
        args.count = 30
    if (args.seconds is not None and args.seconds <= 0 or
            args.count is not None and args.count <= 0 or not 0 <= args.seed < 2**64):
        parser.error("use a positive duration or count and an unsigned 64-bit seed")
    if sys.platform != "darwin" or not os.getenv("SLIPSTREAM_APPDATA_ROOT"):
        parser.error("requires macOS and an explicit SLIPSTREAM_APPDATA_ROOT for scratch data")
    scratch = Path(os.environ["SLIPSTREAM_APPDATA_ROOT"]) / "response-benchmark"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=scratch) as tmp:
        return run(args, Path(tmp))


if __name__ == "__main__":
    sys.exit(main())
