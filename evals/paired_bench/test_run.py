import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from run import BUILD_FIELDS, compare_inputs, digest, inspect_arm, paired_orders


class RunnerTest(unittest.TestCase):
    def setUp(self):
        self.old = dict.fromkeys(BUILD_FIELDS, "same build setting")
        self.old.update(commit="a" * 40, tree="b" * 40, binary_sha256="0",
                        cargo_lock_sha256="1", version="version")
        self.new = dict(self.old, commit="c" * 40, tree="d" * 40, binary_sha256="2")

    def test_orders_repeat_and_counterbalance(self):
        seeds = [1729, 8675309, 20261218, 1728]
        order = paired_orders(seeds)
        self.assertEqual(order, paired_orders(seeds))
        self.assertEqual([seed for seed, _ in order], seeds)
        self.assertEqual(sum(arms == ["old", "new"] for _, arms in order), 2)
        self.assertTrue(all(a[1] != b[1] for a, b in zip(order, order[1:])))

    def test_requires_distinct_executables_for_comparison(self):
        compare_inputs(self.old, self.new, False)
        with self.assertRaisesRegex(ValueError, "distinct"):
            compare_inputs(self.old, dict(self.new, binary_sha256="0"), False)

    def test_controls_and_metadata_mismatch(self):
        compare_inputs(self.old, self.old, True)
        with self.assertRaisesRegex(ValueError, "identical"):
            compare_inputs(self.old, self.new, True)
        with self.assertRaisesRegex(ValueError, "profile"):
            compare_inputs(self.old, dict(self.new, profile="release"), False)

    def test_preflight_rejects_tampered_bytes_before_execution(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            binary, manifest = repo / "binary", repo / "build.json"
            binary.write_bytes(b"not executable")
            (repo / "Cargo.lock").write_bytes(b"lock")
            manifest.write_text(json.dumps(dict(self.old, cargo_lock_sha256=digest(repo / "Cargo.lock"))))
            with patch("run.git", side_effect=[tmp, "", self.old["commit"], self.old["tree"]]):
                with self.assertRaisesRegex(ValueError, "binary_sha256"):
                    inspect_arm(binary, repo, manifest, "old")


if __name__ == "__main__":
    unittest.main()
