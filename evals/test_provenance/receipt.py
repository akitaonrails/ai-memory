"""Controlled single-project evaluation, not a general-purpose test runner."""
from dataclasses import dataclass
from hashlib import sha256
import subprocess
import sys


HEAD_FILE = "answer.txt"
PROBE_ID = "fixed-answer/v1"
PROBE = "import sys; sys.exit(0 if sys.stdin.buffer.read() == b'42\\n' else 1)"


def git(repo, *args):
    return subprocess.check_output([
        "git", "-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid",
        "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", *args,
    ], cwd=repo)


def clean_input(repo):
    """Intended only for the single-writer, single-input disposable fixture."""
    if git(repo, "status", "--porcelain", "--untracked-files=all"):
        return None
    head = git(repo, "rev-parse", "HEAD").strip().decode("ascii")
    blob = git(repo, "show", f"{head}:{HEAD_FILE}")
    if (repo / HEAD_FILE).read_bytes() != blob:
        return None
    return head, blob


@dataclass(frozen=True)
class Receipt:
    task: str
    attempt: int
    head: str
    input_digest: str
    probe: str
    exit_status: int


def record(repo, task, attempt):
    before = clean_input(repo)
    if before is None:
        return None
    head, blob = before
    # The reviewed probe receives immutable bytes; no command or code from the checkout runs.
    outcome = subprocess.run([sys.executable, "-I", "-S", "-c", PROBE],
                             input=blob, timeout=5, check=False).returncode
    if outcome not in (0, 1) or clean_input(repo) != before:
        return None
    return Receipt(task, attempt, head, sha256(blob).hexdigest(), PROBE_ID, outcome)


def select(repo, task, latest_attempt, saved):
    """Return an observed status, not permission for an agent to act."""
    if (saved is None or latest_attempt is None or saved.task != task
            or saved.attempt != latest_attempt or saved.probe != PROBE_ID
            or saved.exit_status not in (0, 1)):
        return None
    now = clean_input(repo)
    if now is None:
        return None
    head, blob = now
    if (saved.head, saved.input_digest) != (head, sha256(blob).hexdigest()):
        return None
    return "passed" if saved.exit_status == 0 else "failed"
