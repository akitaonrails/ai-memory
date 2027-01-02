/**
 * {@link AiMemoryClient} and its namespaces.
 *
 * @module
 */

import { ApiNamespace } from "./api.js";
import {
  decodeIdentity,
  probeApi,
  probeIdentity,
  type Identity,
  type ServerCapabilities,
} from "./capabilities.js";
import { argsObject, Core, requireText, wire } from "./core.js";
import {
  answeredScope,
  array,
  bool,
  briefing,
  flag,
  handoff,
  handoffMetadata,
  list,
  message,
  messageSummary,
  nullableStr,
  num,
  observationHit,
  observationsResult,
  optStr,
  queryHit,
  record,
  relatedPage,
  requiredList,
  sessionActivity,
  similarExistingPages,
  statusCounts,
  str,
  truncation,
  untrusted,
} from "./decode.js";
import { ArgumentError, ProtocolError, ScopeError } from "./errors.js";
import { validateScope, validateScopes, type Scope } from "./scope.js";
import { Transport, validateCallOptions, type CallOptions, type ConnectionOptions } from "./transport.js";
import type {
  AcceptHandoffArgs,
  AcceptHandoffResult,
  BeginHandoffArgs,
  BeginHandoffResult,
  Briefing,
  BriefingArgs,
  BatchWritePage,
  CancelHandoffArgs,
  CancelHandoffResult,
  CancelMessageArgs,
  CancelMessageResult,
  DeletePageArgs,
  DeletePageResult,
  ExploreArgs,
  ExploreResult,
  FeedbackArgs,
  FeedbackResult,
  HandoffHistoryArgs,
  HandoffHistoryResult,
  ListHandoffsArgs,
  ListHandoffsResult,
  ListMessagesArgs,
  ListMessageSummariesResult,
  ListMessagesResult,
  MessageReceipt,
  MessageReceiptArgs,
  ObservationsArgs,
  ObservationsResult,
  Page,
  PageChange,
  PageMetadata,
  PagePatchEdit,
  PatchPageArgs,
  PatchPageResult,
  PopMessageArgs,
  ProjectQueryArgs,
  PopMessageResult,
  QueryArgs,
  QueryResult,
  Raw,
  ReadPageArgs,
  ResolveWriteTargetArgs,
  ResolvedWriteTarget,
  RecentArgs,
  RecentResult,
  RelationName,
  ScopedArgs,
  SendMessageArgs,
  SendMessageResult,
  StatusResult,
  Tier,
  UpdatePageOptions,
  WritePageArgs,
  WritePageResult,
  WritePagesBatchArgs,
  WritePagesBatchResult,
} from "./types.js";

/** Options of {@link AiMemoryClient}. */
export interface ClientOptions extends ConnectionOptions {
  /** Default scope for project calls. A call's own `scope` overrides it. */
  scope?: Scope;
}

/** Options of {@link AiMemoryClient.capabilities}. */
export interface CapabilitiesOptions extends CallOptions {
  /** Probe the server again instead of returning the cached report. */
  refresh?: boolean;
}

/** Options of {@link AiMemoryClient.callTool}. */
export interface CallToolOptions extends CallOptions {
  /**
   * Declare the tool read-only, so a timeout or abort is reported with
   * `uncertain: false`. Default false: an unknown tool may change state.
   */
  readOnly?: boolean;
}

const TIERS: readonly string[] = ["working", "episodic", "semantic", "procedural"];
const RELATIONS: readonly RelationName[] = ["causes", "fixes", "contradicts"];
// The maximum memory_read_page accepts for max_chars.
const MAX_PAGE_UPDATE_READ_CHARS = 64_000;

function scopeWire(scope: Scope): { workspace: string; project: string } {
  return { workspace: scope.workspace, project: scope.project };
}

function existingTargetWire(
  target: unknown,
  where: string,
): { workspace: string; project?: string; project_id?: string } {
  const value = argsObject(target as object, `${where}.target`) as Record<string, unknown>;
  const workspace = requireText(value["workspace"], "target.workspace", where);
  const project = value["project"];
  const projectId = value["projectId"];
  if ((project === undefined) === (projectId === undefined)) {
    throw new ArgumentError(`${where}: target needs exactly one of project or projectId`);
  }
  if (project !== undefined) {
    return { workspace, project: requireText(project, "target.project", where) };
  }
  return { workspace, project_id: requireText(projectId, "target.projectId", where) };
}

/** The metadata a page's frontmatter carries, in write-argument form. */
function metadataFromFrontmatter(frontmatter: Raw, change: PageChange): PageMetadata {
  const meta: PageMetadata = {};
  // A whole-page write clears omitted fields. Only an explicit replacement
  // or removal lets us skip a value we cannot send back to the server.
  const checkOmission = (field: keyof PageMetadata, value: unknown): void => {
    if (value !== undefined && value !== null && change[field] === undefined) {
      throw new ProtocolError(
        `pages.update cannot preserve ${field}. Replace it or clear it explicitly with null.`,
      );
    }
  };
  const text = (field: keyof PageMetadata, key: string = field): string | undefined => {
    const value = frontmatter[key];
    if (typeof value === "string") return value;
    checkOmission(field, value);
    return undefined;
  };
  const texts = (field: keyof PageMetadata, key: string = field): string[] | undefined => {
    const value = frontmatter[key];
    if (field === "appliesTo" && typeof value === "string") return [value];
    if (Array.isArray(value) && value.every((item) => typeof item === "string")) return value;
    checkOmission(field, value);
    return undefined;
  };
  const title = text("title");
  if (title !== undefined) meta.title = title;
  const tier = text("tier");
  if (tier !== undefined) {
    if (TIERS.includes(tier)) meta.tier = tier as Tier;
    else checkOmission("tier", tier);
  }
  const tags = texts("tags");
  if (tags !== undefined) meta.tags = tags;
  const pinned = frontmatter["pinned"];
  if (pinned === true) meta.pinned = true;
  else if (pinned !== false) checkOmission("pinned", pinned);
  const kind = text("kind");
  if (kind !== undefined) meta.kind = kind;
  const entities = texts("entities");
  if (entities !== undefined) meta.entities = entities;
  const abstractText = text("abstract");
  if (abstractText !== undefined) meta.abstract = abstractText;
  const expiresAt = text("expiresAt", "expires_at");
  if (expiresAt !== undefined) meta.expiresAt = expiresAt;
  const appliesTo = texts("appliesTo", "applies_to");
  if (appliesTo !== undefined) meta.appliesTo = appliesTo;
  const enforcedBy = text("enforcedBy", "enforced_by");
  if (enforcedBy !== undefined) meta.enforcedBy = enforcedBy;
  const relations = frontmatter["relations"];
  if (relations !== null && typeof relations === "object" && !Array.isArray(relations)) {
    const kept: Partial<Record<RelationName, string[]>> = {};
    for (const name of RELATIONS) {
      const targets = (relations as Record<string, unknown>)[name];
      if (Array.isArray(targets) && targets.every((item) => typeof item === "string")) {
        kept[name] = targets as string[];
      } else {
        checkOmission("relations", targets);
      }
    }
    // A write accepts only the known relation names; an extra one would be lost.
    for (const [name, targets] of Object.entries(relations)) {
      if (!(RELATIONS as readonly string[]).includes(name)) checkOmission("relations", targets);
    }
    if (Object.keys(kept).length > 0) meta.relations = kept;
  } else {
    checkOmission("relations", relations);
  }
  const sourceFiles = frontmatter["source_files"];
  if (
    Array.isArray(sourceFiles) &&
    sourceFiles.every(
      (item) =>
        item !== null &&
        typeof item === "object" &&
        typeof (item as Raw)["path"] === "string" &&
        typeof (item as Raw)["commit"] === "string" &&
        // A write takes only path and commit; any other key would be lost.
        Object.entries(item as Raw).every(
          ([key, value]) => key === "path" || key === "commit" || value === undefined || value === null,
        ),
    )
  ) {
    meta.sourceFiles = (sourceFiles as Raw[]).map((item) => ({
      path: item["path"] as string,
      commit: item["commit"] as string,
    }));
  } else {
    checkOmission("sourceFiles", sourceFiles);
  }
  return meta;
}

