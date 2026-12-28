#!/usr/bin/env python3
"""Audit repeated one-minute runs of the Mac response board."""

import argparse
import json
import math
from pathlib import Path
import statistics
import sys

from macos import BAR_CASES, BAR_ENTRY, PALETTE, SQUARE_CASES, summary

CUE_ROUTES = {
    "visual": ("Gear 1 · Visual button", "Gear 1 · Visual button (rechecked)"),
    "label": ("Gear 1 · Exact control",),
}


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def unique_fields(pairs):
    # The default JSON decoder silently keeps the last of two conflicting routes.
    fields = dict(pairs)
    require(len(fields) == len(pairs), "duplicate JSON field")
    return fields


def check_bar_receipt(row):
    stages = row.get("stages")
    require(isinstance(stages, dict) and set(stages) == {
        "bar_submit_ms", "bar_request_ms", "bar_parse_ms", "bar_completed_ms"
    }, "missing bar timing")
    elapsed = row.get("http_ms")
    require(all(type(ms) in (int, float) and math.isfinite(ms) and ms >= 0
                for ms in [elapsed, *stages.values()]), "invalid bar timing")
    # WebKit rounds performance.now(). The sum comes from differences of
    # successive timestamps, so rounding at the internal boundaries cancels.
    require(elapsed > 0 and stages["bar_request_ms"] > 0
            and sum(stages.values()) <= elapsed + 2, "inconsistent bar timing")


def audit(path, driver, *, samples=None):
    with path.open() as source:
        records = [json.loads(line, object_pairs_hook=unique_fields) for line in source]
    require(len(records) >= 3 and all(isinstance(r, dict) for r in records), "missing run data")
    header, *rows, trailer = records
    require(header["driver"] == driver, "wrong driver")
    fields = ["board_sha256"]
    if driver == "Slipstream":
        fields.append("engine_sha256")
    else:
        require(driver == "external" and header.get("engine_sha256") is None,
                "external run contains engine identity")
    via_bar = "entry" in header or "shell_sha256" in header
    if via_bar:
        require(driver == "Slipstream" and header.get("entry") == BAR_ENTRY
                and header["case"] in BAR_CASES, "unexpected input method")
        fields.append("shell_sha256")
    for field in fields:
        value = header.get(field)
        require(isinstance(value, str) and len(value) == 64
                and all(ch in "0123456789abcdef" for ch in value), f"invalid {field}")
    require(type(header.get("logical_cpus")) is int and header["logical_cpus"] > 0
            and all(isinstance(header.get(k), str) and header[k].strip() for k in ["macos", "arch"]),
            "missing machine details")
    require(header["seconds"] == 60 and header["count"] is None, "requires a full minute")
    require(header["cue"] in CUE_ROUTES, "unknown cue")
    if header["case"] in {"grid", *SQUARE_CASES}:
        require(header["cue"] == "visual", "blue target requires a visual cue")
    claimed = trailer["summary"]
    require(claimed["completed"] is True, claimed.get("failure") or "incomplete run")
    previous = 0
    for i, row in enumerate(rows, 1):
        require(type(row.get("attempt")) is int and row["attempt"] == i,
                "missing, duplicate or failed attempt")
        require(not row.get("miss") and not row.get("refusal"), "miss or refusal")
        if driver == "Slipstream":
            if via_bar:
                check_bar_receipt(row)
            else:
                stages = row.get("stages")
                require(isinstance(stages, dict) and not any(k.startswith("bar_") for k in stages),
                        "missing engine timing or bar identity")
                for key in ("first_action_dispatch_ms", "injected_to_completed_ms", "submit_to_first_action_ms"):
                    ms = stages.get(key)
                    require(type(ms) in (int, float) and math.isfinite(ms) and ms >= 0,
                            "invalid engine timing")
            require(row.get("route") in CUE_ROUTES[header["cue"]], "route does not match cue")
            if header["case"] in {"grid", *SQUARE_CASES}:
                require(row.get("colour") == "blue", "missing blue target cue")
            elif header["case"] == "palette":
                require(header["cue"] == "visual" and row.get("colour") == PALETTE[(i - 1) % len(PALETTE)],
                        "wrong colour sequence")
            else:
                require("colour" not in row, "unexpected colour for board")
            require(row["live"] is True and row["status"] == 200, "unverified dispatch")
            require(row["drift"] is False and not row.get("callback_without_mouse_down"),
                    "cursor movement or missing mouse-down")
        else:
            require(set(row) <= {"attempt", "hit_ms", "since_start_ms", "drift",
                                 "callback_without_mouse_down"}, "unexpected external dispatch fields")
        elapsed, latency = row["since_start_ms"], row["hit_ms"]
        require(type(elapsed) in (int, float) and type(latency) in (int, float)
                and math.isfinite(elapsed) and math.isfinite(latency) and 0 < latency
                and previous < elapsed and latency <= elapsed - previous + .01,
                "invalid board timing")
        require(previous < 60_000, "extra attempt after time limit")
        previous = elapsed
    # A request begun during the minute may arrive late. Count it as a
    # confirmed callback, but exclude it from all in-time statistics.
    measured = summary(rows, 60, None)
    require(measured["completed"], "no callbacks within a minute")
    for key, value in measured.items():
        require(claimed.get(key) == value, f"inconsistent {key}")
    timed_ms = claimed.get("timed_ms", 0)
    require(type(timed_ms) in (int, float) and math.isfinite(timed_ms)
            and (previous >= 60_000 or timed_ms >= 60_000),
            "no evidence the timer reached one minute")
    if via_bar:
        require(math.fsum(row["http_ms"] for row in rows) <= timed_ms + 2,
                "serial command bar requests exceed run duration")
    if samples is not None:
        samples.extend(row["hit_ms"] for row in rows if row["since_start_ms"] <= 60_000)
    return header, measured


