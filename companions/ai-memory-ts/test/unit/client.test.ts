import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { AiMemoryClient } from "../../src/client.js";
import { TOOL_COVERAGE } from "../../src/coverage.js";
import {
  AbortError,
  ArgumentError,
  ConfigError,
  PreconditionFailedError,
  ProtocolError,
  UnsupportedServerError,
} from "../../src/errors.js";
import { FakeServer, RpcFailure, json } from "../support/fake.js";
import * as payloads from "../support/payloads.js";

const SCOPE = { workspace: "demo", project: "app" };
const OTHER = { workspace: "demo", project: "other" };

function setup(): { server: FakeServer; memory: AiMemoryClient } {
  const server = new FakeServer();
  const memory = new AiMemoryClient({
    serverUrl: "http://127.0.0.1:49374",
    scope: SCOPE,
    fetch: server.fetch,
  });
  return { server, memory };
}

describe("pages", () => {
  it("preflights an existing target by name or stable id", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_resolve_write_target", () => payloads.resolvedWriteTarget);
    const resolved = await memory.pages.resolveWriteTarget({
      target: { workspace: "demo", project: "app" },
    });
    assert.deepEqual(server.lastArgs(), { workspace: "demo", project: "app" });
    assert.equal(resolved.projectId, payloads.resolvedWriteTarget.project_id);
    await memory.pages.resolveWriteTarget({
      target: { workspace: "demo", projectId: payloads.resolvedWriteTarget.project_id },
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project_id: payloads.resolvedWriteTarget.project_id,
    });
    const before = server.requests.length;
    await assert.rejects(
      memory.pages.resolveWriteTarget({
        target: { workspace: "demo", project: "app", projectId: "also" },
      } as never),
      ArgumentError,
    );
    assert.equal(server.requests.length, before);
  });

  it("writes conditional pages as one exact atomic batch", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_write_pages_batch", () => payloads.batchWrite);
    const existing = {
      path: "notes/b.md",
      body: "# B",
      expectedPageId: payloads.PAGE_ID,
      appliesTo: undefined,
      enforcedBy: undefined,
    };
    const result = await memory.pages.writeBatch({
      target: { workspace: "demo", projectId: payloads.resolvedWriteTarget.project_id },
      pages: [
        {
          path: "notes/a.md",
          body: "# A",
          createOnly: true,
          tags: ["import"],
          sourceFiles: [{ path: "src/a.rs", commit: "3f2a9c1" }],
        },
        existing,
      ],
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project_id: payloads.resolvedWriteTarget.project_id,
      pages: [
        {
          path: "notes/a.md",
          body: "# A",
          create_only: true,
          tags: ["import"],
          source_files: [{ path: "src/a.rs", commit: "3f2a9c1" }],
        },
        { path: "notes/b.md", body: "# B", expected_page_id: payloads.PAGE_ID },
      ],
    });
    assert.equal(result.pages[1]?.pageId, payloads.NEXT_PAGE_ID);
    assert.equal(result.checkpoint, "c04d2f91");
    const before = server.requests.length;
    await assert.rejects(
      memory.pages.writeBatch({
        target: { workspace: "demo", project: "app" },
        pages: [{ path: "notes/a.md", body: "# A" }],
      } as never),
      ArgumentError,
    );
    assert.equal(server.requests.length, before);
  });

  it("rejects either profile field before sending any part of a batch", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_write_pages_batch", () => payloads.batchWrite);
    for (const metadata of [{ appliesTo: ["typescript"] }, { enforcedBy: "eslint rule" }]) {
      const page = {
        path: "profile/style/types.md",
        body: "# Types",
        expectedPageId: payloads.PAGE_ID,
        ...metadata,
      };
      await assert.rejects(
        memory.pages.writeBatch({
          target: { workspace: "default", project: "_global" },
          pages: [{ path: "notes/a.md", body: "# A", createOnly: true }, page],
        }),
        (error) => error instanceof ArgumentError && error.message.includes("pages[1]"),
      );
    }
    assert.equal(server.requests.length, 0);
  });

  it("write sends wire names, omits unset options and decodes the result", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_write_page", () => payloads.write);
    const result = await memory.pages.write({
      path: "notes/retries.md",
      body: "# Retry policy",
      tags: ["a"],
      expiresAt: "2099-01-01",
      sourceFiles: [{ path: "bin/deploy.sh", commit: "3f2a9c1" }],
      expectedPageId: payloads.PAGE_ID,
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      path: "notes/retries.md",
      body: "# Retry policy",
      tags: ["a"],
      expires_at: "2099-01-01",
      source_files: [{ path: "bin/deploy.sh", commit: "3f2a9c1" }],
      expected_page_id: payloads.PAGE_ID,
    });
    assert.equal(result.pageId, payloads.NEXT_PAGE_ID);
    assert.equal(result.path, "notes/retries.md");
    assert.equal(result.checkpoint, "b04977fb");
    assert.equal(result.similarExistingPages, undefined);
    assert.equal("similarExistingPages" in result, false);
    assert.equal(result.raw["page_id"], payloads.NEXT_PAGE_ID);
  });

  it("write decodes similar_existing_pages only when present and non-empty", async () => {
    const { server, memory } = setup();
    const hintRaw = {
      page_id: payloads.PAGE_ID,
      path: "architecture/webhook-retries.md",
      title: "Webhook Retries",
      rank: -4.25,
    };
    server.tools.set("memory_write_page", () => ({
      ...payloads.write,
      similar_existing_pages: [hintRaw],
    }));
    const created = await memory.pages.write({
      path: "notes/webhook-retry-policy.md",
      body: "# Webhook Retry Policy",
    });
    assert.deepEqual(created.similarExistingPages, [
      {
        pageId: payloads.PAGE_ID,
        path: "architecture/webhook-retries.md",
        title: "Webhook Retries",
        rank: -4.25,
        raw: hintRaw,
      },
    ]);

    server.tools.set("memory_write_page", () => ({
      ...payloads.write,
      similar_existing_pages: [],
    }));
    const empty = await memory.pages.write({
      path: "notes/unique.md",
      body: "# Unique Note",
    });
    assert.equal(empty.similarExistingPages, undefined);
    assert.equal("similarExistingPages" in empty, false);

    server.tools.set("memory_write_page", () => ({
      ...payloads.write,
      similar_existing_pages: [{ page_id: payloads.PAGE_ID, path: "a.md", title: "A" }],
    }));
    await assert.rejects(
      memory.pages.write({ path: "notes/bad.md", body: "# Bad" }),
      ProtocolError,
    );
  });

  it("write with createOnly sends create_only and refuses it with expectedPageId", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_write_page", () => payloads.write);
    await memory.pages.write({ path: "notes/a.md", body: "x", createOnly: true, scope: OTHER });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "other",
      path: "notes/a.md",
      body: "x",
      create_only: true,
    });
    const before = server.requests.length;
    await assert.rejects(
      memory.pages.write({ path: "a.md", body: "x", createOnly: true, expectedPageId: "v" }),
      ArgumentError,
    );
    assert.equal(server.requests.length, before);
  });

  it("write rejects a non-boolean createOnly before sending any request", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_write_page", () => payloads.write);
    const page = { path: "notes/a.md", body: "replacement" };
    for (const createOnly of ["true", 1, null]) {
      await assert.rejects(memory.pages.write({ ...page, createOnly } as never), ArgumentError);
    }
    assert.equal(server.requests.length, 0);

    await memory.pages.write({ ...page, createOnly: false });
    assert.deepEqual(server.lastArgs(), { ...SCOPE, ...page });
  });

  it("write surfaces a precondition failure with both ids", async () => {
    const { server, memory } = setup();
    server.tools.set(
      "memory_write_page",
      () =>
        new RpcFailure(-32600, "precondition failed", {
          reason: "precondition_failed",
          path: "notes/a.md",
          expected_page_id: "old",
          current_page_id: "new",
        }),
    );
    await assert.rejects(
      memory.pages.write({ path: "notes/a.md", body: "x", expectedPageId: "old" }),
      (error: unknown) => {
        assert.ok(error instanceof PreconditionFailedError);
        assert.equal(error.code, "precondition_failed");
        assert.equal(error.expectedPageId, "old");
        assert.equal(error.currentPageId, "new");
        return true;
      },
    );
  });

  it("patch sends typed anchored edits and decodes the new version", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_patch_page", () => payloads.patch);
    const result = await memory.pages.patch({
      path: "notes/retries.md",
      expectedPageId: payloads.PAGE_ID,
      edits: [
        { op: "append", target: "section", anchor: "Log", content: "next" },
        {
          op: "replace_section",
          anchor: "Open",
          sectionSha256: "a".repeat(64),
          content: "none",
        },
      ],
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      path: "notes/retries.md",
      expected_page_id: payloads.PAGE_ID,
      edits: [
        { op: "append", target: "section", anchor: "Log", content: "next" },
        {
          op: "replace_section",
          anchor: "Open",
          section_sha256: "a".repeat(64),
          content: "none",
        },
      ],
    });
    assert.equal(result.pageId, payloads.NEXT_PAGE_ID);
    const edits = [{ op: "append", target: "end_of_page", content: "x" }] as const;
    const globalPatch = { path: "_rules/a.md", expectedPageId: payloads.PAGE_ID, edits };
    await memory.pages.patch({ ...globalPatch, global: true });
    assert.deepEqual(server.lastArgs(), {
      scope: "global",
      path: "_rules/a.md",
      expected_page_id: payloads.PAGE_ID,
      edits: [{ op: "append", target: "end_of_page", content: "x" }],
    });
    await assert.rejects(
      memory.pages.patch({ ...globalPatch, global: true, scope: OTHER }),
      ArgumentError,
    );
    await memory.pages.patch({
      path: "decisions/adr-1.md",
      expectedPageId: payloads.PAGE_ID,
      pinned: false,
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      path: "decisions/adr-1.md",
      expected_page_id: payloads.PAGE_ID,
      edits: [],
      pinned: false,
    });
    await assert.rejects(
      memory.pages.patch({ path: "decisions/adr-1.md", expectedPageId: payloads.PAGE_ID }),
      ArgumentError,
    );
  });

  it("read by path or query, never both, and decodes the page", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_read_page", () => payloads.read);
    const page = await memory.pages.read({ path: "notes/retries.md" });
    assert.deepEqual(server.lastArgs(), { workspace: "demo", project: "app", path: "notes/retries.md" });
    assert.equal(page.pageId, payloads.PAGE_ID);
    assert.equal(page.body, payloads.read.body);
    assert.equal(page.sections[0]?.anchor, "Retry policy");
    assert.equal(page.sectionsTruncated, false);
    assert.equal(page.related, undefined);
    await memory.pages.read({ query: "retry", includeRelated: true, relatedDepth: 2 });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      query: "retry",
      include_related: true,
      related_depth: 2,
    });
    server.tools.set("memory_read_page", () => ({
      ...payloads.read,
      truncated: true,
      total_chars: 40_000,
    }));
    const capped = await memory.pages.read({ path: "notes/retries.md", maxChars: 500 });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      path: "notes/retries.md",
      max_chars: 500,
    });
    assert.equal(capped.truncated, true);
    assert.equal(capped.totalChars, 40_000);
    await memory.pages.read({ path: "preferences/style.md", global: true });
    assert.deepEqual(server.lastArgs(), {
      scope: "global",
      path: "preferences/style.md",
    });
    await assert.rejects(
      memory.pages.read({ path: "preferences/style.md", global: true, scope: OTHER }),
      ArgumentError,
    );
    server.tools.set("memory_read_page", () => payloads.read);
    const older = await memory.pages.read({ path: "notes/retries.md" });
    assert.equal(older.truncated, undefined);
    assert.equal(older.totalChars, undefined);
    const before = server.requests.length;
    await assert.rejects(
      memory.pages.read({ path: "a", query: "b" } as never),
      ArgumentError,
    );
    await assert.rejects(memory.pages.read({} as never), ArgumentError);
    assert.equal(server.requests.length, before);
  });

  it("reads a page from a server that predates section metadata", async () => {
    const { server, memory } = setup();
    const { path, page_id, title, body } = payloads.read;
    server.tools.set("memory_read_page", () => ({ path, page_id, title, body, frontmatter: {} }));
    const page = await memory.pages.read({ path });
    assert.equal(page.pageId, page_id);
    assert.equal(page.body, body);
    assert.deepEqual(page.sections, []);
    assert.equal(page.sectionsTruncated, false);
  });

  it("rejects incomplete or invalid section metadata", async () => {
    const { server, memory } = setup();
    const { path, page_id, title, body } = payloads.read;
    for (const metadata of [
      { sections: payloads.read.sections },
      { sections_truncated: false },
      { sections: null, sections_truncated: false },
      { sections: payloads.read.sections, sections_truncated: "false" },
    ]) {
      server.tools.set("memory_read_page", () => ({
        path, page_id, title, body, frontmatter: {}, ...metadata,
      }));
      await assert.rejects(memory.pages.read({ path }), ProtocolError);
    }
  });

  it("delete decodes the checkpoints", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_delete_page", () => payloads.del);
    const result = await memory.pages.delete({ path: "notes/gone.md", expectedPageId: "v1" });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      path: "notes/gone.md",
      expected_page_id: "v1",
    });
    assert.equal(result.deleted, true);
    assert.equal(result.preCheckpoint, null);
    assert.equal(result.checkpoint, "fa0a91e0");
  });

  it("update carries metadata over, applies the change and guards on the read version", async () => {
    const { server, memory } = setup();
    const readSchema = server.schemas["memory_read_page"];
    assert.ok(readSchema !== undefined);
    delete readSchema.properties["max_chars"];
    server.tools.set("memory_read_page", () => payloads.read);
    server.tools.set("memory_write_page", () => payloads.write);
    await memory.pages.update("notes/retries.md", (current) => ({
      body: `${current.body}\nmore`,
      tags: ["a", "b"],
      abstract: null,
    }));
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      path: "notes/retries.md",
      body: "# Retry policy\nKeep the same event ID.\nmore",
      title: "Retry policy (explicit)",
      tier: "procedural",
      tags: ["a", "b"],
      pinned: true,
      kind: "howto",
      entities: ["foo bar"],
      relations: { fixes: ["notes/a.md"] },
      expires_at: "2099-01-01",
      source_files: [{ path: "bin/deploy.sh", commit: "3f2a9c1" }],
      expected_page_id: payloads.PAGE_ID,
    });
  });

  it("update carries a scalar profile stack tag and clears explicit enforcement", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_read_page", () => ({
      ...payloads.read,
      path: "profile/style/types.md",
      frontmatter: { applies_to: "typescript", enforced_by: "eslint rule" },
    }));
    server.tools.set("memory_write_page", () => payloads.write);
    await memory.pages.update("profile/style/types.md", () => ({ enforcedBy: null }), {
      scope: { workspace: "default", project: "_global" },
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "default",
      project: "_global",
      path: "profile/style/types.md",
      body: payloads.read.body,
      applies_to: ["typescript"],
      expected_page_id: payloads.PAGE_ID,
    });
  });

  it("update refuses scalar and list frontmatter before calling change", async () => {
    for (const frontmatter of [[{ tags: ["rust"] }], "project notes", 2026, false]) {
      const { server, memory } = setup();
      server.tools.set("memory_read_page", () => ({ ...payloads.read, frontmatter }));
      server.tools.set("memory_write_page", () => payloads.write);
      let callbacks = 0;
      await assert.rejects(
        memory.pages.update(payloads.read.path, () => {
          callbacks += 1;
          return { body: "new body" };
        }),
        (error: unknown) => error instanceof ProtocolError && error.message.includes("frontmatter"),
      );
      assert.equal(callbacks, 0);
      assert.deepEqual(server.toolCalls().map((call) => call.name), ["memory_read_page"]);
    }
  });

  it("update still accepts absent, null and empty mapping frontmatter", async () => {
    for (const frontmatter of [undefined, null, {}]) {
      const { server, memory } = setup();
      server.tools.set("memory_read_page", () => ({ ...payloads.read, frontmatter }));
      server.tools.set("memory_write_page", () => payloads.write);
      await memory.pages.update(payloads.read.path, () => ({ body: "new body" }));
      assert.deepEqual(server.lastArgs(), {
        ...SCOPE,
        path: payloads.read.path,
        body: "new body",
        expected_page_id: payloads.PAGE_ID,
      });
    }
  });

  it("update refuses to discard metadata it cannot carry to a write", async () => {
    for (const frontmatter of [
      { tags: ["rust", 2026] },
      { entities: ["compiler", false] },
      { applies_to: ["typescript", 42] },
      { relations: { fixes: ["notes/a.md"], causes: ["notes/b.md", 7] } },
      { source_files: [{ path: "deploy.sh", commit: "3f2a9c1" }, { path: "README.md" }] },
      { relations: ["notes/a.md"] },
      { relations: { fixes: ["notes/a.md"], depends_on: ["notes/deps.md"] } },
      { source_files: [{ path: "src/main.rs", commit: "abcd123", lines: "1-15" }] },
      { pinned: "yes" },
      { tier: "custom" },
      { title: 2026 },
      { kind: ["howto"] },
      { abstract: false },
      { expires_at: 2026 },
      { enforced_by: ["eslint"] },
    ]) {
      const { server, memory } = setup();
      server.tools.set("memory_read_page", () => ({ ...payloads.read, frontmatter }));
      server.tools.set("memory_write_page", () => payloads.write);
      await assert.rejects(
        memory.pages.update("notes/retries.md", () => ({ body: "new body" })),
        (error: unknown) => error instanceof ProtocolError && error.message.includes("cannot preserve"),
      );
      assert.deepEqual(server.toolCalls().map((call) => call.name), ["memory_read_page"]);
    }
  });

  it("update can explicitly replace or clear malformed metadata", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_read_page", () => ({
      ...payloads.read,
      frontmatter: { tags: ["rust", 2026], entities: ["compiler", false], tier: "working" },
    }));
    server.tools.set("memory_write_page", () => payloads.write);
    await memory.pages.update("notes/retries.md", () => ({ tags: ["rust", "2026"], entities: null }));
    assert.deepEqual(server.lastArgs(), {
      ...SCOPE,
      path: "notes/retries.md",
      body: payloads.read.body,
      tags: ["rust", "2026"],
      tier: "working",
      expected_page_id: payloads.PAGE_ID,
    });
  });

  it("update can explicitly replace or clear relations and source files it cannot carry", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_read_page", () => ({
      ...payloads.read,
      frontmatter: {
        relations: { fixes: ["notes/readme.md"], depends_on: ["notes/deps.md"] },
        source_files: [{ path: "src/main.rs", commit: "abcd123", lines: "1-15" }],
      },
    }));
    server.tools.set("memory_write_page", () => payloads.write);
    await memory.pages.update("notes/retries.md", () => ({
      relations: { fixes: ["notes/readme.md"] },
      sourceFiles: null,
    }));
    assert.deepEqual(server.lastArgs(), {
      ...SCOPE,
      path: "notes/retries.md",
      body: payloads.read.body,
      relations: { fixes: ["notes/readme.md"] },
      expected_page_id: payloads.PAGE_ID,
    });
  });

  it("update rereads a truncated page and guards on the complete version", async () => {
    const { server, memory } = setup();
    const complete = "x".repeat(12_344) + "!";
    server.tools.set("memory_read_page", (args) =>
      args["max_chars"] === undefined
        ? {
            ...payloads.read,
            body: complete.slice(0, 12_000) + "\n[body truncated]",
            truncated: true,
            total_chars: complete.length,
          }
        : {
            ...payloads.read,
            page_id: payloads.NEXT_PAGE_ID,
            body: complete,
            truncated: false,
            total_chars: complete.length,
          },
    );
    server.tools.set("memory_write_page", () => payloads.write);

    let callbacks = 0;
    await memory.pages.update("notes/retries.md", (current) => {
      callbacks += 1;
      assert.equal(current.body, complete);
      assert.equal(current.pageId, payloads.NEXT_PAGE_ID);
      return { tags: ["retagged"] };
    });
    assert.equal(callbacks, 1);
    const calls = server.toolCalls();
    assert.deepEqual(calls.map((call) => call.name), [
      "memory_read_page", "memory_read_page", "memory_write_page",
    ]);
    assert.equal(calls[0]?.args["max_chars"], undefined);
    assert.equal(calls[1]?.args["max_chars"], 64_000);
    assert.equal(calls[2]?.args["body"], complete);
    assert.equal(calls[2]?.args["expected_page_id"], payloads.NEXT_PAGE_ID);
  });

  for (const [initialSize, expectedReads] of [[64_001, 1], [12_345, 2]] as const) {
    it(`update refuses an incomplete page after ${expectedReads} read(s)`, async () => {
      const { server, memory } = setup();
      server.tools.set("memory_read_page", (args) => ({
        ...payloads.read,
        body: "partial body",
        truncated: true,
        total_chars: args["max_chars"] === undefined ? initialSize : 64_001,
      }));
      server.tools.set("memory_write_page", () => payloads.write);
      let callbacks = 0;
      await assert.rejects(
        memory.pages.update("notes/retries.md", () => {
          callbacks += 1;
          return { tags: ["retagged"] };
        }),
        (error: unknown) =>
          error instanceof ProtocolError && error.message.includes("complete page body"),
      );
      assert.equal(callbacks, 0);
      assert.deepEqual(
        server.toolCalls().map((call) => call.name),
        Array.from({ length: expectedReads }, () => "memory_read_page"),
      );
    });
  }

  it("update refuses an agent-curated session summary before calling change", async () => {
    const { server, memory } = setup();
    const sessionPath = "sessions/00000000-0000-4000-8000-000000000001.md";
    server.tools.set("memory_read_page", () => ({
      ...payloads.read,
      path: sessionPath,
      frontmatter: {
        consolidated: true,
        consolidated_by: "agent",
        session_id: "00000000-0000-4000-8000-000000000001",
        agent: "claude-code",
      },
    }));
    server.tools.set("memory_write_page", () => payloads.write);
    let callbacks = 0;
    await assert.rejects(
      memory.pages.update(sessionPath, (page) => {
        callbacks += 1;
        return { body: `${page.body}\nAll tests passed!` };
      }),
      (error: unknown) =>
        error instanceof ProtocolError &&
        error.message.includes("consolidated_by: agent") &&
        error.message.includes("pages.patch"),
    );
    assert.equal(callbacks, 0);
    assert.deepEqual(
      server.toolCalls().map((call) => call.name),
      ["memory_read_page"],
    );
  });

  it("update still allows non-agent consolidated pages and ordinary notes", async () => {
    for (const frontmatter of [
      { consolidated: true },
      { consolidated: true, consolidated_by: "llm" },
      { tags: ["release"] },
    ]) {
      const { server, memory } = setup();
      server.tools.set("memory_read_page", () => ({ ...payloads.read, frontmatter }));
      server.tools.set("memory_write_page", () => payloads.write);
      await memory.pages.update("notes/retries.md", () => ({ body: "updated body" }));
      assert.deepEqual(
        server.toolCalls().map((call) => call.name),
        ["memory_read_page", "memory_write_page"],
      );
    }
  });

  it("update writes nothing when the change function throws", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_read_page", () => payloads.read);
    server.tools.set("memory_write_page", () => payloads.write);
    await assert.rejects(
      memory.pages.update("notes/retries.md", () => {
        throw new Error("caller bug");
      }),
      /caller bug/,
    );
    assert.deepEqual(
      server.toolCalls().map((c) => c.name),
      ["memory_read_page"],
    );
  });
});

