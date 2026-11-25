"""Offline tests of guest/diffclass.py, the pair comparison.

  python3 -I tests/test_diffclass.py

The first four tests are bodies on which an earlier, word-guessing comparison named a
benign cause for a real data difference. Each must now be an unexplained difference
with no named cause.
"""
import json
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "guest"))
import diffclass  # noqa: E402


def resp(body, headers=(), status=200):
    if not isinstance(body, bytes):
        body = json.dumps(body).encode()
    return {"status": status, "headers": list(headers), "body": body}


def named(out):
    """Everything compare() names as a cause: varying headers and declared body parts."""
    return {"headers": out["headers"], "declared": sum(out["declared"])}


class NoGuessedCause(unittest.TestCase):
    def test_count_beside_a_session_key_is_unexplained(self):
        out = diffclass.compare(resp({"sessionCount": 4, "rows": [1, 2]}), resp({"sessionCount": 5, "rows": [1, 2]}))
        self.assertEqual(named(out), {"headers": {}, "declared": 0})
        self.assertEqual(out["unexplained"], 1)

    def test_count_beside_update_or_candidates_is_unexplained(self):
        a = resp(b'<p>lastUpdate 7</p><p>candidates 12</p>')
        b = resp(b'<p>lastUpdate 8</p><p>candidates 13</p>')
        out = diffclass.compare(a, b)
        self.assertEqual(named(out), {"headers": {}, "declared": 0})
        self.assertEqual(out["unexplained"], 2)

    def test_values_swapped_between_fields_are_unexplained(self):
        out = diffclass.compare(resp({"low": 10, "high": 90}), resp({"low": 90, "high": 10}))
        self.assertEqual(named(out), {"headers": {}, "declared": 0})
        self.assertEqual(out["unexplained"], 2)

    def test_price_after_a_token_field_is_unexplained(self):
        a = resp({"token": "abc", "note": "x" * 30, "price": 100})
        b = resp({"token": "abc", "note": "x" * 30, "price": 120})
        out = diffclass.compare(a, b)
        self.assertEqual(named(out), {"headers": {}, "declared": 0})
        self.assertEqual(out["unexplained"], 1)


class NamedCauses(unittest.TestCase):
    def test_identical_responses_report_nothing(self):
        out = diffclass.compare(resp({"a": 1}, [("Content-Type", "x")]), resp({"a": 1}, [("content-type", "x")]))
        self.assertEqual(out, {"status_differs": 0, "headers": {}, "header_other": 0, "body_identical": True,
                               "declared": [], "unexplained": 0})

    def test_a_listed_header_is_named_and_another_is_only_counted(self):
        a = resp(b"x", [("Date", "Mon"), ("X-App-Build", "1")])
        b = resp(b"x", [("Date", "Tue"), ("X-App-Build", "2")])
        out = diffclass.compare(a, b)
        self.assertEqual(out["headers"], {"date": 1})
        self.assertEqual(out["header_other"], 1)
        self.assertTrue(out["body_identical"])

    def test_status_difference_is_counted(self):
        self.assertEqual(diffclass.compare(resp(b"x", status=200), resp(b"x", status=500))["status_differs"], 1)

    def test_declared_json_path_with_wildcard_explains_its_parts_only(self):
        a = resp({"rows": [{"id": 1, "at": "t1"}, {"id": 2, "at": "t2"}], "total": 2})
        b = resp({"rows": [{"id": 1, "at": "t3"}, {"id": 2, "at": "t2"}], "total": 3})
        out = diffclass.compare(a, b, [{"json": "rows.*.at"}])
        self.assertEqual(out["declared"], [1])
        self.assertEqual(out["unexplained"], 1)  # total is not declared

    def test_declared_regex_group_explains_the_difference_fully(self):
        a = resp(b'<meta name="build" content="aaa"><p>same</p>')
        b = resp(b'<meta name="build" content="bbb"><p>same</p>')
        out = diffclass.compare(a, b, [{"regex": r'content="(\w+)"'}])
        self.assertEqual(out["declared"], [1])
        self.assertEqual(out["unexplained"], 0)

    def test_a_declaration_that_does_not_match_explains_nothing(self):
        out = diffclass.compare(resp({"a": 1}), resp({"a": 2}), [{"json": "b"}])
        self.assertEqual(out["declared"], [0])
        self.assertEqual(out["unexplained"], 1)


if __name__ == "__main__":
    unittest.main(verbosity=1)