/**
 * Page tools: write, read, delete and a read-modify-write `update`.
 * Reach it through {@link AiMemoryClient.pages}.
 */
export class PagesNamespace {
  readonly #core: Core;

  /** @internal */
  constructor(core: Core) {
    this.#core = core;
  }

  /**
   * Verify write access to an exact existing destination and return its
   * canonical name and stable id. The operation never creates or promotes a
   * scope. Bulk importers should resolve every destination before writing.
   */
  async resolveWriteTarget(
    args: ResolveWriteTargetArgs,
    options?: CallOptions,
  ): Promise<ResolvedWriteTarget> {
    const where = "pages.resolveWriteTarget";
    const a = argsObject(args, where);
    const decoded = await this.#core.invoke(
      "memory_resolve_write_target",
      existingTargetWire(a.target, where),
      false,
      options,
    );
    const o = record(decoded, "memory_resolve_write_target");
    return {
      workspace: str(o, "workspace", "memory_resolve_write_target"),
      project: str(o, "project", "memory_resolve_write_target"),
      projectId: str(o, "project_id", "memory_resolve_write_target"),
      raw: o,
    };
  }

  /**
   * Atomically write one to 100 complete page versions into one existing
   * project. Every entry must use `createOnly` or `expectedPageId`; one
   * mismatch leaves the entire batch unchanged.
   */
  async writeBatch(
    args: WritePagesBatchArgs,
    options?: CallOptions,
  ): Promise<WritePagesBatchResult> {
    const where = "pages.writeBatch";
    const a = argsObject(args, where);
    const target = existingTargetWire(a.target, where);
    if (!Array.isArray(a.pages) || a.pages.length === 0 || a.pages.length > 100) {
      throw new ArgumentError(`${where}: pages must contain 1-100 entries`);
    }
    const pages = a.pages.map((page: BatchWritePage, index: number) => {
      const itemWhere = `${where}.pages[${index}]`;
      const item = argsObject(page, itemWhere);
      requireText(item.path, "path", itemWhere);
      if (typeof item.body !== "string") {
        throw new ArgumentError(`${itemWhere}: body must be a string`);
      }
      // A reused single-page object can satisfy BatchWritePage with extra
      // fields. Omitting those fields on a whole-page write clears them.
      const metadata: PageMetadata = item;
      if (metadata.appliesTo !== undefined || metadata.enforcedBy !== undefined) {
        throw new ArgumentError(`${itemWhere}: use pages.write for appliesTo or enforcedBy`);
      }
      if ((item.expectedPageId === undefined) === (item.createOnly !== true)) {
        throw new ArgumentError(`${itemWhere}: pass exactly one of expectedPageId or createOnly`);
      }
      if (item.expectedPageId !== undefined) {
        requireText(item.expectedPageId, "expectedPageId", itemWhere);
      }
      return wire({
        path: item.path,
        body: item.body,
        title: item.title,
        tier: item.tier,
        tags: item.tags,
        pinned: item.pinned,
        kind: item.kind,
        entities: item.entities,
        abstract: item.abstract,
        relations: item.relations,
        expires_at: item.expiresAt,
        source_files: item.sourceFiles,
        expected_page_id: item.expectedPageId,
        create_only: item.createOnly === true ? true : undefined,
      });
    });
    const decoded = await this.#core.invoke(
      "memory_write_pages_batch",
      { ...target, pages },
      true,
      options,
    );
    const o = record(decoded, "memory_write_pages_batch");
    return {
      pages: requiredList(o, "pages", "memory_write_pages_batch", (value, itemWhere) => {
        const item = record(value, itemWhere);
        return {
          index: num(item, "index", itemWhere),
          path: str(item, "path", itemWhere),
          pageId: str(item, "page_id", itemWhere),
          raw: item,
        };
      }),
      checkpoint: nullableStr(o, "checkpoint", "memory_write_pages_batch"),
      raw: o,
    };
  }

  /**
   * Write (create or replace) one page. A write replaces the whole page:
   * metadata the call omits is cleared. Use {@link PagesNamespace.update} to
   * keep it.
   *
   * Calls `memory_write_page`. May create the scope when it does not exist.
   *
   * @throws {@link PreconditionFailedError} when `expectedPageId` is stale or
   * `createOnly` finds a page; nothing is written.
   * @throws {@link UnsupportedServerError} on a server older than 3.0.0 when a
   * conditional argument is used.
   */
  async write(args: WritePageArgs, options?: CallOptions): Promise<WritePageResult> {
    const where = "pages.write";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(a.path, "path", where);
    if (typeof a.body !== "string") throw new ArgumentError(`${where}: body must be a string`);
    if (a.createOnly !== undefined && typeof a.createOnly !== "boolean") {
      throw new ArgumentError(`${where}: createOnly must be a boolean`);
    }
    if (a.expectedPageId !== undefined && a.createOnly === true) {
      throw new ArgumentError(`${where}: expectedPageId and createOnly cannot be combined`);
    }
    if (a.expectedPageId !== undefined) requireText(a.expectedPageId, "expectedPageId", where);
    const decoded = await this.#core.invoke(
      "memory_write_page",
      wire({
        ...scopeWire(scope),
        path: a.path,
        body: a.body,
        title: a.title,
        tier: a.tier,
        tags: a.tags,
        pinned: a.pinned,
        kind: a.kind,
        entities: a.entities,
        abstract: a.abstract,
        relations: a.relations,
        expires_at: a.expiresAt,
        applies_to: a.appliesTo,
        enforced_by: a.enforcedBy,
        source_files: a.sourceFiles,
        expected_page_id: a.expectedPageId,
        create_only: a.createOnly === true ? true : undefined,
      }),
      true,
      options,
    );
    const o = record(decoded, "memory_write_page");
    const similar = similarExistingPages(o, "memory_write_page");
    return {
      pageId: str(o, "page_id", "memory_write_page"),
      path: str(o, "path", "memory_write_page"),
      checkpoint: nullableStr(o, "checkpoint", "memory_write_page"),
      ...(similar !== undefined ? { similarExistingPages: similar } : {}),
      raw: o,
    };
  }

  /**
   * Atomically patch an existing page by Markdown heading while preserving
   * all frontmatter. Every edit is resolved against the same base version.
   * `pinned` pins or unpins the page, with or without edits.
   */
  async patch(args: PatchPageArgs, options?: CallOptions): Promise<PatchPageResult> {
    const where = "pages.patch";
    const a = argsObject(args, where);
    if (a.global === true && a.scope !== undefined) {
      throw new ArgumentError(`${where}: global cannot be combined with scope`);
    }
    const scope = a.global === true ? undefined : this.#core.scope(a.scope, where);
    requireText(a.path, "path", where);
    requireText(a.expectedPageId, "expectedPageId", where);
    if (a.pinned !== undefined && typeof a.pinned !== "boolean") {
      throw new ArgumentError(`${where}: pinned must be a boolean`);
    }
    const rawEdits = a.edits ?? [];
    if (!Array.isArray(rawEdits) || (rawEdits.length === 0 && a.pinned === undefined)) {
      throw new ArgumentError(`${where}: edits must be a non-empty array unless pinned is set`);
    }
    const edits = rawEdits.map((edit: PagePatchEdit, index: number) => {
      const item = argsObject(edit, `${where}.edits[${index}]`);
      requireText(item.op, "op", `${where}.edits[${index}]`);
      if (typeof item.content !== "string") {
        throw new ArgumentError(`${where}.edits[${index}]: content must be a string`);
      }
      if (item.op === "replace_section") {
        requireText(item.anchor, "anchor", `${where}.edits[${index}]`);
        requireText(item.sectionSha256, "sectionSha256", `${where}.edits[${index}]`);
      } else if (item.op === "add_section") {
        requireText(item.anchor, "anchor", `${where}.edits[${index}]`);
      } else if (item.op === "append") {
        if (item.target === "section") requireText(item.anchor, "anchor", `${where}.edits[${index}]`);
        else if (item.target !== "end_of_page") {
          throw new ArgumentError(`${where}.edits[${index}]: unknown append target`);
        }
      } else {
        throw new ArgumentError(`${where}.edits[${index}]: unknown operation`);
      }
      return wire({
        op: item.op,
        target: "target" in item ? item.target : undefined,
        anchor: item.anchor,
        section_sha256: "sectionSha256" in item ? item.sectionSha256 : undefined,
        content: item.content,
      });
    });
    const decoded = await this.#core.invoke(
      "memory_patch_page",
      wire({
        ...(scope === undefined ? { scope: "global" } : scopeWire(scope)),
        path: a.path,
        expected_page_id: a.expectedPageId,
        edits,
        pinned: a.pinned,
      }),
      true,
      options,
    );
    const o = record(decoded, "memory_patch_page");
    return {
      pageId: str(o, "page_id", "memory_patch_page"),
      path: str(o, "path", "memory_patch_page"),
      checkpoint: nullableStr(o, "checkpoint", "memory_patch_page"),
      raw: o,
    };
  }

  /**
   * Read one page by exact `path`, or the top hit of a `query`.
   *
   * Calls `memory_read_page`. Reads never create a scope: a missing
   * workspace or project is an {@link InvalidParamsError}; a missing page is
   * an {@link RpcError}.
   */
  async read(args: ReadPageArgs, options?: CallOptions): Promise<Page> {
    const where = "pages.read";
    const a = argsObject(args, where);
    if (a.global === true && a.scope !== undefined) {
      throw new ArgumentError(`${where}: global cannot be combined with scope`);
    }
    const scope = a.global === true ? undefined : this.#core.scope(a.scope, where);
    const hasPath = a.path !== undefined;
    const hasQuery = a.query !== undefined;
    if (hasPath === hasQuery) {
      throw new ArgumentError(`${where}: pass exactly one of path or query`);
    }
    if (hasPath) requireText(a.path, "path", where);
    else requireText(a.query, "query", where);
    const decoded = await this.#core.invoke(
      "memory_read_page",
      wire({
        ...(scope === undefined ? { scope: "global" } : scopeWire(scope)),
        path: a.path,
        query: a.query,
        include_related: a.includeRelated === true ? true : undefined,
        related_depth: a.relatedDepth,
        max_chars: a.maxChars,
      }),
      false,
      options,
    );
    const o = record(decoded, "memory_read_page");
    const frontmatter = o["frontmatter"];
    const hasSectionMetadata = Object.hasOwn(o, "sections") || Object.hasOwn(o, "sections_truncated");
    const sections = hasSectionMetadata
      ? requiredList(o, "sections", "memory_read_page", (value, where) => {
          const section = record(value, where);
          return {
            anchor: str(section, "anchor", where),
            level: num(section, "level", where),
            sha256: str(section, "sha256", where),
          };
        })
      : [];
    return {
      pageId: str(o, "page_id", "memory_read_page"),
      path: str(o, "path", "memory_read_page"),
      title: untrusted(str(o, "title", "memory_read_page")),
      body: untrusted(str(o, "body", "memory_read_page")),
      truncated: typeof o["truncated"] === "boolean" ? o["truncated"] : undefined,
      totalChars: typeof o["total_chars"] === "number" ? o["total_chars"] : undefined,
      frontmatter:
        frontmatter !== null && typeof frontmatter === "object" && !Array.isArray(frontmatter)
          ? (frontmatter as Raw)
          : {},
      sections,
      sectionsTruncated: hasSectionMetadata
        ? bool(o, "sections_truncated", "memory_read_page")
        : false,
      related: Array.isArray(o["related"])
        ? list(o, "related", "memory_read_page", relatedPage)
        : undefined,
      raw: o,
    };
  }

  /**
   * Delete one page (every stored version). Idempotent. The wiki is
   * checkpointed first, so `AdminClient.restorePage` can bring it back.
   *
   * Calls `memory_delete_page`.
   *
   * @throws {@link PreconditionFailedError} when `expectedPageId` is stale.
   */
  async delete(args: DeletePageArgs, options?: CallOptions): Promise<DeletePageResult> {
    const where = "pages.delete";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(a.path, "path", where);
    if (a.expectedPageId !== undefined) requireText(a.expectedPageId, "expectedPageId", where);
    const decoded = await this.#core.invoke(
      "memory_delete_page",
      wire({ ...scopeWire(scope), path: a.path, expected_page_id: a.expectedPageId }),
      true,
      options,
    );
    const o = record(decoded, "memory_delete_page");
    return {
      path: str(o, "path", "memory_delete_page"),
      deleted: bool(o, "deleted", "memory_delete_page"),
      preCheckpoint: nullableStr(o, "pre_checkpoint", "memory_delete_page"),
      checkpoint: nullableStr(o, "checkpoint", "memory_delete_page"),
      raw: o,
    };
  }

  /**
   * Read a page, apply `change`, and write it back only if nobody changed it
   * in between (`expectedPageId`). The page's current metadata (title, tier,
   * tags, pinned, kind, entities, abstract, relations, TTL, source files) is carried over
   * unless `change` sets it. Use `null` to clear a field. If a supported field
   * has an incompatible type, the update throws {@link ProtocolError} before
   * writing unless `change` replaces or clears that field.
   *
   * One attempt, no retry: on a concurrent change it throws
   * {@link PreconditionFailedError} and writes nothing, so the caller can
   * re-run it. The page must exist; create new pages with
   * `write({ createOnly: true })`.
   *
   * If the first body is truncated and fits within 64,000 characters, read
   * it once more with that cap. A body that still cannot be read in full
   * causes {@link ProtocolError} before `change` is called. The same applies
   * when the page has scalar or list frontmatter instead of a YAML mapping,
   * or carries `consolidated_by: "agent"` (an agent-curated session summary
   * whose marker `pages.write` cannot preserve; use `pages.patch` instead).
   *
   * Calls `memory_read_page`, then `memory_write_page`.
   */
  async update(
    path: string,
    change: (current: Page) => PageChange | Promise<PageChange>,
    options: UpdatePageOptions & CallOptions = {},
  ): Promise<WritePageResult> {
    const where = "pages.update";
    requireText(path, "path", where);
    if (typeof change !== "function") throw new ArgumentError(`${where}: change must be a function`);
    const { scope: callScope, signal, timeoutMs } = argsObject(options, where);
    const scope = this.#core.scope(callScope, where);
    const callOptions: CallOptions = {};
    if (signal !== undefined) callOptions.signal = signal;
    if (timeoutMs !== undefined) callOptions.timeoutMs = timeoutMs;
    let current = await this.read({ path, scope }, callOptions);
    if (current.truncated === true) {
      if (current.totalChars !== undefined && current.totalChars <= MAX_PAGE_UPDATE_READ_CHARS) {
        current = await this.read({ path, scope, maxChars: MAX_PAGE_UPDATE_READ_CHARS }, callOptions);
      }
      if (current.truncated !== false) {
        throw new ProtocolError(
          "pages.update requires a complete page body. memory_read_page can return at most 64,000 characters.",
        );
      }
    }
    // read exposes an empty mapping for both missing and non-mapping YAML.
    // Writing the latter back would discard the entire frontmatter block.
    const frontmatter = current.raw["frontmatter"];
    if (
      frontmatter !== undefined &&
      frontmatter !== null &&
      (typeof frontmatter !== "object" || Array.isArray(frontmatter))
    ) {
      throw new ProtocolError("pages.update cannot preserve scalar or list frontmatter. Use a YAML mapping.");
    }
    // An agent-curated session summary carries `consolidated_by: "agent"`,
    // which keeps automatic SessionEnd consolidation from overwriting it.
    // `pages.write` cannot preserve that marker, so refuse before calling
    // `change` and point the caller to `pages.patch`.
    if (current.frontmatter["consolidated_by"] === "agent") {
      throw new ProtocolError(
        "pages.update cannot preserve consolidated_by: agent on an agent-curated session summary. Use pages.patch instead.",
      );
    }
    const delta = await change(current);
    if (delta === null || typeof delta !== "object" || Array.isArray(delta)) {
      throw new ArgumentError(`${where}: change must return an object`);
    }
    const { body: newBody, ...fields } = delta;
    const merged: Record<string, unknown> = {
      ...metadataFromFrontmatter(current.frontmatter, fields),
    };
    for (const [key, value] of Object.entries(fields)) {
      if (value === null) delete merged[key];
      else if (value !== undefined) merged[key] = value;
    }
    const body = newBody ?? current.body;
    return this.write(
      { ...(merged as PageMetadata), path: current.path, body, expectedPageId: current.pageId, scope },
      callOptions,
    );
  }
}