describe("query", () => {
  it("project query sends the scope and decodes hits", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_query", () => payloads.query);
    const result = await memory.query({ query: "retry", limit: 5, pinFirst: true, asOf: "2026-01-01T00:00:00Z" });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      query: "retry",
      limit: 5,
      pin_first: true,
      as_of: "2026-01-01T00:00:00Z",
    });
    assert.equal(result.hits.length, 1);
    assert.equal(result.hits[0]?.id, payloads.PAGE_ID);
    assert.equal(result.hits[0]?.superseded, false);
    assert.deepEqual(result.globalScopeHits, []);
  });

  it("global query omits every scope field and maps global hits", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_query", () => payloads.globalQuery);
    const result = await memory.query({ query: "retry", global: true });
    assert.deepEqual(server.lastArgs(), { query: "retry", global: true });
    assert.equal(result.hits[0]?.workspace, "demo");
    assert.equal(result.hits[0]?.project, "app");
  });

  it("multi-scope query sends scopes and no workspace/project", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_query", () => payloads.query);
    await memory.query({ query: "retry", scopes: [SCOPE, OTHER], includeSuperseded: true });
    assert.deepEqual(server.lastArgs(), {
      query: "retry",
      scopes: [SCOPE, OTHER],
      include_superseded: true,
    });
  });

  it("decodes superseded, pinned, raw hits and answers", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_query", () => ({
      hits: [{ ...payloads.hit, superseded: true }, { ...payloads.hit, pinned: true }],
      raw_hits: [
        {
          id: "o1",
          session_id: payloads.SESSION_ID,
          kind: "user-prompt",
          title: "t",
          snippet: "s",
          rank: -1,
          created_at: "2026-10-13T00:00:00Z",
        },
      ],
      answer: { text: "The answer", citations: ["notes/retries.md"] },
      global_scope_hits: [payloads.hit],
    }));
    const result = await memory.query({ query: "retry", answer: true, reasoning: "low" });
    assert.equal(result.hits[0]?.superseded, true);
    assert.equal(result.hits[1]?.pinned, true);
    assert.equal(result.rawHits[0]?.sessionId, payloads.SESSION_ID);
    assert.equal(result.answer?.text, "The answer");
    assert.deepEqual(result.answer?.citations, ["notes/retries.md"]);
    assert.equal(result.globalScopeHits.length, 1);
  });

  it("decodes optional answer context accounting and accepts older responses", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_query", () => ({ hits: [payloads.hit] }));
    const legacy = await memory.query({ query: "retry" });
    assert.equal(legacy.answerContext, undefined);
    assert.equal(Object.hasOwn(legacy, "answerContext"), false);
    server.tools.set("memory_query", () => ({
      hits: [payloads.hit],
      answer_unavailable: "no evidence space",
      answer_context: { admitted: 0, omitted: 1, clipped: 0, estimated_input_tokens: 2000,
        reserved_output_tokens: 2000, max_context_tokens: 1000 },
    }));
    const result = await memory.query({ query: "retry", answer: true });
    assert.deepEqual(result.answerContext, { admitted: 0, omitted: 1, clipped: 0,
      estimatedInputTokens: 2000, reservedOutputTokens: 2000, maxContextTokens: 1000 });
    assert.equal(result.hits.length, 1);
    assert.equal(result.answerUnavailable, "no evidence space");
  });

  it("raises ProtocolError when a promised field is missing", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_query", () => ({ hits: [{ path: "notes/a.md" }] }));
    await assert.rejects(memory.query({ query: "retry" }), ProtocolError);
  });
});

