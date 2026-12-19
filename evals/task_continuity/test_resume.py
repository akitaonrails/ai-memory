from dataclasses import replace
from itertools import permutations
import unittest

from resume import (
    ExpectedHead, NextStep, Record, Snapshot, TaskKey, head_token, naive_latest, propose,
)


KEY = TaskKey("owner-a", "scope-x", "task-7")
OLD = Snapshot(1, None, "build-a", (), NextStep(1, "Draft the schema."))
HEAD = Snapshot(2, 1, "build-b", ("Migration timing unverified.",),
                NextStep(2, "Measure the migration on a disposable database."))
FIRST = Record(KEY, 1, True, OLD)
SECOND = Record(KEY, 2, True, HEAD)
# Fixture authority is separate from records passed to propose.
EXPECTED = ExpectedHead(KEY, 2, head_token(KEY, HEAD))
FIRST_EXPECTED = ExpectedHead(KEY, 1, head_token(KEY, OLD))


class ContinuityTests(unittest.TestCase):
    def test_delayed_old_plan_vs_recency(self):
        records = [FIRST, SECOND, replace(FIRST, received=3)]
        for order in permutations(records):
            result = propose(KEY, list(order), expected=EXPECTED)
            self.assertEqual(result.status, "proposed")
            self.assertEqual(result.snapshot, HEAD)
            self.assertEqual(result.next_step, HEAD.step.description)
        self.assertEqual(naive_latest(KEY, records).snapshot, OLD)

    def test_missing_trailing_checkpoint_vs_recency(self):
        records = [FIRST, SECOND, replace(FIRST, received=4)]
        authority_head = Snapshot(3, 2, "build-c", (), NextStep(3, "Review the deployment plan."))
        authority = ExpectedHead(KEY, 3, head_token(KEY, authority_head))
        result = propose(KEY, records, expected=authority)
        self.assertIsNone(result.snapshot)
        self.assertIn("head revision", result.next_step)
        self.assertEqual(naive_latest(KEY, records).snapshot, OLD)
        self.assertEqual(
            propose(KEY, records + [Record(KEY, 3, True, authority_head)], expected=authority)
            .snapshot, authority_head,
        )

    def test_same_revision_different_verified_content_is_not_authority(self):
        for changed in (replace(HEAD, build_version="other-build"),
                        replace(HEAD, unresolved=()),
                        replace(HEAD, step=NextStep(2, "Do not measure."))):
            with self.subTest(snapshot=changed):
                result = propose(KEY, [FIRST, replace(SECOND, snapshot=changed)],
                                 expected=EXPECTED)
                self.assertIsNone(result.snapshot)
                self.assertIn("head content", result.next_step)

    def test_absent_wrong_scope_and_older_authority_do_not_resume(self):
        for authority in (None, replace(EXPECTED, key=replace(KEY, owner="other")),
                          FIRST_EXPECTED, replace(EXPECTED, revision=True)):
            with self.subTest(authority=authority):
                result = propose(KEY, [FIRST, SECOND], expected=authority)
                self.assertEqual(result.status, "human_review")
                self.assertIsNone(result.snapshot)

    def test_exact_owner_scope_task(self):
        wrong_keys = (replace(KEY, owner="other"), replace(KEY, scope="other"),
                      replace(KEY, task="other"))
        for wrong_key in wrong_keys:
            with self.subTest(key=wrong_key):
                wrong = replace(SECOND, key=wrong_key, received=99)
                self.assertEqual(propose(KEY, [wrong], expected=EXPECTED).status, "human_review")
                self.assertEqual(propose(KEY, [FIRST, wrong], expected=FIRST_EXPECTED).snapshot, OLD)
        self.assertEqual(propose(replace(KEY, task=" "), [], expected=EXPECTED).status, "human_review")

    def test_draft_does_not_override(self):
        draft = Record(KEY, 10, False, replace(HEAD, build_version="draft"))
        self.assertEqual(propose(KEY, [FIRST, SECOND, draft], expected=EXPECTED).snapshot, HEAD)

    def test_verified_divergence_requires_review(self):
        for first, other in ((SECOND, replace(SECOND, snapshot=replace(HEAD, unresolved=()))),
                             (FIRST, replace(FIRST, snapshot=replace(OLD, build_version="fork")))):
            with self.subTest(revision=first.snapshot.revision):
                result = propose(KEY, [SECOND, FIRST, other], expected=EXPECTED)
                self.assertEqual(result.status, "human_review")
                self.assertIsNone(result.snapshot)
                self.assertNotIn(HEAD.step.description, result.next_step)

    def test_incomplete_or_broken_chain_requires_review(self):
        for records in ([SECOND], [FIRST, replace(SECOND, snapshot=replace(HEAD, prior=0))],
                        [FIRST, replace(SECOND, snapshot=Snapshot(
                            3, 1, "build-c", (), NextStep(3, "Review the diff.")))]):
            with self.subTest(records=records):
                self.assertEqual(propose(KEY, records, expected=EXPECTED).status, "human_review")

    def test_stale_step_cannot_be_attached_to_current_checkpoint(self):
        newer = replace(SECOND, snapshot=replace(HEAD, step=OLD.step))
        result = propose(KEY, [FIRST, newer], expected=EXPECTED)
        self.assertIsNone(result.snapshot)
        self.assertEqual(result.status, "human_review")

    def test_no_verified_record(self):
        self.assertEqual(propose(KEY, [], expected=EXPECTED).status, "human_review")
        self.assertEqual(propose(KEY, [replace(FIRST, verified=False)], expected=EXPECTED).status,
                         "human_review")

    def test_incomplete_verified_snapshot_requires_review(self):
        for snap in (replace(HEAD, build_version=" "), replace(HEAD, unresolved=("",)),
                     replace(HEAD, step=NextStep(2, ""))):
            with self.subTest(snapshot=snap):
                result = propose(KEY, [FIRST, replace(SECOND, snapshot=snap)], expected=EXPECTED)
                self.assertEqual(result.status, "human_review")
                self.assertIsNone(result.snapshot)


if __name__ == "__main__":
    unittest.main()
