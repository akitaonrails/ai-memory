"""Local synthetic fixture only; no Harmer credentials or remote services."""
from dataclasses import replace
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from receipt import HEAD_FILE, PROBE_ID, git, record, select


class TestProvenance(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.repo = Path(temp.name)
        git(self.repo, "init", "-q")
        self.commit(b"42\n")

    def commit(self, value):
        (self.repo / HEAD_FILE).write_bytes(value)
        git(self.repo, "add", HEAD_FILE)
        git(self.repo, "commit", "-qm", "fixture")

    def test_real_clean_pass_then_fail_at_new_revision(self):
        prior = record(self.repo, "task/A", 1)
        self.assertEqual(select(self.repo, "task/A", 1, prior), "passed")
        self.commit(b"41\n")
        self.assertIsNone(select(self.repo, "task/A", 1, prior))
        current = record(self.repo, "task/A", 2)
        self.assertEqual(select(self.repo, "task/A", 2, current), "failed")

    def test_older_attempt_on_same_build_and_missing_latest(self):
        old = record(self.repo, "task/A", 1)
        self.assertIsNone(select(self.repo, "task/A", 2, old))
        self.assertIsNone(select(self.repo, "task/A", 2, None))
        self.assertIsNone(select(self.repo, "task/A", None, old))

    def test_same_porcelain_different_bytes_abstains(self):
        saved = record(self.repo, "task/A", 1)
        (self.repo / HEAD_FILE).write_bytes(b"43\n")
        status = git(self.repo, "status", "--porcelain")
        self.assertIsNone(record(self.repo, "task/A", 2))
        self.assertIsNone(select(self.repo, "task/A", 1, saved))
        (self.repo / HEAD_FILE).write_bytes(b"44\n")
        self.assertEqual(git(self.repo, "status", "--porcelain"), status)
        self.assertIsNone(select(self.repo, "task/A", 1, saved))

    def test_wrong_task_or_probe_not_evidence(self):
        saved = record(self.repo, "task/A", 1)
        self.assertIsNone(select(self.repo, "task/B", 1, saved))
        self.assertIsNone(select(self.repo, "task/A", 1, replace(saved, probe=PROBE_ID + "-old")))
        self.assertIsNone(select(self.repo, "task/A", 1, replace(saved, exit_status=2)))


if __name__ == "__main__":
    unittest.main()