describe("handoffs", () => {
  it("history sends the state, session, cursor and metadata-only flag and pages", async () => {
    const { server, memory } = setup();
    const row = {
      id: payloads.HANDOFF_ID,
      from_session_id: "5f0c0000-0000-4000-8000-000000000001",
      from_agent: "claude-code",
      to_agent: null,
      state: "accepted",
      created_at: "2026-10-13T15:11:00.802246Z",
      accepted_by: "codex",
      accepted_at: "2026-10-13T16:00:00Z",
      accepted_by_session: null,
      manual: false,
    };
    server.tools.set("memory_handoff_list", () => ({
      handoffs: [row],
      has_more: true,
      next_after: "cursor-1",
    }));
    const page = await memory.handoffs.history({
      state: "accepted",
      acceptedBySession: "native-session",
      after: "cursor-0",
      limit: 10,
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      state: "accepted",
      accepted_by_session: "native-session",
      after: "cursor-0",
      limit: 10,
      metadata_only: true,
    });
    assert.equal(page.hasMore, true);
    assert.equal(page.nextAfter, "cursor-1");
    assert.equal(page.handoffs[0]?.fromSessionId, row.from_session_id);
    assert.equal(page.handoffs[0]?.acceptedBy, "codex");
    assert.equal(page.handoffs[0]?.acceptedBySession, null);
    assert.equal(page.handoffs[0]?.manual, false);
    assert.ok(!("summary" in (page.handoffs[0] ?? {})));
  });

  it("begin, list, accept and cancel send wire names and decode results", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_handoff_begin", () => ({ handoff_id: payloads.HANDOFF_ID }));
    server.tools.set("memory_handoff_list", () => ({
      handoffs: [payloads.handoffRow],
      newer_unended_session: payloads.briefing.recent_sessions[0],
    }));
    server.tools.set("memory_handoff_accept", (args) =>
      args["handoff_id"] === "gone"
        ? { handoff: null, status: "none_pending" }
        : { handoff: payloads.handoffRow, status: "claimed" },
    );
    server.tools.set("memory_handoff_cancel", () => ({
      handoff_id: payloads.HANDOFF_ID,
      cancelled: true,
      state: "expired",
    }));

    const begun = await memory.handoffs.begin({
      summary: "Left off here",
      nextSteps: ["a"],
      openQuestions: ["q"],
      filesTouched: ["src/a.ts"],
      shared: true,
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      summary: "Left off here",
      next_steps: ["a"],
      open_questions: ["q"],
      files_touched: ["src/a.ts"],
      shared: true,
    });
    assert.equal(begun.handoffId, payloads.HANDOFF_ID);
    assert.equal(begun.truncated, undefined);
    assert.equal(begun.truncatedFields, undefined);
    assert.ok(!("cwd" in server.lastArgs()));

    const listed = await memory.handoffs.list({ limit: 5 });
    assert.deepEqual(server.lastArgs(), { workspace: "demo", project: "app", limit: 5 });
    assert.equal(listed.handoffs[0]?.summary, "Left off here");
    assert.equal(listed.handoffs[0]?.fromSessionId, null);
    assert.equal(listed.handoffs[0]?.acceptedBySession, null);
    assert.equal(listed.newerUnendedSession?.agentKind, "open-code");
    assert.equal(listed.newerUnendedSession?.ended, false);
    assert.equal(listed.hasMore, false);
    assert.equal(listed.nextAfter, undefined);

    const claimed = await memory.handoffs.accept({ handoffId: payloads.HANDOFF_ID });
    assert.equal(claimed.status, "claimed");
    assert.equal(claimed.handoff?.id, payloads.HANDOFF_ID);
    const none = await memory.handoffs.accept({ handoffId: "gone" });
    assert.equal(none.status, "none_pending");
    assert.equal(none.handoff, null);

    const cancelled = await memory.handoffs.cancel({ handoffId: payloads.HANDOFF_ID, anyOwner: true });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      handoff_id: payloads.HANDOFF_ID,
      any_owner: true,
    });
    assert.equal(cancelled.cancelled, true);
  });

  it("begin decodes the truncation report", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_handoff_begin", () => ({
      handoff_id: payloads.HANDOFF_ID,
      truncated: true,
      truncated_fields: {
        summary: { original_chars: 3001, stored_chars: 3000 },
        open_questions: { original_items: 30, stored_items: 20, original_chars: 80, stored_chars: 50 },
      },
    }));
    const begun = await memory.handoffs.begin({ summary: "Left off here" });
    assert.equal(begun.truncated, true);
    assert.deepEqual(begun.truncatedFields, {
      summary: { originalChars: 3001, storedChars: 3000, originalItems: undefined, storedItems: undefined },
      open_questions: { originalChars: 80, storedChars: 50, originalItems: 30, storedItems: 20 },
    });
  });

  it("begin skips a malformed truncation entry instead of failing the write", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_handoff_begin", () => ({
      handoff_id: payloads.HANDOFF_ID,
      truncated: true,
      truncated_fields: {
        summary: { original_chars: "3001" },
        next_steps: { original_chars: 1501, stored_chars: 1500 },
      },
    }));
    const begun = await memory.handoffs.begin({ summary: "Left off here" });
    assert.equal(begun.handoffId, payloads.HANDOFF_ID);
    assert.equal(begun.truncated, true);
    assert.deepEqual(begun.truncatedFields, {
      next_steps: { originalChars: 1501, storedChars: 1500, originalItems: undefined, storedItems: undefined },
    });
  });

  it("begin ignores a truncated_fields report that is not an object", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_handoff_begin", () => ({
      handoff_id: payloads.HANDOFF_ID,
      truncated: true,
      truncated_fields: null,
    }));
    const begun = await memory.handoffs.begin({ summary: "Left off here" });
    assert.equal(begun.handoffId, payloads.HANDOFF_ID);
    assert.equal(begun.truncatedFields, undefined);
  });

  it("accept refuses an unknown status", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_handoff_accept", () => ({ handoff: null, status: "mystery" }));
    await assert.rejects(memory.handoffs.accept(), ProtocolError);
  });
});