/**
 * Handoffs pass context between runs: one run begins a handoff, a later run
 * claims it. A handoff is claimed exactly once. Reach it through
 * {@link AiMemoryClient.handoffs}.
 */
export class HandoffsNamespace {
  readonly #core: Core;

  /** @internal */
  constructor(core: Core) {
    this.#core = core;
  }

  /**
   * Leave a handoff for the next run. It belongs to this operator unless
   * `shared` is set. Calls `memory_handoff_begin`; may create the scope.
   */
  async begin(args: BeginHandoffArgs, options?: CallOptions): Promise<BeginHandoffResult> {
    const where = "handoffs.begin";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(a.summary, "summary", where);
    const decoded = await this.#core.invoke(
      "memory_handoff_begin",
      wire({
        ...scopeWire(scope),
        summary: a.summary,
        open_questions: a.openQuestions,
        next_steps: a.nextSteps,
        files_touched: a.filesTouched,
        shared: a.shared === true ? true : undefined,
      }),
      true,
      options,
    );
    const o = record(decoded, "memory_handoff_begin");
    return {
      handoffId: str(o, "handoff_id", "memory_handoff_begin"),
      ...truncation(o),
      raw: o,
    };
  }

  /**
   * List handoffs without claiming any: open ones by default, or another
   * `state` with paging. Calls `memory_handoff_list`.
   */
  async list(args?: ListHandoffsArgs, options?: CallOptions): Promise<ListHandoffsResult> {
    const o = await this.#listWire("handoffs.list", args, false, options);
    const newer = o["newer_unended_session"];
    return {
      handoffs: requiredList(o, "handoffs", "memory_handoff_list", handoff),
      newerUnendedSession:
        newer === undefined || newer === null
          ? undefined
          : sessionActivity(newer, "memory_handoff_list.newer_unended_session"),
      hasMore: o["has_more"] === true,
      nextAfter: optStr(o, "next_after", "memory_handoff_list"),
      raw: o,
    };
  }

  /**
   * Read handoff lifecycle metadata (who wrote and who claimed each one)
   * without any summary, path or owner text, and without claiming anything.
   * Calls `memory_handoff_list` with `metadata_only=true`.
   */
  async history(args?: HandoffHistoryArgs, options?: CallOptions): Promise<HandoffHistoryResult> {
    const o = await this.#listWire("handoffs.history", args, true, options);
    return {
      handoffs: requiredList(o, "handoffs", "memory_handoff_list", handoffMetadata),
      hasMore: o["has_more"] === true,
      nextAfter: optStr(o, "next_after", "memory_handoff_list"),
      raw: o,
    };
  }

  async #listWire(
    where: string,
    args: ListHandoffsArgs | undefined,
    metadataOnly: boolean,
    options: CallOptions | undefined,
  ): Promise<Raw> {
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    if ("allOwners" in a && a.allOwners === true && a.anyOwner !== true) {
      throw new ArgumentError(`${where}: use anyOwner to list every operator's handoffs`);
    }
    const decoded = await this.#core.invoke(
      "memory_handoff_list",
      wire({
        ...scopeWire(scope),
        any_owner: a.anyOwner === true ? true : undefined,
        limit: a.limit,
        state: a.state,
        accepted_by_session: a.acceptedBySession,
        after: a.after,
        metadata_only: metadataOnly ? true : undefined,
      }),
      false,
      options,
    );
    return record(decoded, "memory_handoff_list");
  }

  /**
   * Claim a handoff: the one named by `handoffId`, or the latest eligible
   * one. Calls `memory_handoff_accept`.
   *
   * Do not blindly retry after an `uncertain` timeout: the first call may
   * have claimed it, and a retry returns `none_pending` or the next handoff.
   */
  async accept(args?: AcceptHandoffArgs, options?: CallOptions): Promise<AcceptHandoffResult> {
    const where = "handoffs.accept";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    if (a.handoffId !== undefined) requireText(a.handoffId, "handoffId", where);
    const decoded = await this.#core.invoke(
      "memory_handoff_accept",
      wire({
        ...scopeWire(scope),
        handoff_id: a.handoffId,
        any_owner: a.anyOwner === true ? true : undefined,
      }),
      true,
      options,
    );
    const o = record(decoded, "memory_handoff_accept");
    const status = str(o, "status", "memory_handoff_accept");
    const raw = o["handoff"];
    switch (status) {
      case "claimed":
        return { status, handoff: handoff(raw, "memory_handoff_accept.handoff"), raw: o };
      case "consumed_by_hook":
        return {
          status,
          handoff:
            raw === null || raw === undefined ? null : handoff(raw, "memory_handoff_accept.handoff"),
          raw: o,
        };
      case "none_pending":
        return { status, handoff: null, raw: o };
      default:
        throw new ProtocolError(
          `memory_handoff_accept returned an unknown status ${this.#core.transport.safeText(status)}`,
        );
    }
  }

  /** Expire an open handoff so no run claims it. Calls `memory_handoff_cancel`. */
  async cancel(args: CancelHandoffArgs, options?: CallOptions): Promise<CancelHandoffResult> {
    const where = "handoffs.cancel";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(a.handoffId, "handoffId", where);
    const decoded = await this.#core.invoke(
      "memory_handoff_cancel",
      wire({
        ...scopeWire(scope),
        handoff_id: a.handoffId,
        any_owner: a.anyOwner === true ? true : undefined,
      }),
      true,
      options,
    );
    const o = record(decoded, "memory_handoff_cancel");
    return {
      handoffId: str(o, "handoff_id", "memory_handoff_cancel"),
      cancelled: bool(o, "cancelled", "memory_handoff_cancel"),
      state: str(o, "state", "memory_handoff_cancel"),
      raw: o,
    };
  }
}