def collect(paths, driver, *, samples=None):
    results = {}
    signature = None
    for path in paths:
        try:
            header, result = audit(path, driver, samples=samples)
            seed = header["seed"]
            require(type(seed) is int and 0 <= seed < 2**64, "invalid seed")
            require(seed not in results, "duplicate seed")
            setup = (header["case"], header["cue"], header.get("board_sha256"),
                     header.get("engine_sha256"), header.get("logical_cpus"),
                     header.get("macos"), header.get("arch"), header.get("entry"), header.get("shell_sha256"))
            require(signature is None or setup == signature, "different build, board, CPU count, input method or cue")
            signature = setup
            results[seed] = result
        except (OSError, TypeError, ValueError, KeyError, AttributeError, OverflowError) as error:
            raise ValueError(f"{path.name} — {error}") from error
    return signature, results


def describe(runs):
    # Pool the verified callbacks themselves. A mean of per-run means gives
    # each click in a slower run a different weight.
    samples = []
    settings, results = collect(runs, "Slipstream", samples=samples)
    require(results, "provide at least one full minute")
    samples.sort()
    pooled = {
        "minutes": len(results),
        "in_time": len(samples),
        "late": sum(row["confirmed"] - row["in_time"] for row in results.values()),
        "correct_per_minute": len(samples) / len(results),
        "mean_ms": statistics.mean(samples),
        "median_ms": statistics.median(samples),
        "p95_ms": samples[math.ceil(len(samples) * .95) - 1],
        "p99_ms": samples[math.ceil(len(samples) * .99) - 1],
        "max_ms": samples[-1],
    }
    return settings, results, pooled


def evaluate(runs, against, *, describe_only=False):
    settings, results, pooled = describe(runs)
    report = {"case": settings[0], "cue": settings[1], "pooled": pooled}
    if settings[7]:
        report.update(entry=settings[7], shell_sha256=settings[8])
    if describe_only:
        require(not against, "choose either description or comparison")
        return {**report, "comparison": None, "runs": results}
    require(len(results) >= 3, "provide at least three independent seeds")
    if against:
        other, reference = collect(against, "external")
        require(settings[:3] == other[:3] and settings[4:7] == other[4:7]
                and results.keys() == reference.keys(), "unpaired cases, builds or seeds")
        label = "external driver on the same board"
    elif settings[0] in {"grid", "surface", "web-surface"} and settings[1] == "visual":
        # Final 60 s scorecard in OpenAI's skydive-eval video. The smaller
        # green board retains the earlier project thresholds for continuity.
        reference = {seed: {"mean_ms": 178, "in_time": 322} for seed in results}
        kind = {"grid": "256 buttons", "surface": "one custom-drawn button",
                "web-surface": "HTML canvas inside one button"}[settings[0]]
        label = f"OpenAI demo figures only, independent blue grid ({kind})"
    else:
        require(settings[:2] == ("standard", "visual"), "project target uses the standard visual board")
        reference = {seed: {"mean_ms": 177, "in_time": 321} for seed in results}
        label = "project targets only"
    rows = []
    for seed, actual in results.items():
        target = reference[seed]
        rows.append({"seed": seed, "clicks": actual["in_time"], "mean_ms": actual["mean_ms"],
                     "p95_ms": actual["p95_ms"], "reference_clicks": target["in_time"],
                     "reference_mean_ms": target["mean_ms"],
                     "passed": actual["mean_ms"] < target["mean_ms"]
                     and actual["in_time"] > target["in_time"]})
    return {**report, "comparison": label,
            "passed": all(row["passed"] for row in rows), "runs": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs="+", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--against", nargs="+", type=Path, help="paired --manual logs from another driver")
    mode.add_argument("--describe", action="store_true", help="verify and pool full minutes without comparing")
    args = parser.parse_args()
    try:
        report = evaluate(args.runs, args.against, describe_only=args.describe)
    except ValueError as error:
        parser.error(str(error))
    print(json.dumps(report, indent=2, allow_nan=False))
    return 0 if args.describe or report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
