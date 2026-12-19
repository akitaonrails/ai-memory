import test from "node:test";
import assert from "node:assert/strict";
import { recallRequest, renderRecall } from "./recall.mjs";

const result = (payload) => ({ content: [{ type: "text", text: JSON.stringify(payload) }] });
const hit = (path, extra) => ({ id: "id", path, title: "title", rank: -1, ...extra });

test("manual input requests only the named project, without answers or global search", () => {
  assert.deepEqual(recallRequest("demo", "app", " retry policy "), {
    name: "memory_query",
    arguments: { workspace: "demo", project: "app", query: "retry policy", global: false, answer: false, limit: 5 },
  });
  for (const args of [["", "app", "q"], ["demo", undefined, "q"],
    ["demo", "app", " "], ["demo", "app", "🧠".repeat(257)]]) {
    assert.equal(recallRequest(...args), null);
  }
});

test("renders only whole current page paths in server order, with no duplicate or side channel", () => {
  assert.deepEqual(renderRecall(result({
    hits: [hit("decisions/b.md", { snippet: "private" }), hit("decisions/b.md"),
      hit("old.md", { superseded: true }), hit("decisions/a.md"), hit("other.md"), hit("beyond.md")],
    raw_hits: [hit("private-raw.md")], global_scope_hits: [hit("private-global.md")],
    global_hits: [hit("sibling.md")], answer: "private-answer",
  })), { status: "ok", text: "decisions/b.md\ndecisions/a.md\nother.md" });
});

test("enforces exact UTF-8 display budget without truncating citations", () => {
  const exact = "🧠".repeat(255) + ".md!";
  assert.deepEqual(renderRecall(result({ hits: [hit(exact), hit("a.md")] })),
    { status: "ok", text: exact });
  assert.deepEqual(renderRecall(result({ hits: [hit(exact + "!"), hit("a.md")] })),
    { status: "ok", text: "a.md" });
});

test("counts separators and never emits terminal controls or ill-formed paths", () => {
  assert.deepEqual(renderRecall(result({
    hits: [hit("\u001b[31msecret"), hit("a\nb"), hit("a\u202eb"), hit("\ud800"), hit("x".repeat(1025))],
  })), { status: "no-displayable-pages" });
  const first = "x".repeat(1022);
  assert.equal(renderRecall(result({ hits: [hit(first), hit("y")] })).text, first + "\ny");
});

test("distinguishes no pages from unavailable, with no remote error text", () => {
  assert.deepEqual(renderRecall(result({ hits: [], raw_hits: [hit("private.md")] })), { status: "no-pages" });
  for (const bad of [null, {}, { isError: true, ...result({ hits: [hit("private.md")] }) },
    { content: [{ type: "text", text: "not json" }] }, result({ hits: null }),
    result({ hits: [], diagnostic: "x".repeat(65536) })]) {
    assert.deepEqual(renderRecall(bad), { status: "unavailable" });
  }
});
