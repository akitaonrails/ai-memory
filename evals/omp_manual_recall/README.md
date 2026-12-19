# Manual OMP recall compatibility fixture

Run: `node --test evals/omp_manual_recall/recall.test.mjs` (Node 24).

This fixture builds a single explicitly workspace/project-scoped AI-Memory
`memory_query` request and formats complete current-page citations from its
MCP text result. It performs no I/O, installs nothing, renders no snippets or
raw observations, and does not change the generated extension or its defaults.
The response contract is from `crates/ai-memory-mcp/src/server.rs` (including
the explicit-scope test) at `b3a353d3570935752181e721aa0b312f499ee075`.
The fixture's 1 KiB display limit is local. Its JSON size check does not
replace a bounded transport. It does not use the server context renderer:
that renderer serves a different purpose and must not be invoked separately
to broaden the operator's scoped query.

The OMP [extension contract](https://github.com/can1357/oh-my-pi/blob/e685ac70ca400aa0817e881a554ef27554fb690b/docs/extensions.md)
exposes `registerCommand`, `ctx.agent.kind`, `ctx.mode` and `ctx.ui.custom`.
The generated AI-Memory OMP extension in `install_hooks.rs` is loaded in
subagents too and its existing handoff path uses `before_agent_start`; it is
not a display-only recall path. Native OMP MCP and the generated lifecycle
extension are configured separately.

Before wiring a live command, use a disposable pinned OMP install with an
isolated named profile and a local synthetic server. Confirm that a TUI-only,
main-agent-only command can reuse the operator's configured native MCP
identity without creating a second credential or bypassing tool policy.
Resolve the exact project from the current checkout and fail closed when
scope or identity is ambiguous. Verify that neither command text nor recall
results are recorded, injected, captured, or delivered to a subagent, also
across session switches and restart. Do not use a model tool call,
`sendMessage`, `sendUserMessage`, or `appendEntry` as a display fallback.
No live OMP behavior or cross-project access policy is established by these
pure fixture tests.
