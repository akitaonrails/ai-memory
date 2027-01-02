import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { AiMemoryClient } from "../../src/client.js";
import {
  ArgumentError,
  NotFoundError,
  ProtocolError,
  ScopeError,
  UnsupportedServerError,
} from "../../src/errors.js";
import { FakeServer, json, text } from "../support/fake.js";
import * as payloads from "../support/payloads.js";

const BASE = "/api/v1/workspaces/demo/projects/app";

function setup(serverUrl = "http://127.0.0.1:49374") {
  const server = new FakeServer();
  const memory = new AiMemoryClient({
    serverUrl,
    scope: { workspace: "demo", project: "app" },
    fetch: server.fetch,
  });
  return { server, memory };
}

async function collect<T>(iterator: AsyncIterable<T>): Promise<T[]> {
  const out: T[] = [];
  for await (const item of iterator) out.push(item);
  return out;
}

describe("api.recent pagination", () => {
  it("follows next_cursor until null, sending the cursor unchanged", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/recent`, (request) => {
      const cursor = request.query.get("cursor");
      if (cursor === null) {
        assert.equal(request.query.get("updated_since"), "2026-01-01T00:00:00Z");
        return json({ pages: [payloads.pageSummary("a.md")], next_cursor: "c1" });
      }
      if (cursor === "c1") return json({ pages: [payloads.pageSummary("b.md")], next_cursor: "c2" });
      return json({ pages: [payloads.pageSummary("c.md")], next_cursor: null });
    });
    const pages = await collect(memory.api.recent({ updatedSince: "2026-01-01T00:00:00Z", limit: 1 }));
    assert.deepEqual(
      pages.map((p) => p.path),
      ["a.md", "b.md", "c.md"],
    );
    assert.equal(server.requests.length, 3);
    assert.ok(server.requests.every((r) => r.query.get("limit") === "1"));
  });

  it("stops on an immediate null cursor and defaults to the epoch", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/recent`, (request) => {
      assert.equal(request.query.get("updated_since"), "1970-01-01T00:00:00Z");
      return json({ pages: [], next_cursor: null });
    });
    assert.deepEqual(await collect(memory.api.recent()), []);
    assert.equal(server.requests.length, 1);
  });

  it("bounds the rounds a hostile server can force", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/recent`, () => json({ pages: [], next_cursor: "again" }));
    await assert.rejects(collect(memory.api.recent({ maxRounds: 5 })), ProtocolError);
    assert.equal(server.requests.length, 5);
  });

  it("refuses a malformed cursor", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/recent`, () => json({ pages: [], next_cursor: "bad\ncursor" }));
    await assert.rejects(collect(memory.api.recent()), ProtocolError);
  });

  it("treats a legacy array answer as an unsupported server", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/recent`, () => json([payloads.pageSummary("a.md")]));
    await assert.rejects(collect(memory.api.recent()), UnsupportedServerError);
  });
});

describe("api.page", () => {
  it("returns the page and its ETag, then notModified on a matching If-None-Match", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/pages/notes/retries.md`, (request) =>
      request.headers["if-none-match"] === '"e1"'
        ? new Response(null, { status: 304, headers: { etag: '"e1"' } })
        : json(payloads.apiPage, 200, { etag: '"e1"' }),
    );
    const first = await memory.api.page("notes/retries.md");
    assert.equal(first.notModified, false);
    if (!first.notModified) {
      assert.equal(first.page.id, payloads.PAGE_ID);
      assert.equal(first.page.body, "# Retry policy\nv2");
      assert.equal(first.etag, '"e1"');
    }
    const second = await memory.api.page("notes/retries.md", { ifNoneMatch: '"e1"' });
    assert.deepEqual(second, { notModified: true, etag: '"e1"' });
  });

  it("encodes each path segment and refuses dot segments before fetch", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/pages/notes/a%20b.md`, () => json(payloads.apiPage));
    server.routes.set(`GET ${BASE}/pages/notes/%252e/%252E%252E/a.md`, () => json(payloads.apiPage));
    await memory.api.page("notes/a b.md");
    await memory.api.page("notes/%2e/%2E%2E/a.md");
    const before = server.requests.length;
    await assert.rejects(memory.api.page("../../admin/checkpoints"), ArgumentError);
    await assert.rejects(memory.api.page("notes/./a.md"), ArgumentError);
    await assert.rejects(
      memory.api.page("a.md", { scope: { workspace: "..", project: "x" } }),
      ArgumentError,
    );
    assert.equal(server.requests.length, before);
  });

  it("raises NotFoundError with the --enable-api hint", async () => {
    const { memory } = setup();
    await assert.rejects(memory.api.page("missing.md"), (error: unknown) => {
      assert.ok(error instanceof NotFoundError);
      assert.match(error.hint ?? "", /--enable-api/);
      return true;
    });
  });
});

describe("api listings and search", () => {
  it("rejects a misplaced handoff owner option before sending a request", async () => {
    const { server, memory } = setup();
    const mcp = { limit: 1, anyOwner: true };
    const http = { limit: 1, allOwners: true };
    await assert.rejects(memory.api.handoffs(mcp), { name: "ArgumentError", message: /allOwners/ });
    await assert.rejects(memory.handoffs.list(http), { name: "ArgumentError", message: /anyOwner/ });
    await assert.rejects(memory.handoffs.history(http), { name: "ArgumentError", message: /anyOwner/ });
    assert.equal(server.requests.length, 0);

    server.routes.set(`GET ${BASE}/handoffs`, () => json({ handoffs: [] }));
    server.tools.set("memory_handoff_list", () => ({ handoffs: [] }));
    const both = { ...mcp, ...http };
    await memory.api.handoffs(both);
    assert.equal(server.requests.at(-1)?.query.get("all_owners"), "true");
    await memory.handoffs.list(both);
    assert.equal(server.lastArgs()["any_owner"], true);

    for (const flag of [false, null, undefined]) {
      const inactive = { limit: 1, anyOwner: flag };
      await memory.api.handoffs(inactive);
      assert.equal(server.requests.at(-1)?.query.has("all_owners"), false);
      const other = { limit: 1, allOwners: flag };
      await memory.handoffs.list(other);
      assert.equal(server.lastArgs()["any_owner"], undefined);
    }
  });

  it("refuses MCP handoff filters before sending an unfiltered HTTP request", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/handoffs`, () => json({ handoffs: [] }));
    for (const filter of [{ after: "cursor" }, { acceptedBySession: "reviewer" }]) {
      await assert.rejects(memory.api.handoffs({ limit: 1, ...filter }), (error: unknown) => {
        assert.ok(error instanceof ArgumentError);
        assert.match(error.message, /handoffs\.list/);
        assert.match(error.message, /handoffs\.history/);
        return true;
      });
    }
    assert.equal(server.requests.length, 0);

    const unfiltered = { limit: 1, after: undefined, acceptedBySession: null };
    assert.deepEqual(await memory.api.handoffs(unfiltered), []);
    assert.equal(server.requests[0]?.query.toString(), "limit=1");
  });

  it("workspaces, projects, pages, briefing, handoffs, sessions, observations", async () => {
    const { server, memory } = setup();
    server.routes.set("GET /api/v1/workspaces", () =>
      json([{ workspace_name: "demo", project_count: 1, page_count: 2, last_updated: null }]),
    );
    server.routes.set("GET /api/v1/projects", (request) => {
      assert.equal(request.query.get("workspace"), "demo");
      return json([
        {
          workspace_id: "w1",
          workspace_name: "demo",
          project_id: "p1",
          project_name: "app",
          page_count: 2,
          last_updated: null,
        },
      ]);
    });
    server.routes.set(`GET ${BASE}/pages`, () => json([payloads.pageSummary("a.md")]));
    server.routes.set(`GET ${BASE}/briefing`, () => json(payloads.briefing));
    server.routes.set(`GET ${BASE}/handoffs`, (request) => {
      assert.equal(request.query.get("state"), "accepted");
      assert.equal(request.query.get("all_owners"), "true");
      return json({
        handoffs: [{ id: "h1", agent: "other", at: "t", state: "accepted", redacted: true }],
      });
    });
    server.routes.set(`GET ${BASE}/sessions`, (request) => {
      assert.equal(request.query.get("include_open"), "true");
      return json({ sessions: [payloads.sessionSummary] });
    });
    server.routes.set(`GET ${BASE}/sessions/${payloads.SESSION_ID}/observations`, (request) => {
      assert.equal(request.query.get("kinds"), "user-prompt,stop");
      assert.equal(request.query.get("q"), "parser");
      return json(payloads.observations);
    });

    assert.equal((await memory.api.workspaces())[0]?.name, "demo");
    assert.equal((await memory.api.projects({ workspace: "demo" }))[0]?.projectId, "p1");
    assert.equal((await memory.api.pages())[0]?.path, "a.md");
    assert.equal((await memory.api.briefing()).counts.pagesAll, 2);
    const handoffs = await memory.api.handoffs({ state: "accepted", allOwners: true });
    assert.equal(handoffs[0]?.redacted, true);
    assert.equal(handoffs[0]?.summary, undefined);
    assert.equal((await memory.api.sessions({ includeOpen: true }))[0]?.sessionId, payloads.SESSION_ID);
    const observed = await memory.api.observations(payloads.SESSION_ID, {
      kinds: ["user-prompt", "stop"],
      query: "parser",
    });
    assert.equal(observed.total, 1);
  });

  it("omits null observation options but preserves a literal query and zero offset", async () => {
    const { server, memory } = setup();
    const id = payloads.SESSION_ID;
    server.routes.set(`GET ${BASE}/sessions/${id}/observations`, () => json(payloads.observations));
    const args = { query: null, kinds: null, order: null, limit: null, offset: null, bodyMaxChars: null };
    // @ts-expect-error JavaScript callers can share nullable filters with the MCP tool.
    await memory.api.observations(id, args);
    assert.equal(server.requests[0]?.query.size, 0);
    // @ts-expect-error Null options can also occur alongside real filters.
    await memory.api.observations(id, { ...args, query: "null", offset: 0 });
    assert.deepEqual(Object.fromEntries(server.requests[1]?.query ?? []), { q: "null", offset: "0" });
  });

  it("short searches use GET for one project or global and POST for scopes", async () => {
    const { server, memory } = setup();
    const hit = {
      workspace: "demo",
      project: "app",
      path: "a.md",
      title: "A",
      kind: "note",
      snippet: "s",
      rank: -1,
    };
    server.routes.set("GET /api/v1/search", () => json([hit]));
    server.routes.set("POST /api/v1/search", () => json([hit]));
    await memory.api.search({ query: "retry", limit: 3 });
    let last = server.requests.at(-1);
    assert.equal(last?.query.get("workspace"), "demo");
    assert.equal(last?.query.get("project"), "app");
    assert.equal(last?.query.get("limit"), "3");
    await memory.api.search({ query: "retry", global: true });
    last = server.requests.at(-1);
    assert.equal(last?.query.get("workspace"), null);
    const scopes = [
      { workspace: "demo", project: "app" },
      { workspace: "demo", project: "other" },
    ];
    const hits = await memory.api.search({ query: "retry", scopes });
    last = server.requests.at(-1);
    assert.equal(last?.method, "POST");
    assert.deepEqual(last?.body, { q: "retry", scopes });
    assert.equal(hits[0]?.workspace, "demo");
  });

  it("sends all page filters in the query string and the JSON body", async () => {
    const { server, memory } = setup();
    server.routes.set("GET /api/v1/search", () => json([]));
    server.routes.set("POST /api/v1/search/explain", () => json({ hits: [], streams_active: [] }));
    const filters = { kind: "decision", tier: "working", tag: "R&D" } as const;
    const args = { query: "retry", ...filters, pathPrefix: "reports/weekly " };
    const expected = { q: args.query, ...filters, path_prefix: args.pathPrefix };
    const scope = { workspace: "demo", project: "app" };
    await memory.api.search(args);
    assert.deepEqual(Object.fromEntries(server.requests[0]?.query ?? []), { ...scope, ...expected });
    await memory.api.searchExplain({ ...args, scopes: [scope] });
    assert.deepEqual(server.requests[1]?.body, { scopes: [scope], ...expected });
  });

  it("omits null filters and limits from JavaScript callers on every HTTP search path", async () => {
    const { server, memory } = setup();
    server.routes.set("GET /api/v1/search", () => json([]));
    server.routes.set("POST /api/v1/search/explain", () => json({ hits: [], streams_active: [] }));
    const scope = { workspace: "demo", project: "app" };
    const args = { query: "retry", kind: null, tier: null, pathPrefix: null, tag: null, limit: null };
    // @ts-expect-error JavaScript callers can supply null for optional filters.
    await memory.api.search(args);
    assert.deepEqual(Object.fromEntries(server.requests[0]?.query ?? []), { ...scope, q: "retry" });
    // @ts-expect-error A real filter must survive alongside null fields.
    await memory.api.searchExplain({ ...args, scopes: [scope], tag: "null" });
    assert.deepEqual(server.requests[1]?.body, { scopes: [scope], q: "retry", tag: "null" });
    // @ts-expect-error No active filter remains to conflict with global search.
    await memory.api.search({ ...args, global: true });
    assert.deepEqual(Object.fromEntries(server.requests[2]?.query ?? []), { q: "retry" });
  });

  it("rejects global page filters before fetch, even through a variable", async () => {
    const { server, memory } = setup();
    const args = { query: "retry", global: true, tag: "adr" } as const;
    // @ts-expect-error Only scoped HTTP searches accept page filters.
    await assert.rejects(memory.api.search(args), ScopeError);
    // @ts-expect-error The explain route has the same scope requirement.
    await assert.rejects(memory.api.searchExplain(args), ScopeError);
    assert.equal(server.requests.length, 0);
  });

  it("posts large encoded searches without changing scope or limit", async () => {
    const { server, memory } = setup();
    server.routes.set("POST /api/v1/search", () => json([]));
    server.routes.set("POST /api/v1/search/explain", () => json({ hits: [], streams_active: [] }));
    const query = "本".repeat(1_000);
    const scope = { workspace: "other", project: "docs" };
    await memory.api.search({ query, scope, limit: 3 });
    await memory.api.searchExplain({ query, global: true, limit: 7 });
    const tag = "本".repeat(150);
    const shorter = "x".repeat(7_000);
    await memory.api.search({ query: shorter, scope, tag });
    assert.deepEqual(server.requests.map((r) => r.body), [
      { q: query, ...scope, limit: 3 },
      { q: query, limit: 7 },
      { q: shorter, ...scope, tag },
    ]);
    assert.ok(server.requests.every((r) => r.query.size === 0));
  });

  it("refuses a reused historical query before either HTTP search sends it", async () => {
    const { server, memory } = setup();
    server.routes.set("GET /api/v1/search", () => json([]));
    server.routes.set("POST /api/v1/search/explain", () => json({ hits: [], streams_active: [] }));
    const historical = { query: "retry", asOf: "2020-01-01T00:00:00Z" };
    await assert.rejects(memory.api.search(historical), ArgumentError);
    await assert.rejects(
      memory.api.searchExplain({ ...historical, scopes: [{ workspace: "demo", project: "app" }] }),
      ArgumentError,
    );
    assert.equal(server.requests.length, 0);

    const current = { ...historical, asOf: "  " };
    assert.deepEqual(await memory.api.search(current), []);
  });

  it("refuses version flags before HTTP search can silently omit matches", async () => {
    const { server, memory } = setup();
    server.routes.set("GET /api/v1/search", () => json([]));
    server.routes.set("POST /api/v1/search/explain", () => json({ hits: [], streams_active: [] }));
    const scopes = [{ workspace: "demo", project: "app" }];
    for (const flag of ["includeExpired", "includeSuperseded"]) {
      const args = { query: "retry", [flag]: true };
      const refused = (err: unknown) =>
        err instanceof ArgumentError && err.message.includes(flag) && err.message.includes("query");
      await assert.rejects(memory.api.search(args), refused);
      await assert.rejects(memory.api.searchExplain({ ...args, scopes }), refused);
    }
    assert.equal(server.requests.length, 0);

    const current = { query: "retry", includeExpired: false, includeSuperseded: false };
    assert.deepEqual(await memory.api.search(current), []);
    assert.deepEqual((await memory.api.searchExplain({ ...current, scopes })).hits, []);
  });

  it("raises ProtocolError on invalid JSON", async () => {
    const { server, memory } = setup();
    server.routes.set("GET /api/v1/workspaces", () => text("<html>"));
    await assert.rejects(memory.api.workspaces(), ProtocolError);
  });
});