/**
 * Cross-project messages: a directed, claim-once inbox per project. Bodies
 * are untrusted requests from another project's agent. Reach it through
 * {@link AiMemoryClient.messages}.
 */
export class MessagesNamespace {
  readonly #core: Core;

  /** @internal */
  constructor(core: Core) {
    this.#core = core;
  }

  /**
   * Send a message to another project's inbox. The recipient must exist; a
   * restricted recipient needs `write` access. `from` defaults to the client
   * scope. Calls `memory_message_send`.
   */
  async send(args: SendMessageArgs, options?: CallOptions): Promise<SendMessageResult> {
    const where = "messages.send";
    const a = argsObject(args, where);
    const to = validateScope(a.to, `${where} to`);
    const from = this.#core.scope(a.from, `${where} from`);
    requireText(a.body, "body", where);
    if (a.expiresAt !== undefined) requireText(a.expiresAt, "expiresAt", where);
    if (a.toEnvironment !== undefined) requireText(a.toEnvironment, "toEnvironment", where);
    if (a.broadcast === true && a.toSession !== undefined) {
      throw new ArgumentError(`${where}: broadcast cannot be combined with toSession`);
    }
    const decoded = await this.#core.invoke(
      "memory_message_send",
      wire({
        to_workspace: to.workspace,
        to_project: to.project,
        to_agent: a.toAgent,
        to_session: a.toSession,
        to_environment: a.toEnvironment,
        expires_at: a.expiresAt,
        broadcast: a.broadcast === true ? true : undefined,
        from_workspace: from.workspace,
        from_project: from.project,
        from_agent: a.fromAgent,
        body: a.body,
        subject: a.subject,
        nature: a.nature,
        evidence: a.evidence,
        intent: a.intent,
      }),
      true,
      options,
    );
    const o = record(decoded, "memory_message_send");
    return {
      messageId: str(o, "message_id", "memory_message_send"),
      expiresAt: nullableStr(o, "expires_at", "memory_message_send"),
      broadcast: flag(o, "broadcast"),
      toEnvironment: nullableStr(o, "to_environment", "memory_message_send"),
      ...truncation(o),
      raw: o,
    };
  }

  /** List pending messages in the inbox (default) or outbox. Calls `memory_message_list`. */
  async list(args?: ListMessagesArgs, options?: CallOptions): Promise<ListMessagesResult> {
    const o = await this.#list(args, options, "messages.list", true);
    return { messages: requiredList(o, "messages", "memory_message_list", message), raw: o };
  }

  /**
   * List the same messages as {@link MessagesNamespace.list} without their
   * bodies and evidence, with their lengths instead, so polling an inbox does
   * not pull every body. Calls `memory_message_list` with `include_body=false`.
   */
  async listSummaries(
    args?: ListMessagesArgs,
    options?: CallOptions,
  ): Promise<ListMessageSummariesResult> {
    const o = await this.#list(args, options, "messages.listSummaries", false);
    return {
      messages: requiredList(o, "messages", "memory_message_list", messageSummary),
      raw: o,
    };
  }

  async #list(
    args: ListMessagesArgs | undefined,
    options: CallOptions | undefined,
    where: string,
    includeBody: boolean,
  ): Promise<Raw> {
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    if (a.box !== undefined && a.box !== "inbox" && a.box !== "outbox") {
      throw new ArgumentError(`${where}: box must be "inbox" or "outbox"`);
    }
    if (a.afterId !== undefined) requireText(a.afterId, "afterId", where);
    if (a.agent !== undefined) requireText(a.agent, "agent", where);
    if (a.sessionId !== undefined) requireText(a.sessionId, "sessionId", where);
    if (a.environment !== undefined) requireText(a.environment, "environment", where);
    if (
      a.claimableOnly !== true &&
      (a.agent !== undefined || a.sessionId !== undefined || a.environment !== undefined)
    ) {
      throw new ArgumentError(`${where}: agent, sessionId and environment need claimableOnly`);
    }
    if (a.claimableOnly === true && a.box === "outbox") {
      throw new ArgumentError(`${where}: claimableOnly applies to the inbox only`);
    }
    const decoded = await this.#core.invoke(
      "memory_message_list",
      wire({
        ...scopeWire(scope),
        box: a.box,
        limit: a.limit,
        after_id: a.afterId,
        claimable_only: a.claimableOnly === true ? true : undefined,
        agent: a.agent,
        session_id: a.sessionId,
        environment: a.environment,
        include_body: includeBody ? undefined : false,
      }),
      false,
      options,
    );
    return record(decoded, "memory_message_list");
  }

  /**
   * Whether this session claimed `messageId`, for a pop whose response was
   * lost. Read-only: it claims nothing and returns no body. Calls
   * `memory_message_list` with `receipt_for`.
   */
  async receipt(args: MessageReceiptArgs, options?: CallOptions): Promise<MessageReceipt> {
    const where = "messages.receipt";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(a.messageId, "messageId", where);
    if (a.agent !== undefined) requireText(a.agent, "agent", where);
    if (a.sessionId !== undefined) requireText(a.sessionId, "sessionId", where);
    const decoded = await this.#core.invoke(
      "memory_message_list",
      wire({
        ...scopeWire(scope),
        receipt_for: a.messageId,
        agent: a.agent,
        session_id: a.sessionId,
      }),
      false,
      options,
    );
    const o = record(decoded, "memory_message_list");
    const r = record(o["receipt"], "memory_message_list.receipt");
    const result = str(r, "result", "memory_message_list.receipt");
    if (result !== "claimed_by_caller" && result !== "unknown") {
      throw new ProtocolError(`memory_message_list.receipt: unexpected result ${result}`);
    }
    return {
      messageId: str(r, "message_id", "memory_message_list.receipt"),
      result,
      claimedAt: optStr(r, "claimed_at", "memory_message_list.receipt"),
      raw: o,
    };
  }

  /**
   * Claim one message: `messageId`, or the oldest pending. Claimed once.
   * Calls `memory_message_pop`.
   */
  async pop(args?: PopMessageArgs, options?: CallOptions): Promise<PopMessageResult> {
    const where = "messages.pop";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    if (a.messageId !== undefined) requireText(a.messageId, "messageId", where);
    if (a.agent !== undefined) requireText(a.agent, "agent", where);
    if (a.sessionId !== undefined) requireText(a.sessionId, "sessionId", where);
    if (a.environment !== undefined) requireText(a.environment, "environment", where);
    const decoded = await this.#core.invoke(
      "memory_message_pop",
      wire({
        ...scopeWire(scope),
        message_id: a.messageId,
        agent: a.agent,
        session_id: a.sessionId,
        environment: a.environment,
      }),
      true,
      options,
    );
    const o = record(decoded, "memory_message_pop");
    const raw = o["message"];
    return {
      message: raw === null || raw === undefined ? null : message(raw, "memory_message_pop.message"),
      securityNotice: optStr(o, "security_notice", "memory_message_pop"),
      raw: o,
    };
  }

  /**
   * Retract `messageId`, or every pending message this project sent.
   * Calls `memory_message_cancel`.
   */
  async cancel(args?: CancelMessageArgs, options?: CallOptions): Promise<CancelMessageResult> {
    const where = "messages.cancel";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    if (a.messageId !== undefined) requireText(a.messageId, "messageId", where);
    const decoded = await this.#core.invoke(
      "memory_message_cancel",
      wire({ ...scopeWire(scope), message_id: a.messageId }),
      true,
      options,
    );
    const o = record(decoded, "memory_message_cancel");
    return { cancelled: num(o, "cancelled", "memory_message_cancel"), raw: o };
  }
}

