"""Offline tests of how guest/mf.py compares the prepared copies of the database.

  python3 -I tests/test_states.py

A prepare step may write the time of writing into a row (a record of applied
migration files, say), so two prepared copies of the same dump differ in that column
and nowhere else. The comparison is made over every column and with date and time
columns left out: every table must be identical without them, and the number of
tables that differ over every column must be the number the profile states.
"""
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "guest"))
import mf  # noqa: E402

COUNTS = {"tables": 3, "views": 0}


def state(**tables):
    """One restore: catalog counts and, per table, (rows, sum over every column,
    sum without date and time columns)."""
    return COUNTS, dict(tables)


class PreparedStates(unittest.TestCase):
    def test_a_clock_column_alone_differs_and_the_profile_expects_it(self):
        # The defect of the second review: a record row with the time of the insert
        # made two restores unequal, and the run stopped before its first server.
        a = state(gadget=(5, 10, 20), ledger=(2, 111, 30))
        b = state(gadget=(5, 10, 20), ledger=(2, 222, 30))
        ok, facts = mf.compare_states([a, b], expected_differing_all=1)
        self.assertTrue(ok)
        self.assertEqual((facts["tables"], facts["identical_all"], facts["identical_without_time"]), (2, 1, 2))

    def test_a_difference_outside_time_columns_fails(self):
        a = state(gadget=(5, 10, 20), ledger=(2, 111, 30))
        b = state(gadget=(5, 10, 20), ledger=(2, 222, 31))
        ok, facts = mf.compare_states([a, b], expected_differing_all=1)
        self.assertFalse(ok)
        self.assertEqual(facts["identical_without_time"], 1)

    def test_more_tables_differ_over_every_column_than_the_profile_states(self):
        a = state(gadget=(5, 10, 20), ledger=(2, 111, 30))
        b = state(gadget=(5, 11, 20), ledger=(2, 222, 30))
        ok, _ = mf.compare_states([a, b], expected_differing_all=1)
        self.assertFalse(ok)

    def test_fewer_tables_differ_than_the_profile_states(self):
        # A profile that expects a clock difference which no longer happens is out of date.
        a = state(gadget=(5, 10, 20))
        ok, _ = mf.compare_states([a, a], expected_differing_all=1)
        self.assertFalse(ok)

    def test_a_difference_only_in_a_later_restore_counts(self):
        a = state(gadget=(5, 10, 20))
        ok, facts = mf.compare_states([a, a, state(gadget=(5, 10, 21))], expected_differing_all=0)
        self.assertFalse(ok)
        self.assertEqual(facts["restores"], 3)

    def test_a_table_missing_from_one_restore_differs_in_both_forms(self):
        a = state(gadget=(5, 10, 20), ledger=(2, 111, 30))
        b = state(gadget=(5, 10, 20))
        ok, facts = mf.compare_states([a, b], expected_differing_all=1)
        self.assertFalse(ok)
        self.assertEqual(facts["identical_without_time"], 1)

    def test_catalog_counts_that_differ_fail(self):
        a = state(gadget=(5, 10, 20))
        b = ({"tables": 3, "views": 1}, {"gadget": (5, 10, 20)})
        ok, facts = mf.compare_states([a, b], expected_differing_all=0)
        self.assertFalse(ok)
        self.assertEqual(facts["catalogs_identical"], 1)


class QuickRunLoops(unittest.TestCase):
    def test_a_quick_run_makes_at_least_two_of_every_loop_a_full_run_repeats(self):
        # With one restore a quick run had nothing to compare, so the comparison of
        # restores ran for the first time in a full run. Every loop a full run makes
        # more than once runs at least twice in a quick run.
        quick, full = mf.MODES["quick"], mf.MODES["full"]
        self.assertEqual(set(quick), set(full))
        for loop, n in full.items():
            if n > 1:
                self.assertGreaterEqual(quick[loop], 2, loop)


if __name__ == "__main__":
    unittest.main(verbosity=1)