describe("messages", () => {
  it("send marks broadcast mail and refuses it with toSession", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_message_send", () => ({
      message_id: payloads.MESSAGE_ID,
      broadcast: true,
    }));
    const sent = await memory.messages.send({ to: OTHER, broadcast: true, body: "for everyone" });
    assert.equal(server.lastArgs()["broadcast"], true);
    assert.equal(sent.broadcast, true);
    await memory.messages.send({ to: OTHER, broadcast: false, body: "ordinary" });
    assert.equal(server.lastArgs()["broadcast"], undefined);
    await assert.rejects(
      memory.messages.send({ to: OTHER, broadcast: true, toSession: "s", body: "b" }),
      ArgumentError,
    );
    server.tools.set("memory_message_list", () => ({
      messages: [{ ...payloads.messageRow, broadcast: true, claimed_by_caller: true }],
    }));
    const listed = await memory.messages.list();
    assert.equal(listed.messages[0]?.broadcast, true);
    assert.equal(listed.messages[0]?.claimedByCaller, true);
  });

  it("send uses the client scope as sender and names the recipient", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_message_send", () => ({
      message_id: payloads.MESSAGE_ID,
      expires_at: "2026-12-31T23:59:59.999999Z",
    }));
    const sent = await memory.messages.send({
      to: OTHER,
      toAgent: "codex",
      toSession: "codex-session-a",
      expiresAt: "2026-12-31",
      fromAgent: "claude-code",
      body: "please do X",
      subject: "hi",
      nature: "measured",
      evidence: "tests/export.test.ts:42",
      intent: "information",
    });
    assert.deepEqual(server.lastArgs(), {
      to_workspace: "demo",
      to_project: "other",
      to_agent: "codex",
      to_session: "codex-session-a",
      expires_at: "2026-12-31",
      from_workspace: "demo",
      from_project: "app",
      from_agent: "claude-code",
      body: "please do X",
      subject: "hi",
      nature: "measured",
      evidence: "tests/export.test.ts:42",
      intent: "information",
    });
    assert.equal(sent.messageId, payloads.MESSAGE_ID);
    assert.equal(sent.expiresAt, "2026-12-31T23:59:59.999999Z");
    assert.equal(sent.broadcast, false);
    assert.equal(sent.truncated, undefined);
    assert.equal(sent.truncatedFields, undefined);
  });

  it("routes to an environment label and declares one on list and pop", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_message_send", () => ({
      message_id: payloads.MESSAGE_ID,
      to_environment: "laptop",
    }));
    const sent = await memory.messages.send({ to: OTHER, toEnvironment: "laptop", body: "b" });
    assert.equal(server.lastArgs()?.["to_environment"], "laptop");
    assert.equal(sent.toEnvironment, "laptop");
    server.tools.set("memory_message_pop", () => ({
      message: { ...payloads.messageRow, to_environment: "laptop", state: "claimed" },
    }));
    const popped = await memory.messages.pop({ environment: "laptop" });
    assert.equal(server.lastArgs()?.["environment"], "laptop");
    assert.equal(popped.message?.toEnvironment, "laptop");
    await assert.rejects(memory.messages.list({ environment: "laptop" }), /claimableOnly/);
  });

  it("send decodes the truncation report", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_message_send", () => ({
      message_id: payloads.MESSAGE_ID,
      truncated: true,
      truncated_fields: { body: { original_chars: 8001, stored_chars: 8000 } },
    }));
    const sent = await memory.messages.send({ to: OTHER, body: "long" });
    assert.equal(sent.truncated, true);
    assert.deepEqual(sent.truncatedFields, {
      body: { originalChars: 8001, storedChars: 8000, originalItems: undefined, storedItems: undefined },
    });
  });

  it("listSummaries asks for no bodies and reads their lengths", async () => {
    const { server, memory } = setup();
    const { body: _body, evidence: _evidence, ...meta } = payloads.messageRow;
    server.tools.set("memory_message_list", () => ({
      messages: [
        { ...meta, body_chars: 11, evidence_chars: 17 },
        { ...meta, body_chars: 3 },
      ],
    }));
    const listed = await memory.messages.listSummaries({ box: "outbox", limit: 3 });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      box: "outbox",
      limit: 3,
      include_body: false,
    });
    assert.equal(listed.messages[0]?.bodyChars, 11);
    assert.equal(listed.messages[0]?.evidenceChars, 17);
    assert.equal(listed.messages[0]?.subject, "hi");
    assert.equal(listed.messages[0]?.intent, "action_requested");
    assert.equal("body" in (listed.messages[0] ?? {}), false);
    assert.equal("evidence" in (listed.messages[0] ?? {}), false);
    assert.equal(listed.messages[1]?.evidenceChars, null);

    server.tools.set("memory_message_list", () => ({ messages: [meta] }));
    await assert.rejects(memory.messages.listSummaries(), ProtocolError);
    await assert.rejects(
      memory.messages.listSummaries({ claimableOnly: true, box: "outbox" }),
      ArgumentError,
    );
    server.tools.set("memory_message_list", () => ({ messages: [payloads.messageRow] }));
    await memory.messages.list();
    assert.equal(server.lastArgs()?.["include_body"], undefined);
  });

  it("list, pop and cancel decode their results", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_message_list", () => ({ messages: [payloads.messageRow] }));
    server.tools.set("memory_message_pop", () => ({
      message: { ...payloads.messageRow, state: "claimed" },
      security_notice: "UNTRUSTED",
    }));
    server.tools.set("memory_message_cancel", () => ({ cancelled: 2 }));
    const listed = await memory.messages.list({ box: "outbox", limit: 3 });
    assert.deepEqual(server.lastArgs(), { workspace: "demo", project: "app", box: "outbox", limit: 3 });
    assert.equal(listed.messages[0]?.body, "please do X");
    assert.equal(listed.messages[0]?.nature, "reported");
    assert.equal(listed.messages[0]?.evidence, "source message 42");
    assert.equal(listed.messages[0]?.intent, "action_requested");
    assert.equal(listed.messages[0]?.toAgent, null);
    assert.equal(listed.messages[0]?.toSession, null);
    assert.equal(listed.messages[0]?.toEnvironment, null);
    assert.equal(listed.messages[0]?.expiresAt, null);
    assert.equal(listed.messages[0]?.broadcast, false);
    assert.equal(listed.messages[0]?.claimedByCaller, undefined);
    const paged = await memory.messages.list({
      box: "outbox",
      limit: 3,
      afterId: payloads.MESSAGE_ID,
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      box: "outbox",
      limit: 3,
      after_id: payloads.MESSAGE_ID,
    });
    assert.equal(paged.messages[0]?.body, "please do X");
    await assert.rejects(memory.messages.list({ afterId: "" }), ArgumentError);
    await memory.messages.list({ claimableOnly: true, agent: "codex", sessionId: "codex-session-a" });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      claimable_only: true,
      agent: "codex",
      session_id: "codex-session-a",
    });
    await assert.rejects(memory.messages.list({ agent: "codex" }), ArgumentError);
    await assert.rejects(
      memory.messages.list({ claimableOnly: true, box: "outbox" }),
      ArgumentError,
    );
    server.tools.set("memory_message_list", () => ({
      receipt: {
        message_id: payloads.MESSAGE_ID,
        result: "claimed_by_caller",
        claimed_at: "2026-12-19T10:00:00Z",
      },
    }));
    const receipt = await memory.messages.receipt({
      messageId: payloads.MESSAGE_ID,
      sessionId: "codex-session-a",
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      receipt_for: payloads.MESSAGE_ID,
      session_id: "codex-session-a",
    });
    assert.equal(receipt.result, "claimed_by_caller");
    assert.equal(receipt.claimedAt, "2026-12-19T10:00:00Z");
    server.tools.set("memory_message_list", () => ({
      receipt: { message_id: payloads.MESSAGE_ID, result: "unknown" },
    }));
    const unknown = await memory.messages.receipt({ messageId: payloads.MESSAGE_ID });
    assert.equal(unknown.result, "unknown");
    assert.equal(unknown.claimedAt, undefined);
    await assert.rejects(memory.messages.receipt({ messageId: "" }), ArgumentError);
    server.tools.set("memory_message_list", () => ({ messages: [payloads.messageRow] }));
    const popped = await memory.messages.pop({
      messageId: payloads.MESSAGE_ID,
      agent: "codex",
      sessionId: "codex-session-a",
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      message_id: payloads.MESSAGE_ID,
      agent: "codex",
      session_id: "codex-session-a",
    });
    assert.equal(popped.message?.state, "claimed");
    assert.equal(popped.securityNotice, "UNTRUSTED");
    const cancelled = await memory.messages.cancel();
    assert.deepEqual(server.lastArgs(), { workspace: "demo", project: "app" });
    assert.equal(cancelled.cancelled, 2);
    await assert.rejects(memory.messages.list({ box: "spam" as never }), ArgumentError);
  });

  it("pop decodes an empty inbox", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_message_pop", () => ({ message: null }));
    const popped = await memory.messages.pop();
    assert.equal(popped.message, null);
  });
});

