"""Tests for record.jq, the program measure.sh's record() turns a probe result
into a sample with: python3 -I test_record.py (run from vm/; needs jq).

What they pin: which copies are failed copies (counted, kept in the tables,
not a failed check) and which outcomes are failed checks."""
import json
import subprocess
import unittest
from pathlib import Path

JQ = Path(__file__).resolve().parent / "record.jq"
EXP = "ab" * 32
GOOD_STATE = {"counter": 5, "checksum": EXP, "instance": "i-1"}


def record(probe, vsum=EXP, extra=None):
    args = ["jq", "-cn", "--argjson", "r", json.dumps(probe), "--argjson", "x", json.dumps(extra or {}),
            "--arg", "kind", "copy", "--arg", "method", "microvm", "--arg", "build", "go",
            "--arg", "variant", "warm", "--argjson", "run", "1", "--argjson", "copy", "3",
            "--argjson", "wc", "5", "--arg", "wi", "i-1", "--arg", "exp", EXP, "--arg", "vsum", vsum,
            "--argjson", "vns", "2500000", "--argjson", "vt", "30", "-f", str(JQ)]
    return json.loads(subprocess.run(args, check=True, capture_output=True, text=True).stdout)


def answered(**over):
    return {"ok": True, "error": None, "body": GOOD_STATE, "first_response_ms": 230.0, "cmd_exit_ms": 12.0,
            "cmd_rc": 0, "first_response_from_cmd_start_ms": 230.0, "probe_start_ms": 0.0} | over


def no_answer(**over):
    # mftool probe at its deadline: the command exited 0, /state never answered 200.
    return {"ok": False, "error": "no 200 within 2m0s", "first_response_ms": None, "cmd_exit_ms": 15.0,
            "cmd_rc": 0, "probe_start_ms": 0.0} | over


class Record(unittest.TestCase):
    def test_a_correct_copy_is_neither_failed_nor_a_failed_check(self):
        s = record(answered())
        self.assertTrue(s["state_ok"])
        self.assertFalse(s["failed_copy"] or s["check_failed"])
        self.assertEqual(s["verify_ms"], 2.5)

    def test_no_state_answer_is_a_failed_copy_not_a_failed_check(self):
        s = record(no_answer(), vsum="timeout")
        self.assertTrue(s["no_state_answer"] and s["failed_copy"])
        self.assertFalse(s["wedged"] or s["check_failed"] or s["state_ok"])

    def test_no_state_answer_while_the_command_still_runs_is_a_failed_copy(self):
        # Probed during the restore, the command may not have exited at the deadline.
        s = record(no_answer(cmd_rc=None, cmd_exit_ms=None))
        self.assertTrue(s["failed_copy"])
        self.assertFalse(s["check_failed"])

    def test_no_state_answer_after_a_failed_restore_command_is_a_failed_check(self):
        s = record(no_answer(cmd_rc=1))
        self.assertFalse(s["failed_copy"])
        self.assertTrue(s["check_failed"])

    def test_a_restore_command_that_never_returned_is_a_failed_check(self):
        s = record({"ok": False, "error": "command did not return within 2m0s", "cmd_rc": None})
        self.assertFalse(s["failed_copy"])
        self.assertTrue(s["check_failed"])

    def test_the_right_state_then_no_verify_answer_is_a_wedged_failed_copy(self):
        s = record(answered(), vsum="timeout")
        self.assertTrue(s["wedged"] and s["failed_copy"] and s["state_ok"])
        self.assertFalse(s["no_state_answer"] or s["check_failed"])
        self.assertEqual(s["verify_timeout_s"], 30)

    def test_a_wrong_state_or_a_verify_error_is_a_failed_check(self):
        for s in (record(answered(body=GOOD_STATE | {"counter": 4})),
                  record(answered(body=GOOD_STATE | {"instance": "i-2"})),
                  record(answered(), vsum="error"),
                  record(answered(), vsum="cd" * 32)):
            self.assertFalse(s["failed_copy"])
            self.assertTrue(s["check_failed"])

    def test_a_negative_duration_is_a_failed_check_even_on_a_failed_copy(self):
        self.assertTrue(record(answered(first_response_ms=-1.0))["check_failed"])
        s = record(no_answer(probe_start_ms=-0.5))
        self.assertTrue(s["failed_copy"] and s["check_failed"])

    def test_the_extra_fields_are_merged_into_the_sample(self):
        s = record(answered(), extra={"probe_mode": "plain", "traced": False, "missing_readings": []})
        self.assertEqual((s["probe_mode"], s["traced"], s["missing_readings"]), ("plain", False, []))
        self.assertEqual(s["probe"]["first_response_from_cmd_start_ms"], 230.0)
        self.assertNotIn("body", s["probe"])


if __name__ == "__main__":
    unittest.main()
