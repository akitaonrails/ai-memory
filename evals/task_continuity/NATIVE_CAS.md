# Native checkpoint compare-and-swap contract

This optional eval exercises the existing documented MCP over HTTP interface: two
ordinary clients under one authorized disposable principal read the same complete
Wiki page version by stable project ID and exact path, then submit different
bodies with the same expected page ID. A client-side barrier ensures both
observe the same old version before either write starts. It is not evidence of
overlap inside a particular server lock or transaction.

From the repository root:

    AI_MEMORY_NATIVE_RESTART_BINARY=/absolute/path/to/ai-memory \
      python3 -B -m unittest discover -s evals/task_continuity -p test_native_checkpoint_cas.py -v
    python3 -B evals/task_continuity/native_checkpoint_cas.py --binary /absolute/path/to/ai-memory

Use a trusted executable built from the comparison pin. The test starts two
successive authenticated server processes against the same disposable state, no
LLM or external target. One write must advance the version and the other must
return the documented stale-precondition data. Record both requests (without
credentials), the response metadata and the winning version. A cold exact read
must return the winning body and version; a same-path page in a sibling project
must retain its old body and version. With no executable supplied, only the
client-side contract checks run and the native test is explicitly skipped.

CAS tests version ordering and restart persistence. It does not prove a writer
is entitled to attest a test result, that the recorded test matches the current
checkout, multi-principal role controls, ACK-loss behavior, or multi-device
sync. The runner does not change production, authentication, schema, search or
runtime defaults.