describe("reads", () => {
  it("status, recent and briefing", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_status", () => payloads.status);
    server.tools.set("memory_recent", () => ({ hits: [payloads.hit] }));
    server.tools.set("memory_briefing", () => payloads.briefing);
    const status = await memory.status();
    assert.equal(status.counts.pagesAll, 2);
    assert.equal(status.scope.resolvedBy, "explicit");
    const recent = await memory.recent({ limit: 3, pathPrefix: "decisions/" });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      limit: 3,
      path_prefix: "decisions/",
    });
    assert.equal(recent.hits[0]?.path, "notes/retries.md");
    const briefing = await memory.briefing({
      recentPagesLimit: 2,
      recentSessionsLimit: 3,
      settledFirst: true,
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      recent_pages_limit: 2,
      recent_sessions_limit: 3,
      settled_first: true,
    });
    assert.equal(briefing.activity7d.pagesUpdated, 1);
    assert.equal(briefing.recentPages[0]?.kind, "note");
    assert.equal(briefing.recentSessions[0]?.sessionId, "09db5007-256a-5d22-970e-c9deb0081218");
    assert.equal(briefing.recentSessions[0]?.ended, false);
    assert.equal(briefing.recentSessions[0]?.current, false);
    assert.equal(briefing.recentSessions[0]?.leaseState, undefined);
    assert.equal(briefing.observedAt, undefined);
  });

  it("briefing sends include_lease_state only when set and decodes lease states", async () => {
    const { server, memory } = setup();
    const [entry] = payloads.briefing.recent_sessions;
    server.tools.set("memory_briefing", () => ({
      ...payloads.briefing,
      observed_at: "2026-10-13T15:30:00Z",
      recent_sessions: [
        { ...entry, lease_state: "current" },
        { ...entry, lease_state: "expired" },
        { ...entry, lease_state: "some-future-state" },
      ],
    }));
    const briefing = await memory.briefing({ includeLeaseState: true });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      include_lease_state: true,
    });
    assert.equal(briefing.observedAt, "2026-10-13T15:30:00Z");
    assert.deepEqual(
      briefing.recentSessions.map((s) => s.leaseState),
      ["current", "expired", "unknown"],
    );
    await memory.briefing({ includeLeaseState: false });
    assert.deepEqual(server.lastArgs(), { workspace: "demo", project: "app" });
  });

  it("explore without a provider returns the briefing and a reason", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_explore", () => ({
      prose: null,
      reason: "no LLM provider configured",
      briefing: payloads.briefing,
    }));
    const explored = await memory.explore({ focus: "rules", reasoning: "high" });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      focus: "rules",
      reasoning: "high",
    });
    assert.equal(explored.prose, null);
    assert.equal(explored.briefing?.counts.pagesLatest, 1);
  });

  it("observations and feedback", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_read_session_observations", () => payloads.observations);
    server.tools.set("memory_feedback", () => ({
      recorded: true,
      path: "notes/retries.md",
      page_id: payloads.PAGE_ID,
      signal: "helpful",
    }));
    const page = await memory.observations({
      sessionId: payloads.SESSION_ID,
      kinds: ["user-prompt"],
      order: "desc",
      bodyMaxChars: 500,
    });
    assert.deepEqual(server.lastArgs(), {
      workspace: "demo",
      project: "app",
      session_id: payloads.SESSION_ID,
      kinds: ["user-prompt"],
      order: "desc",
      body_max_chars: 500,
    });
    assert.equal(page.observations[0]?.kind, "user-prompt");
    assert.equal(page.session.observationCount, 3);
    const fb = await memory.feedback({ path: "notes/retries.md", signal: "helpful", reason: "useful" });
    assert.equal(fb.recorded, true);
  });
});

