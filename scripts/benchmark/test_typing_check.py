"""Exercise the typing verdict without sending events or opening a window."""

from contextlib import nullcontext
import json
import os
from pathlib import Path
import queue
import tempfile
import unittest
from unittest.mock import Mock, patch

from typing_check import CASES, NO_FIELD, UNCONFIRMED, Stopped, classify, isolated_env, message, score, trial


class TypingCheckTests(unittest.TestCase):
    def live(self, name):
        return {"model_used": "Local accelerator", "executed_live": True,
                "dsl_plan": ["release all", f'text "{CASES[name].text}"']}

    def test_success_requires_both_the_exact_plan_and_the_field(self):
        case = CASES["window"]
        response = self.live("window")
        reply = classify(case, 200, response)
        self.assertTrue(score(case, reply, "receipt 1 1 exact")["pass"])
        for message_text in ("receipt 1 0 empty", "receipt 2 1 exact", "receipt 1 2 exact",
                             "receipt 1 1 prefix", "receipt 1 1 rewritten"):
            self.assertFalse(score(case, reply, message_text)["pass"])
        for changed in ({"executed_live": False}, {"model_used": "Remote"}, {"dsl_plan": []},
                        {"needs_permission": "accessibility"}, {"error": "private"}):
            reply = classify(case, 200, {**response, **changed})
            self.assertFalse(score(case, reply, "receipt 1 1 exact")["pass"])

    def test_no_field_requires_the_exact_rejection_without_a_key(self):
        case = CASES["panel"]
        reply = classify(case, 400, {"error": NO_FIELD})
        self.assertTrue(score(case, reply, "receipt 0 0 empty")["pass"])
        self.assertFalse(score(case, reply, "receipt 1 0 empty")["pass"])
        for status, data in [(200, {"error": NO_FIELD}), (400, {"error": UNCONFIRMED}),
                             (400, {"error": NO_FIELD, "executed_live": True}),
                             (400, {"error": "private"}), (503, {})]:
            verdict = score(case, classify(case, status, data), "receipt 0 0 empty")
            self.assertFalse(verdict["pass"])
            self.assertNotIn("private", json.dumps(verdict))

    def test_ignored_or_changed_input_cannot_be_replayed_or_claimed_as_success(self):
        for name, receipt in [("drop", "receipt 1 0 empty"), ("dropafter", "receipt 2 1 prefix"),
                              ("switch", "receipt 1 1 prefix"), ("relabel", "receipt 1 1 prefix"),
                              ("transform", "receipt 1 1 rewritten")]:
            case = CASES[name]
            reply = classify(case, 400, {"error": UNCONFIRMED})
            self.assertTrue(score(case, reply, receipt)["pass"])
            self.assertFalse(score(case, reply, "receipt 3 1 prefix")["pass"])
            self.assertFalse(score(case, classify(case, 200, self.live(name)), receipt)["pass"])

    def test_untrusted_output_cannot_inject_logs_or_count_as_a_receipt(self):
        events = queue.Queue()
        for line, reason in [("stop pointer", "pointer"), ("stop wrong_field", "wrong_field"),
                             ("stop private", "fixture_not_ready")]:
            events.put(line)
            with self.assertRaisesRegex(Stopped, f"^{reason}$"):
                message(events, "armed")
        with self.assertRaisesRegex(Stopped, "^invalid_receipt$"):
            score(CASES["web"], "live", "receipt 1 1 exact private")

    def test_shell_credentials_and_saved_state_are_excluded(self):
        with patch.dict(os.environ, {"OPENAI_API_KEY": "private", "SLIPSTREAM_APPDATA_ROOT": "/saved",
                                     "SLIPSTREAM_SECRETS_DIR": "/saved", "ALL_PROXY": "private"}):
            env = isolated_env(Path("/scratch/test"))
        self.assertEqual(env["SLIPSTREAM_SECRETS_DIR"], "/scratch/test")
        self.assertEqual(env["SLIPSTREAM_APPDATA_ROOT"], "/scratch/test")
        self.assertNotIn("OPENAI_API_KEY", env)
        self.assertNotIn("ALL_PROXY", env)

    @patch("typing_check.http.client.HTTPConnection")
    @patch("typing_check.child")
    def test_trial_only_targets_its_own_fixture_once(self, child, connection):
        fixture, server, events, lines = Mock(pid=321), Mock(), Mock(), Mock()
        fixture.poll.return_value = server.poll.return_value = None
        lines.get.return_value = "Slipstream local IPC listening on http://127.0.0.1:12345"
        events.empty.return_value = True
        events.get.side_effect = ["ready 321", "armed", queue.Empty, "receipt 1 1 exact"]
        child.side_effect = [nullcontext((fixture, events)), nullcontext((server, lines))]
        answer = connection.return_value.getresponse.return_value
        answer.status = 200
        answer.read.return_value = json.dumps(self.live("window"))
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            board = root / "TestBoard"
            board.touch()
            row = trial(root / "engine", board, root, "window")
            self.assertTrue(row["pass"])
            self.assertNotIn(CASES["window"].text, json.dumps(row))
            self.assertFalse(json.loads((root / "credentials.json").read_text())["system1_enabled"])
        connection.assert_called_once_with("127.0.0.1", 12345, timeout=10)
        request = connection.return_value.request
        request.assert_called_once()
        target = child.call_args_list[0].args[0][0].name
        self.assertEqual(json.loads(request.call_args.args[2]), {
            "target": target, "prompt": "Type " + CASES["window"].text, "mode": "background",
        })


if __name__ == "__main__":
    unittest.main()