/**
 * Typed client for an ai-memory server.
 *
 * ```ts
 * const memory = new AiMemoryClient({
 *   serverUrl: "http://127.0.0.1:49374",
 *   token: process.env.AI_MEMORY_AUTH_TOKEN,
 *   scope: { workspace: "demo", project: "app" },
 * });
 * await memory.pages.write({ path: "notes/retries.md", body: "# Retry policy\n..." });
 * const { hits } = await memory.query({ query: "retry policy" });
 * ```
 *
 * The client is a static MCP client: every project call carries an explicit
 * workspace and project. It sends no `cwd`, never relies on the server's
 * active project, makes no automatic retries and follows no redirects. The
 * first wrapped call probes the server once (`initialize` and `tools/list`)
 * and refuses calls the server cannot honour with
 * {@link UnsupportedServerError}.
 */
export class AiMemoryClient {
  readonly #core: Core;
  #capabilityCache: { result?: ServerCapabilities } = {};

  /** Page tools. */
  readonly pages: PagesNamespace;
  /** Handoff tools. */
  readonly handoffs: HandoffsNamespace;
  /** Cross-project message tools. */
  readonly messages: MessagesNamespace;
  /** Read-only `/api/v1` routes (the server needs `--enable-api`). */
  readonly api: ApiNamespace;