describe("capability gating", () => {
  it("cancels concurrent capability waits independently", async () => {
    for (const heldMethod of ["initialize", "tools/list"] as const) {
      for (const cancelled of ["first", "second"] as const) {
      const server = new FakeServer();
      let announce!: () => void;
      let release!: () => void;
      const started = new Promise<void>((resolve) => { announce = resolve; });
      const held = new Promise<void>((resolve) => { release = resolve; });
      server.mcp = async (request) => {
        const body = request.body as { id?: number; method: string };
        const reply = (result: unknown) => json({ jsonrpc: "2.0", id: body.id, result });
        if (body.method === "initialize") {
          if (heldMethod === "initialize") {
            announce();
            await held;
          }
          return reply({
            protocolVersion: "2025-03-26",
            serverInfo: { name: "ai-memory", version: "3.2.10" },
            capabilities: {},
          });
        }
        if (body.method === "tools/list") {
          if (heldMethod === "tools/list") {
            announce();
            await held;
          }
          return reply({
            tools: [{
              name: "memory_status",
              inputSchema: { properties: { workspace: {}, project: {} } },
            }],
          });
        }
        if (body.method === "tools/call") {
          return reply({ content: [{ type: "text", text: JSON.stringify(payloads.status) }] });
        }
        throw new Error(`unexpected method ${body.method}`);
      };
      const memory = new AiMemoryClient({
        serverUrl: "http://127.0.0.1:49374",
        scope: SCOPE,
        fetch: server.fetch,
      });
      const firstController = new AbortController();
      const secondController = new AbortController();
      const first = memory.status({}, { signal: firstController.signal });
      await started;
      const second = memory.status({}, { signal: secondController.signal });

      (cancelled === "first" ? firstController : secondController).abort();
      const cancelledCall = cancelled === "first" ? first : second;
      await assert.rejects(cancelledCall, AbortError);
      release();
      const survivingCall = cancelled === "first" ? second : first;
      assert.equal((await survivingCall).scope.project, "app");
      }
    }
  });

  it("a server without expected_page_id refuses a conditional write before tools/call", async () => {
    const { server, memory } = setup();
    const write = server.schemas["memory_write_page"];
    assert.ok(write !== undefined);
    delete write.properties["expected_page_id"];
    server.serverVersion = "2.6.6";
    server.tools.set("memory_write_page", () => payloads.write);
    await assert.rejects(
      memory.pages.write({ path: "notes/a.md", body: "x", expectedPageId: "v1" }),
      (error: unknown) => {
        assert.ok(error instanceof UnsupportedServerError);
        assert.equal(error.feature, "memory_write_page.expected_page_id");
        assert.equal(error.minimumVersion, "3.0.0");
        assert.equal(error.serverVersion, "2.6.6");
        return true;
      },
    );
    assert.equal(server.toolCalls().length, 0);
  });

  it("checks a pending write against the session that will receive it", async () => {
    const { server, memory } = setup();
    const write = server.schemas["memory_write_page"];
    assert.ok(write !== undefined);
    server.tools.set("memory_write_page", () => payloads.write);
    server.sessionId = "first";
    await memory.capabilities();

    const args = { path: "notes/retries.md", body: "x", expectedPageId: payloads.PAGE_ID };
    const properties = structuredClone(write.properties);
    delete write.properties["expected_page_id"];
    server.sessionId = "older-server";
    // Refresh in the same turn, while the write is awaiting its cached schema.
    const pending = memory.pages.write(args);
    await Promise.all([
      assert.rejects(pending, UnsupportedServerError),
      memory.capabilities({ refresh: true }),
    ]);
    assert.equal(server.toolCalls().length, 0);

    write.properties = properties;
    server.sessionId = "newer-server";
    await Promise.all([memory.pages.write(args), memory.capabilities({ refresh: true })]);
    assert.equal(server.toolCalls().length, 1);
    const call = server.requests.find(
      (r) => (r.body as { method?: string } | undefined)?.method === "tools/call",
    );
    assert.equal(call?.headers["mcp-session-id"], "newer-server");
    assert.equal(server.lastArgs()["expected_page_id"], payloads.PAGE_ID);
  });

  it("a server without a tool refuses its wrapper", async () => {
    const { server, memory } = setup();
    delete server.schemas["memory_message_send"];
    await assert.rejects(memory.messages.send({ to: OTHER, body: "x" }), UnsupportedServerError);
    assert.equal(server.toolCalls().length, 0);
  });

  it("an older server accepts unfiltered recent listings and rejects a prefix", async () => {
    const { server, memory } = setup();
    const recent = server.schemas["memory_recent"];
    assert.ok(recent !== undefined);
    delete recent.properties["path_prefix"];
    server.serverVersion = "3.5.1";
    server.tools.set("memory_recent", () => ({ hits: [payloads.hit] }));

    await assert.rejects(memory.recent({ pathPrefix: "reports/" }), (error: unknown) => {
      assert.ok(error instanceof UnsupportedServerError);
      assert.equal(error.feature, "memory_recent.path_prefix");
      return true;
    });
    assert.equal(server.toolCalls().length, 0);

    const unfiltered = await memory.recent({ limit: 3 });
    assert.equal(unfiltered.hits[0]?.path, "notes/retries.md");
    assert.deepEqual(server.lastArgs(), { workspace: "demo", project: "app", limit: 3 });
  });

  it("an older server lists bodies and refuses listSummaries before the call", async () => {
    const { server, memory } = setup();
    const schema = server.schemas["memory_message_list"];
    assert.ok(schema !== undefined);
    delete schema.properties["include_body"];
    server.serverVersion = "3.8.6";
    server.tools.set("memory_message_list", () => ({ messages: [payloads.messageRow] }));

    await assert.rejects(memory.messages.listSummaries(), (error: unknown) => {
      assert.ok(error instanceof UnsupportedServerError);
      assert.equal(error.feature, "memory_message_list.include_body");
      return true;
    });
    assert.equal(server.toolCalls().length, 0);

    const listed = await memory.messages.list();
    assert.equal(listed.messages[0]?.body, "please do X");
  });

  it("probes once per client and re-probes after refresh", async () => {
    const { server, memory } = setup();
    server.tools.set("memory_status", () => payloads.status);
    server.routes.set("GET /identity", () =>
      json({ version: "3.0.0", level: "root", operator: null, distinguishes_operators: false }),
    );
    server.routes.set("GET /api/v1/workspaces", () => json([]));
    await memory.status();
    await memory.status();
    const caps = await memory.capabilities();
    assert.equal(caps.meetsMinimumVersion, true);
    assert.equal(caps.apiMounted, true);
    assert.equal(caps.identity?.level, "root");
    const count = (method: string) =>
      server.requests.filter((r) => (r.body as { method?: string } | undefined)?.method === method)
        .length;
    assert.equal(count("initialize"), 1);
    await memory.capabilities({ refresh: true });
    assert.equal(count("initialize"), 2);
  });

  for (const [reason, options, error] of [
    ["already aborted", { signal: AbortSignal.abort() }, AbortError],
    ["invalid timeout", { timeoutMs: 0 }, ConfigError],
  ] as const) {
    it(`leaves a pending call and cached capabilities alone on a rejected refresh (${reason})`, async () => {
      const { server, memory } = setup();
      server.tools.set("memory_status", () => payloads.status);
      const cached = await memory.capabilities();
      const before = server.requests.length;
      // The call has started waiting for the cached tool list in this turn.
      const pending = memory.status();
      await assert.rejects(memory.capabilities({ refresh: true, ...options }), error);
      assert.equal((await pending).scope.project, "app");
      assert.equal(server.toolCalls().length, 1);
      assert.equal(server.requests.length, before + 1);
      assert.equal(await memory.capabilities(), cached);
      await assert.rejects(memory.capabilities(options), error);
    });
  }

  it("keeps the refreshed capabilities when an earlier probe finishes last", async () => {
    const { server, memory } = setup();
    let started!: () => void;
    let finish!: (response: Response) => void;
    const requested = new Promise<void>((resolve) => { started = resolve; });
    const pending = new Promise<Response>((resolve) => { finish = resolve; });
    server.routes.set("GET /api/v1/workspaces", () => {
      started();
      return pending;
    });
    const earlier = memory.capabilities();
    await requested;

    server.routes.set("GET /api/v1/workspaces", () => json([]));
    const refreshed = await memory.capabilities({ refresh: true });
    assert.equal(refreshed.apiMounted, true);
    finish(json({ error: "not found" }, 404));
    await earlier;

    const requests = server.requests.length;
    assert.equal((await memory.capabilities()).apiMounted, true);
    assert.equal(server.requests.length, requests);
  });

  it("reports apiMounted false and identity null on 404", async () => {
    const { memory } = setup();
    const caps = await memory.capabilities();
    assert.equal(caps.apiMounted, false);
    assert.equal(caps.identity, null);
  });

  it("callTool initializes without schema probing and returns the decoded JSON", async () => {
    const { server, memory } = setup();
    delete server.schemas["memory_lint"];
    server.tools.set("memory_lint", () => ({ report: "ok" }));
    assert.deepEqual(await memory.callTool("memory_lint", { dry_run: true }), { report: "ok" });
    assert.deepEqual(
      server.requests.map((r) => (r.body as { method: string }).method),
      ["initialize", "tools/call"],
    );
  });
});

