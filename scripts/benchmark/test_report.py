"""Exercise the measurement rules without a display or OS permissions."""

import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

from macos import BAR_ENTRY, STOP_CASES, CommandBar, command, intended_stop, run, summary
from report import audit, evaluate


class ReportTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)

    @patch("macos.subprocess.run")
    @patch("macos.emit")
    @patch("macos.child")
    def test_relative_engine_is_the_file_hashed_and_launched(self, child, emit, compiler):
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(self.root)
        shadow = self.root / "bin"
        shadow.mkdir()
        selected = Path("./slipstream")
        for file, content in [(selected, b"selected"), (shadow / "slipstream", b"other")]:
            file.write_bytes(content)
            file.chmod(0o700)
        args = Mock(engine=selected, manual=False, command_bar=False, case="standard",
                    cue="visual", seed=1, seconds=60, count=None)
        child.side_effect = RuntimeError("intercepted launch")
        with patch.dict(os.environ, {"PATH": str(shadow)}), self.assertRaisesRegex(RuntimeError, "intercepted"):
            run(args, self.root)
        self.assertEqual(child.call_args.args[0][0], selected.resolve())
        self.assertEqual(emit.call_args.args[0]["engine_sha256"], hashlib.sha256(b"selected").hexdigest())
        compiler.assert_called_once()

        selected.chmod(0o600)
        for invalid in [selected, shadow, self.root / "missing"]:
            args.engine = invalid
            with self.assertRaises((OSError, ValueError)):
                run(args, self.root)
        compiler.assert_called_once()
        child.assert_called_once()

    def test_system_stops_do_not_count_as_button_refusals_or_expose_details(self):
        for status, response, expected in [
            (400, {"error": "Secure Input is active. Private detail"}, "secure-input-active"),
            (400, {"error": "Accessibility provider timed out"}, "accessibility-unavailable"),
            (400, {"error": "Screen Recording permission is required to see this window."}, "screen-permission"),
            (400, {"error": "Slipstream could not capture the window."}, "capture-unavailable"),
            (400, {"error": "Slipstream could not read the window controls."}, "accessibility-unavailable"),
            (400, {"error": "The window controls could not be fully verified."}, "incomplete-snapshot"),
            (200, {"needs_permission": "Private detail"}, "permission"),
            (200, {"summary": "Confirmation required: Private detail"}, "confirmation"),
            (200, {"summary": "Stopped: Private detail"}, "halted"),
        ]:
            conn = Mock()
            conn.getresponse.return_value.status = status
            conn.getresponse.return_value.read.return_value = json.dumps(response).encode()
            row = {}
            command(conn, "Test", "visual", row)
            self.assertEqual(row["refusal"], expected)
            self.assertFalse(row["live"])
            self.assertNotIn("Private detail", json.dumps(row))
            for case in STOP_CASES:
                for cue in ["visual", "label"]:
                    self.assertFalse(intended_stop(case, cue, row))

    def test_only_the_expected_non_dispatch_counts_as_a_refusal(self):
        for case, cue, refusal in [
            ("duplicate", "label", "control-ambiguous"),
            ("disabled", "visual", "visual-unverified"),
            ("secure", "visual", "protected-field"),
            ("square-secure", "visual", "protected-field"),
            ("square-duplicate", "visual", "visual-unverified"),
            ("over-budget", "visual", "scan-limit"),
        ]:
            row = dict(status=400, live=False, refusal=refusal)
            self.assertTrue(intended_stop(case, cue, row))
            self.assertFalse(intended_stop(case, cue, {**row, "live": True}))
            self.assertFalse(intended_stop(case, cue, {**row, "status": 500}))
            self.assertFalse(intended_stop(case, cue, {**row, "refusal": "unverified-target"}))
            if case in {"secure", "square-secure", "over-budget"}:
                self.assertFalse(intended_stop(case, cue, {**row, "refusal": "visual-unverified"}))

    def test_palette_only_tells_the_engine_which_colour_to_find(self):
        conn = Mock()
        conn.getresponse.return_value.status = 200
        conn.getresponse.return_value.read.return_value = b'{"executed_live": true}'
        for i, colour in enumerate(("red", "orange", "yellow", "green", "blue", "purple", "red"), 1):
            row = {"attempt": i}
            command(conn, "Test", "visual", row, case="palette")
            self.assertEqual(row["colour"], colour)
            self.assertEqual(json.loads(conn.request.call_args.args[2]), {
                "prompt": f"Click the {colour} button", "target": "Test", "mode": "background",
            })

    def test_blue_grid_request_contains_no_target_hint(self):
        conn = Mock()
        conn.getresponse.return_value.status = 200
        conn.getresponse.return_value.read.return_value = b'{"executed_live": true}'
        for i in (1, 12, 257):
            row = {"attempt": i}
            command(conn, "Test", "visual", row, case="grid")
            self.assertEqual(row["colour"], "blue")
            self.assertEqual(json.loads(conn.request.call_args.args[2]), {
                "prompt": "Click the blue button", "target": "Test", "mode": "background",
            })

    def test_square_command_never_supplies_location_shape_size_or_labels(self):
        conn = Mock()
        conn.getresponse.return_value.status = 200
        conn.getresponse.return_value.read.return_value = b"{}"
        for case in ("free", "surface", "web-surface", "square-window", "square-disabled", "square-empty"):
            row = {"attempt": 47}
            command(conn, "Test", "visual", row, case=case)
            self.assertEqual(row["colour"], "blue")
            self.assertEqual(json.loads(conn.request.call_args.args[2]), {
                "target": "Test", "prompt": "Click the blue square", "mode": "background"
            })

    def test_repeat_requires_a_live_first_hit_then_the_specific_no_effect_stop(self):
        conn = Mock()
        conn.getresponse.return_value.status = 200
        conn.getresponse.return_value.read.return_value = json.dumps({
            "summary": "Stopped: Paused · That action had no visible effect.",
            "executed_live": False
        }).encode()
        row = {"attempt": 2}
        command(conn, "Test", "visual", row, case="square-still")
        for case in ("square-still", "square-jitter"):
            self.assertTrue(intended_stop(case, "visual", row))
            for bad in [{"attempt": 1}, {"refusal": "halted"}, {"live": True}, {"status": 400}]:
                self.assertFalse(intended_stop(case, "visual", {**row, **bad}))

    def test_bar_distinguishes_refusal_from_losing_the_visible_host(self):
        for cause in ("capture-unavailable", "target-changed", "screen-permission",
                      "halted", "unchanged", "confirmation", "unclassified"):
            process, lines = Mock(), Mock()
            lines.get.side_effect = ["ready", json.dumps({
                "status": 400, "executed_live": False, "refusal": cause,
                "error": "Private detail", "summary": "Private detail",
                "gear_used": "Private detail", "telemetry": {"hidden": "Private detail"}
            })]
            row = {"attempt": 1}
            command(CommandBar(process, lines, "Isolated"), "Isolated", "visual", row, case="surface")
            self.assertFalse(row["live"])
            self.assertEqual(row["refusal"], cause)
            self.assertNotIn("Private detail", json.dumps(row))
        process, lines = Mock(), Mock()
        lines.get.side_effect = ["ready", "exited"]
        process.wait.return_value = 12
        with self.assertRaisesRegex(RuntimeError, "no longer visible"):
            command(CommandBar(process, lines, "Isolated"), "Isolated", "visual",
                    {"attempt": 1}, case="surface")

    def test_bar_never_accepts_contradictory_or_unbounded_refusal_receipts(self):
        for bad in ({"refusal": "private context"}, {"status": 200, "executed_live": True},
                    {"executed_live": True}, {"status": 200.5}, {"status": False},
                    {"refusal": ["halted"]}, {"status": 400, "executed_live": None}):
            process, lines = Mock(), Mock()
            lines.get.side_effect = ["ready", json.dumps({
                "status": 400, "executed_live": False, "refusal": "halted", **bad
            })]
            with self.assertRaisesRegex(RuntimeError, "invalid command bar receipt"):
                command(CommandBar(process, lines, "Isolated"), "Isolated", "visual",
                        {"attempt": 1}, case="surface")

    def test_bar_only_sends_a_fixed_visual_cue_to_the_selected_window(self):
        process, lines = Mock(), Mock()
        lines.get.side_effect = ["ready", json.dumps({"status": 200, "executed_live": True})]
        bar = CommandBar(process, lines, "Isolated")
        for name, cue, case in [("Other", "visual", "surface"), ("Isolated", "visual", "grid"),
                                ("Isolated", "label", "standard")]:
            with self.assertRaises(RuntimeError):
                command(bar, name, cue, {}, case=case)
        process.stdin.write.assert_not_called()
        row = {}
        command(bar, "Isolated", "visual", row, case="surface")
        process.stdin.write.assert_called_once_with("visual\n")
        self.assertTrue(row["live"])

    def bar_minute(self, seed, *, use_bar=True, shell="c" * 64):
        metadata = dict(entry=BAR_ENTRY, shell_sha256=shell) if use_bar else {}
        path = self.run_file(seed, case="surface", **metadata)
        records = [json.loads(line) for line in path.read_text().splitlines()]
        for row in records[1:-1]:
            row.update(colour="blue", route="Gear 1 · Visual button")
            if use_bar:
                row.update(http_ms=149, stages=dict(bar_submit_ms=1, bar_request_ms=148,
                                                  bar_parse_ms=0, bar_completed_ms=1))
        records[-1]["summary"]["timed_ms"] = 60_000
        self.save(path, records)
        return path

    def test_command_bar_minutes_require_the_same_entry_and_host(self):
        runs = [self.bar_minute(i) for i in range(3)]
        self.assertEqual(evaluate(runs, None)["entry"], BAR_ENTRY)
        direct = self.bar_minute(4, use_bar=False)
        alternate = self.bar_minute(5, shell="d" * 64)
        for other in [direct, alternate]:
            with self.assertRaises(ValueError):
                evaluate([*runs[:2], other], None)
        against = [self.run_file(i, driver="external", ms=200, count=300, case="surface")
                   for i in range(3)]
        self.assertTrue(evaluate(runs, against)["passed"])

    def test_direct_and_external_logs_cannot_reuse_command_bar_receipts(self):
        path = self.bar_minute(11)
        data = list(map(json.loads, path.read_text().splitlines()))
        data[0].pop("shell_sha256")
        data[0].pop("entry")
        for row in data[1:-1]:
            row.pop("stages")
        self.save(path, data)
        with self.assertRaises(ValueError):
            audit(path, "Slipstream")
        data[0].update(driver="external", engine_sha256=None)
        self.save(path, data)
        with self.assertRaises(ValueError):
            audit(path, "external")
        direct = self.run_file(12)
        data = list(map(json.loads, direct.read_text().splitlines()))
        data[1]["stages"]["submit_to_first_action_ms"] = -1
        self.save(direct, data)
        with self.assertRaises(ValueError):
            audit(direct, "Slipstream")
        path = self.run_file(13, driver="external", engine_sha256="d" * 64)
        with self.assertRaises(ValueError):
            audit(path, "external")

    def test_bar_receipts_cannot_lose_identity_or_timing(self):
        path = self.bar_minute(9)
        original = path.read_text().splitlines()
        for change in [
            lambda header, row: header.pop("shell_sha256"),
            lambda header, row: header.update(shell_sha256=""),
            lambda header, row: (header.pop("entry"), header.pop("shell_sha256")),
            lambda header, row: header.update(entry="unknown"),
            lambda header, row: row.pop("stages"),
            lambda header, row: row["stages"].pop("bar_parse_ms"),
            lambda header, row: row["stages"].update(bar_submit_ms=True),
            lambda header, row: row["stages"].update(bar_request_ms=float("nan")),
            lambda header, row: row["stages"].update(bar_completed_ms=-1),
            lambda header, row: row.update(http_ms=1),
            lambda header, row: row.update(http_ms=60_000),
        ]:
            data = list(map(json.loads, original))
            change(data[0], data[1])
            self.save(path, data)
            with self.assertRaises(ValueError):
                audit(path, "Slipstream")

    def test_routes_match_the_cue_on_every_callback(self):
        exact, visual = "Gear 1 · Exact control", "Gear 1 · Visual button"
        for cue, wrong in [("visual", exact), ("label", visual)]:
            path = self.run_file(14, cue=cue, ms=149, count=403)
            data = list(map(json.loads, path.read_text().splitlines()))
            self.assertEqual(audit(path, "Slipstream")[1]["in_time"], 402)
            # A late callback still belongs to the same run.
            data[-2]["route"] = wrong
            self.save(path, data)
            with self.assertRaisesRegex(ValueError, "route"):
                audit(path, "Slipstream")
            data[-2].pop("route")
            self.save(path, data)
            with self.assertRaisesRegex(ValueError, "route"):
                audit(path, "Slipstream")

        paths = [self.run_file(i, cue="label") for i in range(3)]
        external = [self.run_file(i, driver="external", cue="label", ms=200, count=300) for i in range(3)]
        self.assertTrue(evaluate(paths, external)["passed"])
        for path in paths:
            data = list(map(json.loads, path.read_text().splitlines()))
            data[0]["cue"] = "visual"
            self.save(path, data)
        with self.assertRaisesRegex(ValueError, "route"):
            evaluate(paths, None)

    def test_blue_receipts_keep_their_route_and_colour(self):
        for bar in (False, True):
            path = self.bar_minute(15, use_bar=bar)
            data = list(map(json.loads, path.read_text().splitlines()))
            data[2]["route"] = "Gear 1 · Visual button (rechecked)"
            data[-1]["summary"]["rechecked"] = 1
            self.save(path, data)
            self.assertEqual(audit(path, "Slipstream")[1]["in_time"], 400)
            original = path.read_text()
            for route in (None, "Gear 1 · Exact control"):
                if route is None:
                    data[1].pop("route")
                else:
                    data[1]["route"] = route
                self.save(path, data)
                with self.assertRaisesRegex(ValueError, "route"):
                    audit(path, "Slipstream")
            path.write_text(original.replace('"route":', '"route":"Gear 1 · Exact control","route":', 1))
            with self.assertRaisesRegex(ValueError, "duplicate JSON"):
                audit(path, "Slipstream")
            if not bar:
                data = list(map(json.loads, original.splitlines()))
                data[0]["case"] = "standard"
                self.save(path, data)
                with self.assertRaisesRegex(ValueError, "colour"):
                    audit(path, "Slipstream")

    def test_blue_grid_compares_full_minutes_with_the_final_demo_card(self):
        def minute(seed, ms=160, count=350, case="grid"):
            path = self.run_file(seed, ms=ms, count=count, case=case)
            data = list(map(json.loads, path.read_text().splitlines()))
            for row in data[1:-1]:
                row["colour"] = "blue"
                row["route"] = "Gear 1 · Visual button"
            data[-1]["summary"]["timed_ms"] = 60_000
            self.save(path, data)
            return path

        runs = [minute(i) for i in range(3)]
        result = evaluate(runs, None)
        self.assertTrue(result["passed"])
        self.assertIn("demo", result["comparison"])
        drawn = [minute(i, case="surface") for i in (23, 24, 25)]
        self.assertIn("one custom-drawn button", evaluate(drawn, None)["comparison"])
        browser = [minute(i, case="web-surface") for i in (30, 31, 32)]
        self.assertIn("HTML canvas", evaluate(browser, None)["comparison"])
        data = list(map(json.loads, browser[0].read_text().splitlines()))
        data[2]["route"] = "other planner"
        self.save(browser[0], data)
        with self.assertRaises(ValueError):
            evaluate(browser, None)
        with self.assertRaises(ValueError):
            evaluate(runs[:2] + drawn[2:], None)
        with self.assertRaises(ValueError):
            evaluate([minute(i, case="free") for i in (13, 14, 15)], None)
        for ms, count in [(178, 330), (160, 322)]:
            self.assertFalse(evaluate(runs[:2] + [minute(9, ms, count)], None)["passed"])
        for extra in ({"case": "grid"}, {"case": "grid", "cue": "label"}, {"case": "standard"}):
            with self.assertRaises(ValueError):
                evaluate(runs[:2] + [self.run_file(7, **extra)], None)

    def run_file(self, seed, *, driver="Slipstream", ms=150, count=400, **extra):
        meta = dict(seed=seed, cue="visual", driver=driver, case="standard",
                    seconds=60, count=None, board_sha256="a" * 64, logical_cpus=8,
                    macos="14.1", arch="arm64",
                    engine_sha256="b" * 64 if driver == "Slipstream" else None)
        meta.update(extra)
        rows = [dict(attempt=i, hit_ms=ms, since_start_ms=i * ms, drift=False)
                for i in range(1, count + 1)]
        if driver == "Slipstream":
            for row in rows:
                row["route"] = "Gear 1 · Exact control" if meta["cue"] == "label" else "Gear 1 · Visual button"
                row.update(status=200, live=True, stages={
                    "submit_to_first_action_ms": ms * 0.9,
                    "first_action_dispatch_ms": 1,
                    "injected_to_completed_ms": 3,
                })
        records = [meta, *rows, {"summary": summary(rows, meta["seconds"], None)}]
        path = self.root / f"{driver}-{seed}.jsonl"
        self.save(path, records)
        return path

    @staticmethod
    def save(path, records):
        path.write_text("".join(json.dumps(record) + "\n" for record in records))

    def test_cutoff_includes_exact_end_and_excludes_late_passes(self):
        path = self.run_file(1, ms=149, count=403)
        _, result = audit(path, "Slipstream")
        self.assertEqual((result["confirmed"], result["clicks_in_one_minute"]), (403, 402))
        path = self.run_file(2, count=400)
        self.assertEqual(audit(path, "Slipstream")[1]["in_time"], 400)

    def test_short_interrupted_and_inconsistent_runs_fail(self):
        with self.assertRaises(ValueError):
            audit(self.run_file(1, seconds=5), "Slipstream")
        with self.assertRaises(ValueError):
            audit(self.run_file(1, count=20), "Slipstream")
        for i, mutation in [
            (0, {"seconds": None}), (1, {"attempt": 2}), (1, {"drift": True}),
            (2, {"live": False}), (2, {"status": 400}), (2, {"since_start_ms": 100}),
            (3, {"miss": True}), (4, {"hit_ms": 150.2}), (4, {"hit_ms": float("nan")}),
            (-1, {"summary": {"completed": False}}),
        ]:
            path = self.run_file(1, count=400)
            records = [json.loads(line) for line in path.read_text().splitlines()]
            records[i].update(mutation)
            self.save(path, records)
            with self.subTest(i=i, mutation=mutation), self.assertRaises(ValueError):
                audit(path, "Slipstream")

    def test_independent_runs_and_all_targets_are_required(self):
        paths = [self.run_file(i, count=400) for i in range(3)]
        self.assertTrue(evaluate(paths, None)["passed"])
        for other in (paths[:2], [paths[0]] * 3,
                      [*paths[:2], self.run_file(4, count=400, engine_sha256="c" * 64)],
                      [*paths[:2], self.run_file(5, count=400, cue="label")]):
            with self.assertRaises(ValueError):
                evaluate(other, None)
        # A good median across seeds cannot hide one slow run.
        self.assertFalse(evaluate([*paths[:2], self.run_file(3, ms=180, count=334)], None)["passed"])

    def test_pooled_minutes_weight_clicks_and_keep_secondary_runs_separate(self):
        paths = [self.run_file(1, ms=149, count=403, case="web"),
                 self.run_file(2, ms=200, count=300, case="web")]
        description = evaluate(paths, None, describe_only=True)
        self.assertIsNone(description["comparison"])
        self.assertNotIn("passed", description)
        pooled = description["pooled"]
        self.assertEqual((pooled["in_time"], pooled["late"]), (702, 1))
        self.assertEqual(pooled["correct_per_minute"], 351)
        self.assertAlmostEqual(pooled["mean_ms"], (402 * 149 + 300 * 200) / 702)
        self.assertEqual((pooled["median_ms"], pooled["p95_ms"]), (149, 200))
        paths.append(self.run_file(3, count=400, case="web"))
        with self.assertRaises(ValueError):
            evaluate(paths, None)
        with self.assertRaises(ValueError):
            evaluate([*paths, self.run_file(4, count=400, case="moving")],
                     None, describe_only=True)

    def test_external_requires_matching_workload_and_better_results(self):
        paths = [self.run_file(i, count=400) for i in range(3)]
        external = [self.run_file(i, driver="external", count=400) for i in range(3)]
        self.assertFalse(evaluate(paths, external)["passed"])
        for field, value in [("cue", "label"), ("case", "dense"), ("board_sha256", "c" * 64)]:
            with self.assertRaises(ValueError):
                evaluate(paths, [self.run_file(i, driver="external", count=400, **{field: value})
                                 for i in range(3)])
        external = [self.run_file(i, driver="external", count=300, ms=200) for i in range(3)]
        self.assertTrue(evaluate(paths, external)["passed"])
        with self.assertRaises(ValueError):
            evaluate(paths, external[:-1])

    def test_provenance_cannot_be_stripped_across_all_runs(self):
        for driver in ["Slipstream", "external"]:
            fields = ["arch", "macos", "logical_cpus", "board_sha256"]
            if driver == "Slipstream":
                fields.append("engine_sha256")
            for field in fields:
                with self.subTest(driver=driver, field=field), self.assertRaises(ValueError):
                    audit(self.run_file(1, driver=driver, **{field: None}), driver)


if __name__ == "__main__":
    unittest.main()