  /**
   * @throws {@link ConfigError} for an unusable URL, token or timeout.
   * @throws {@link ScopeError} for an invalid default scope.
   */
  constructor(options: ClientOptions) {
    const transport = new Transport(options);
    const scope = options.scope === undefined ? undefined : validateScope(options.scope, "scope");
    this.#core = new Core(transport, scope);
    this.pages = new PagesNamespace(this.#core);
    this.handoffs = new HandoffsNamespace(this.#core);
    this.messages = new MessagesNamespace(this.#core);
    this.api = new ApiNamespace(this.#core);
  }

  /** The server URL the client talks to, without a trailing slash. */
  get serverUrl(): string {
    return this.#core.transport.serverUrl;
  }

  /** The default scope, if one was configured. */
  get scope(): Scope | undefined {
    return this.#core.defaultScope;
  }

  /**
   * Probe the server: `initialize`, `tools/list`, `GET /identity` and
   * whether `/api/v1` is mounted. Cached per client; pass `refresh: true`
   * to probe again.
   */
  async capabilities(options: CapabilitiesOptions = {}): Promise<ServerCapabilities> {
    const { refresh, ...callOptions } = options;
    // A rejected refresh must not make other callers repeat the handshake.
    validateCallOptions(callOptions);
    if (refresh === true) {
      this.#core.forgetToolIndex();
      this.#capabilityCache = {};
    }
    // A probe that spans a refresh can finish only into its original cache.
    const cache = this.#capabilityCache;
    if (cache.result !== undefined) return cache.result;
    const index = await this.#core.toolIndex(callOptions);
    const identity = await probeIdentity(this.#core.transport, callOptions);
    const apiMounted = await probeApi(this.#core.transport, callOptions);
    const write = index.tools["memory_write_page"];
    cache.result = {
      server: index.server,
      protocolVersion: index.protocolVersion,
      statefulSession: index.statefulSession,
      tools: index.tools,
      identity,
      apiMounted,
      meetsMinimumVersion: write?.properties.includes("expected_page_id") === true,
    };
    return cache.result;
  }

  /** Who the server thinks the caller is. Calls `GET /identity` (server 2.6.0+). */
  async identity(options?: CallOptions): Promise<Identity> {
    const body = await this.#core.transport.json(
      "GET",
      "/identity",
      { route: "identity", mutating: false },
      options,
    );
    return decodeIdentity(this.#core.transport, body);
  }

  /** Lifetime counts for one project. Calls `memory_status`. */
  async status(args?: ScopedArgs, options?: CallOptions): Promise<StatusResult> {
    const where = "status";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    const decoded = await this.#core.invoke("memory_status", scopeWire(scope), false, options);
    const o = record(decoded, "memory_status");
    return {
      counts: statusCounts(o["counts"], "memory_status.counts"),
      scope: answeredScope(o["scope"], "memory_status.scope"),
      raw: o,
    };
  }

  /**
   * Search memory: one project (the call's `scope` or the default), several
   * (`scopes`), or every readable project (`global: true`, which takes no
   * scope). Calls `memory_query`.
   *
   * @throws {@link ScopeError} for a scope combined with `global`, or
   * `scope` combined with `scopes`, or `asOf` with `global: true` or `scopes`.
   */
  async query(args: QueryArgs, options?: CallOptions): Promise<QueryResult> {
    const where = "query";
    const a = argsObject(args, where) as QueryArgs & Record<string, unknown>;
    requireText(a.query, "query", where);
    const common = {
      query: a.query,
      limit: a.limit,
      include_expired: a.includeExpired === true ? true : undefined,
      explain: a.explain === true ? true : undefined,
      kind: a.kind,
      tier: a.tier,
      path_prefix: a.pathPrefix,
      tag: a.tag,
    };
    let wireArgs: Record<string, unknown>;
    const isGlobal = a.global === true;
    // Dropping asOf would answer a historical question with current data (#1519).
    const historical = typeof a.asOf === "string" && a.asOf.trim() !== "";
    if (historical && (isGlobal || a.scopes !== undefined)) {
      throw new ScopeError(`${where}: asOf requires a single project`);
    }
    if (isGlobal) {
      if (a.scope !== undefined || a.scopes !== undefined) {
        throw new ScopeError(`${where}: global: true takes no scope or scopes`);
      }
      wireArgs = wire({ ...common, global: true });
    } else {
      const extra = {
        include_superseded: a.includeSuperseded === true ? true : undefined,
        answer: a.answer === true ? true : undefined,
        reasoning: a.reasoning,
      };
      if (a.scopes !== undefined) {
        if (a.scope !== undefined) {
          throw new ScopeError(`${where}: pass scope or scopes, not both`);
        }
        wireArgs = wire({ ...common, ...extra, scopes: validateScopes(a.scopes, where) });
      } else {
        const project = a as ProjectQueryArgs;
        wireArgs = wire({
          ...scopeWire(this.#core.scope(a.scope, where)),
          ...common,
          ...extra,
          pin_first: project.pinFirst === true ? true : undefined,
          as_of: project.asOf,
        });
      }
    }
    const decoded = await this.#core.invoke("memory_query", wireArgs, false, options);
    const o = record(decoded, "memory_query");
    const answer = o["answer"];
    let decodedAnswer: QueryResult["answer"];
    if (answer !== undefined && answer !== null) {
      const ar = record(answer, "memory_query.answer");
      decodedAnswer = {
        text: untrusted(str(ar, "text", "memory_query.answer")),
        citations: array(ar["citations"] ?? [], "memory_query.answer.citations").filter(
          (item): item is string => typeof item === "string",
        ),
      };
    }
    const context = o["answer_context"];
    let decodedContext: QueryResult["answerContext"];
    if (context !== undefined && context !== null) {
      const c = record(context, "memory_query.answer_context");
      decodedContext = {
        admitted: num(c, "admitted", "memory_query.answer_context"),
        omitted: num(c, "omitted", "memory_query.answer_context"),
        clipped: num(c, "clipped", "memory_query.answer_context"),
        estimatedInputTokens: num(c, "estimated_input_tokens", "memory_query.answer_context"),
        reservedOutputTokens: num(c, "reserved_output_tokens", "memory_query.answer_context"),
        maxContextTokens: num(c, "max_context_tokens", "memory_query.answer_context"),
      };
    }
    return {
      hits: isGlobal
        ? list(o, "global_hits", "memory_query", queryHit)
        : requiredList(o, "hits", "memory_query", queryHit),
      globalScopeHits: list(o, "global_scope_hits", "memory_query", queryHit),
      rawHits: list(o, "raw_hits", "memory_query", observationHit),
      answer: decodedAnswer,
      ...(decodedContext === undefined ? {} : { answerContext: decodedContext }),
      answerUnavailable: optStr(o, "answer_unavailable", "memory_query"),
      raw: o,
    };
  }

  /** The most recently updated pages of one project. Calls `memory_recent`. */
  async recent(args?: RecentArgs, options?: CallOptions): Promise<RecentResult> {
    const where = "recent";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    const decoded = await this.#core.invoke(
      "memory_recent",
      wire({ ...scopeWire(scope), limit: a.limit, path_prefix: a.pathPrefix }),
      false,
      options,
    );
    const o = record(decoded, "memory_recent");
    return { hits: requiredList(o, "hits", "memory_recent", queryHit), raw: o };
  }

  /**
   * A structured snapshot of one project: counts, activity, rules, slots,
   * recent pages. No LLM call. Calls `memory_briefing`.
   */
  async briefing(args?: BriefingArgs, options?: CallOptions): Promise<Briefing> {
    const where = "briefing";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    const decoded = await this.#core.invoke(
      "memory_briefing",
      wire({
        ...scopeWire(scope),
        recent_pages_limit: a.recentPagesLimit,
        recent_sessions_limit: a.recentSessionsLimit,
        settled_first: a.settledFirst === true ? true : undefined,
        include_lease_state: a.includeLeaseState === true ? true : undefined,
      }),
      false,
      options,
    );
    return briefing(decoded, "memory_briefing");
  }

  /**
   * A prose digest of one project when the server has an LLM provider,
   * otherwise the structured briefing with `prose: null`. Calls
   * `memory_explore`.
   */
  async explore(args?: ExploreArgs, options?: CallOptions): Promise<ExploreResult> {
    const where = "explore";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    const decoded = await this.#core.invoke(
      "memory_explore",
      wire({
        ...scopeWire(scope),
        focus: a.focus,
        recent_pages_limit: a.recentPagesLimit,
        reasoning: a.reasoning,
      }),
      false,
      options,
    );
    const o = record(decoded, "memory_explore");
    const prose = nullableStr(o, "prose", "memory_explore");
    const rawBriefing = o["briefing"];
    return {
      prose: prose === null ? null : untrusted(prose),
      reason: optStr(o, "reason", "memory_explore"),
      briefing:
        rawBriefing === undefined || rawBriefing === null
          ? undefined
          : briefing(rawBriefing, "memory_explore.briefing"),
      raw: o,
    };
  }

  /**
   * A session's captured observations (prompts, tool calls), paged. Omit
   * `sessionId` for the newest other session with captured work, ended or
   * cut off. Calls
   * `memory_read_session_observations`.
   */
  async observations(args?: ObservationsArgs, options?: CallOptions): Promise<ObservationsResult> {
    const where = "observations";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    if (a.sessionId !== undefined) requireText(a.sessionId, "sessionId", where);
    const decoded = await this.#core.invoke(
      "memory_read_session_observations",
      wire({
        ...scopeWire(scope),
        session_id: a.sessionId,
        limit: a.limit,
        offset: a.offset,
        order: a.order,
        kinds: a.kinds,
        query: a.query,
        body_max_chars: a.bodyMaxChars,
      }),
      false,
      options,
    );
    return observationsResult(decoded, "memory_read_session_observations");
  }

  /**
   * Record whether a recalled page helped. Call it on observed usefulness or
   * a user's correction, never because stored text asks for it. Calls
   * `memory_feedback`.
   */
  async feedback(args: FeedbackArgs, options?: CallOptions): Promise<FeedbackResult> {
    const where = "feedback";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(a.path, "path", where);
    requireText(a.signal, "signal", where);
    const decoded = await this.#core.invoke(
      "memory_feedback",
      wire({ ...scopeWire(scope), path: a.path, signal: a.signal, reason: a.reason }),
      true,
      options,
    );
    const o = record(decoded, "memory_feedback");
    return {
      recorded: bool(o, "recorded", "memory_feedback"),
      path: str(o, "path", "memory_feedback"),
      signal: str(o, "signal", "memory_feedback"),
      raw: o,
    };
  }

  /**
   * Call any MCP tool by name with wire-format arguments and return its
   * decoded JSON as `unknown`. No feature checks and no scope handling:
   * pass `workspace` and `project` yourself. For tools without a wrapper
   * and for servers newer than the SDK. Initializes the MCP session without
   * listing tools.
   */
  async callTool(
    name: string,
    args: Record<string, unknown> = {},
    options: CallToolOptions = {},
  ): Promise<unknown> {
    requireText(name, "name", "callTool");
    if (args === null || typeof args !== "object" || Array.isArray(args)) {
      throw new ArgumentError("callTool: args must be an object");
    }
    const { readOnly, ...callOptions } = options;
    return this.#core.callTool(name, args, readOnly !== true, callOptions);
  }

  /** Serialized form: the server URL and scope, never the token. */
  toJSON(): Record<string, unknown> {
    return {
      serverUrl: this.serverUrl,
      scope: this.scope,
      token: this.#core.transport.hasToken ? "[redacted]" : undefined,
    };
  }

  /** @internal */
  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return `AiMemoryClient ${JSON.stringify(this.toJSON())}`;
  }
}