describe("dashboard data", () => {
  const SESSION = "0198f0a2-3c4d-7e5f-8a9b-0c1d2e3f4a5b";
  const report = {
    workspace: "demo",
    project: "app",
    call_count: 2,
    matching_calls: 1,
    matching_tokens: 120,
    input: 100,
    output: 20,
    cache_read: 0,
    cache_write: 0,
    offset: 0,
    page_size: 50,
    calls: [
      {
        call_id: "r1",
        session_id: SESSION,
        agent: "codex",
        model: "gpt",
        total: 120,
        signal: null,
        observed_at: "2026-12-18T10:00:00Z",
        tools: [],
      },
    ],
  };

  it("usage and sessionUsage send the dashboard's calls_* filters", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/usage`, () => json(report));
    server.routes.set(`GET ${BASE}/sessions/${SESSION}/usage`, () => json(report));
    const usage = await memory.api.usage({
      search: "gpt",
      sort: "recent",
      signalsOnly: true,
      offset: 50,
      agent: "codex",
      from: "2026-12-01T00:00:00Z",
    });
    const last = server.requests.at(-1);
    assert.equal(last?.query.get("calls_q"), "gpt");
    assert.equal(last?.query.get("calls_sort"), "recent");
    assert.equal(last?.query.get("calls_signal"), "signals");
    assert.equal(last?.query.get("calls_offset"), "50");
    assert.equal(last?.query.get("calls_agent"), "codex");
    assert.equal(last?.query.get("calls_from"), "2026-12-01T00:00:00Z");
    assert.equal(last?.query.get("calls_model"), null);
    assert.equal(usage.callCount, 2);
    assert.equal(usage.calls[0]?.signal, null);
    const own = await memory.api.sessionUsage(SESSION);
    assert.equal(own.calls[0]?.sessionId, SESSION);
    await assert.rejects(memory.api.sessionUsage(".."), ArgumentError);
  });

  it("omits null usage filters but keeps a literal search and a zero offset", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/usage`, () => json(report));
    server.routes.set(`GET ${BASE}/sessions/${SESSION}/usage`, () => json(report));
    const empty = {
      search: null, sort: null, signalsOnly: null, offset: null, model: null, agent: null,
      session: null, from: null, until: null, turn: null, tool: null,
    };
    // @ts-expect-error A JavaScript caller can load unset filters from JSON.
    await memory.api.usage(empty);
    assert.equal(server.requests[0]?.query.size, 0);
    // @ts-expect-error A session report can use the same partially filled filters.
    await memory.api.sessionUsage(SESSION, { ...empty, search: "null", offset: 0 });
    assert.deepEqual(Object.fromEntries(server.requests[1]?.query ?? []), {
      calls_q: "null",
      calls_offset: "0",
    });
  });

  it("usage refuses a report without its calls list", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/usage`, () => json({ ...report, calls: undefined }));
    await assert.rejects(memory.api.usage(), ProtocolError);
  });

  it("retrievals, workstreams and pendingCounts decode their pages", async () => {
    const { server, memory } = setup();
    server.routes.set(`GET ${BASE}/sessions/${SESSION}/retrievals`, () =>
      json({
        session_id: SESSION,
        total: 1,
        offset: 0,
        limit: 5,
        records: [
          { id: "x", created_at: "2026-12-18T10:00:00Z", query: "q", result_count: 0, hits: [] },
        ],
      }),
    );
    server.routes.set("GET /api/v1/workstreams", () =>
      json({
        page: 2,
        has_next: false,
        workstreams: [
          { workstream_id: "w", workspace: "demo", project: "app", name: "n", status: "active" },
        ],
      }),
    );
    server.routes.set("GET /api/v1/inbox/pending-counts", () =>
      json({
        pending: 3,
        project_count: 1,
        projects: [{ workspace: "demo", project: "app", pending: 3 }],
      }),
    );
    const history = await memory.api.retrievals(SESSION, { limit: 5 });
    assert.equal(server.requests.at(-1)?.query.get("limit"), "5");
    assert.equal(history.records[0]?.query, "q");
    const overview = await memory.api.workstreams({ page: 2 });
    assert.equal(server.requests.at(-1)?.query.get("page"), "2");
    assert.equal(overview.workstreams[0]?.status, "active");
    const counts = await memory.api.pendingCounts();
    assert.equal(counts.projects[0]?.pending, 3);
  });

  it("searchExplain shares search's request forms and decodes the envelope", async () => {
    const { server, memory } = setup();
    const envelope = {
      hits: [
        {
          workspace: "demo",
          project: "app",
          path: "a.md",
          title: "A",
          kind: "note",
          snippet: "s",
          rank: -1,
          explain: { fts_rank: 1 },
        },
      ],
      streams_active: ["fts", "entity"],
      timings: { fts_ms: 0.5 },
    };
    server.routes.set("GET /api/v1/search/explain", () => json(envelope));
    server.routes.set("POST /api/v1/search/explain", () => json(envelope));
    const trace = await memory.api.searchExplain({ query: "retry" });
    let last = server.requests.at(-1);
    assert.equal(last?.query.get("workspace"), "demo");
    assert.deepEqual(trace.streamsActive, ["fts", "entity"]);
    assert.deepEqual(trace.hits[0]?.raw["explain"], { fts_rank: 1 });
    assert.deepEqual(trace.timings, { fts_ms: 0.5 });
    const scopes = [{ workspace: "demo", project: "app" }];
    await memory.api.searchExplain({ query: "retry", scopes });
    last = server.requests.at(-1);
    assert.equal(last?.method, "POST");
    await assert.rejects(
      memory.api.searchExplain({ query: "retry", global: true, scope: scopes[0] } as never),
      ScopeError,
    );
    server.routes.set("GET /api/v1/search/explain", () => json([]));
    await assert.rejects(memory.api.searchExplain({ query: "retry" }), ProtocolError);
  });
});

describe("base path", () => {
  it("prefixes every route with the server URL's path", async () => {
    const { server, memory } = setup("https://memory.example.com/wiki/");
    server.routes.set("GET /wiki/api/v1/workspaces", () => json([]));
    server.tools.set("memory_status", () => payloads.status);
    await memory.api.workspaces();
    await memory.status();
    assert.ok(server.requests.every((r) => r.path.startsWith("/wiki/")));
    assert.equal(memory.serverUrl, "https://memory.example.com/wiki");
    assert.ok(server.requests.some((r) => r.url === "https://memory.example.com/wiki/mcp"));
  });
});