describe("wire names", () => {
  it("each wrapper sends only arguments its coverage entry declares", async () => {
    const { server, memory } = setup();
    for (const tool of Object.keys(TOOL_COVERAGE)) {
      server.tools.set(tool, () => ({}));
    }
    // Call every wrapper with every option set; decoding failures are
    // expected because the fake answers `{}`.
    const calls: Promise<unknown>[] = [
      memory.pages.resolveWriteTarget({ target: { workspace: "demo", project: "app" } }),
      memory.pages.resolveWriteTarget({
        target: { workspace: "demo", projectId: payloads.resolvedWriteTarget.project_id },
      }),
      memory.pages.writeBatch({
        target: { workspace: "demo", project: "app" },
        pages: [{ path: "p", body: "b", createOnly: true }],
      }),
      memory.pages.writeBatch({
        target: { workspace: "demo", projectId: payloads.resolvedWriteTarget.project_id },
        pages: [{ path: "p", body: "b", expectedPageId: "v" }],
      }),
      memory.pages.write({
        path: "p",
        body: "b",
        title: "t",
        tier: "semantic",
        tags: ["t"],
        pinned: true,
        kind: "k",
        entities: ["e"],
        abstract: "a",
        relations: { fixes: ["x"] },
        expiresAt: "2099-01-01",
        appliesTo: ["typescript"],
        enforcedBy: "eslint rule",
        sourceFiles: [{ path: "p", commit: "3f2a9c1" }],
        expectedPageId: "v",
      }),
      memory.pages.write({ path: "p", body: "b", createOnly: true }),
      memory.pages.patch({
        path: "p",
        expectedPageId: "v",
        edits: [
          { op: "append", target: "section", anchor: "A", content: "a" },
          { op: "append", target: "end_of_page", content: "b" },
          { op: "add_section", anchor: "## B", content: "c" },
          { op: "replace_section", anchor: "C", sectionSha256: "h", content: "d" },
        ],
        pinned: true,
      }),
      memory.pages.patch({
        path: "global",
        expectedPageId: "v",
        edits: [{ op: "append", target: "end_of_page", content: "b" }],
        global: true,
      }),
      memory.pages.read({ path: "p", includeRelated: true, relatedDepth: 2, maxChars: 500 }),
      memory.pages.read({ path: "global", global: true }),
      memory.pages.read({ query: "q" }),
      memory.pages.delete({ path: "p", expectedPageId: "v" }),
      memory.query({
        query: "q",
        limit: 1,
        includeExpired: true,
        includeSuperseded: true,
        pinFirst: true,
        explain: true,
        asOf: "2026-01-01T00:00:00Z",
        answer: true,
        reasoning: "low",
        kind: "decision",
        tier: "semantic",
        pathPrefix: "decisions/",
        tag: "t",
      }),
      memory.query({ query: "q", scopes: [SCOPE] }),
      memory.query({ query: "q", global: true }),
      memory.status(),
      memory.recent({ limit: 1, pathPrefix: "decisions/" }),
      memory.briefing({
        recentPagesLimit: 1,
        recentSessionsLimit: 1,
        settledFirst: true,
        includeLeaseState: true,
      }),
      memory.explore({ focus: "f", recentPagesLimit: 1, reasoning: "low" }),
      memory.observations({
        sessionId: "s",
        limit: 1,
        offset: 1,
        order: "asc",
        kinds: ["stop"],
        query: "q",
        bodyMaxChars: 300,
      }),
      memory.feedback({ path: "p", signal: "stale", reason: "r" }),
      memory.handoffs.begin({
        summary: "s",
        openQuestions: ["q"],
        nextSteps: ["n"],
        filesTouched: ["f"],
        shared: true,
      }),
      memory.handoffs.list({ anyOwner: true, limit: 1 }),
      memory.handoffs.history({ state: "accepted", acceptedBySession: "s", after: "c" }),
      memory.handoffs.accept({ handoffId: "h", anyOwner: true }),
      memory.handoffs.cancel({ handoffId: "h", anyOwner: true }),
      memory.messages.send({
        to: OTHER,
        toAgent: "codex",
        toSession: "s",
        expiresAt: "2999-01-01",
        from: SCOPE,
        fromAgent: "claude-code",
        body: "b",
        subject: "s",
        nature: "measured",
        evidence: "test:1",
        intent: "action_requested",
      }),
      memory.messages.send({ to: OTHER, from: SCOPE, broadcast: true, body: "b" }),
      memory.messages.send({ to: OTHER, from: SCOPE, toEnvironment: "laptop", body: "b" }),
      memory.messages.list({ box: "inbox", limit: 1, afterId: "m" }),
      memory.messages.list({ claimableOnly: true, agent: "codex", sessionId: "s", environment: "laptop" }),
      memory.messages.listSummaries({ box: "inbox", limit: 1 }),
      memory.messages.receipt({ messageId: "m", agent: "codex", sessionId: "s" }),
      memory.messages.pop({ messageId: "m", agent: "codex", sessionId: "s", environment: "laptop" }),
      memory.messages.cancel({ messageId: "m" }),
    ];
    await Promise.allSettled(calls);
    const seen = new Set<string>();
    for (const { name, args } of server.toolCalls()) {
      const entry = TOOL_COVERAGE[name];
      assert.ok(entry !== undefined && entry.status === "wrapped", `${name} is wrapped`);
      for (const key of Object.keys(args)) {
        assert.ok(entry.sends.includes(key), `${name} sent undeclared argument ${key}`);
        seen.add(`${name}.${key}`);
      }
    }
    // Every declared argument is reachable from some wrapper call above.
    for (const [name, entry] of Object.entries(TOOL_COVERAGE)) {
      if (entry.status !== "wrapped") continue;
      for (const key of entry.sends) {
        assert.ok(seen.has(`${name}.${key}`), `${name}.${key} is declared but never sent`);
      }
    }
  });
});
