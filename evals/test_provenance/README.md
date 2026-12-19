# Controlled test receipt evaluation

Run `python3 -B -m unittest discover -s evals/test_provenance -v` with Python 3.10+ and Git.
Tests own disposable, one-input, single-writer Git repositories; do not point the helpers
at an ordinary checkout. No Harmer server, provider, new dependency, or runtime behavior is involved.

The probe is fixed Python code, not a command read from memory or from the checkout.
It tests the exact bytes of a committed blob via stdin and records its actual exit status,
commit, input digest, test identity, task, and run number. A read reports the observation only
for the clean matching input and the independently supplied expected attempt. A later
change can invalidate a previously reported observation. This does not make selection and
subsequent use atomic.

Cases: a real pass then fail after a new commit; two attempts on the same build; dirty edits
with identical porcelain status; absent latest result; wrong task, probe, or unrecognized status.
This is a local fixture, not evidence of authenticated publication, durable latest-run ordering,
multi-project authorization, multi-input build identity, hermetic execution or real LLM task success.
The run number is the fixture controller’s oracle, not a property of Git or the stored result.
