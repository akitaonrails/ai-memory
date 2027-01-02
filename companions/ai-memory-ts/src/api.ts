/**
 * The read-only `/api/v1` routes. They need a server started with
 * `--enable-api` (or `--enable-web`); without it every route is a
 * {@link NotFoundError}. Limits clamp server-side to `1..=100` (`1..=200` for
 * handoff history and observations); the SDK passes the caller's value through.
 *
 * @module
 */

import { MINIMUM_SERVER_VERSION } from "./capabilities.js";
import { argsObject, type Core, requireText } from "./core.js";
import {
  apiHandoff,
  apiPage,
  apiSearchExplain,
  apiSearchHit,
  array,
  briefing,
  observationsResult,
  pageSummary,
  pendingCounts,
  projectSummary,
  record,
  requiredList,
  retrievalHistory,
  sessionSummary,
  usageReport,
  workspaceSummary,
  workstreamOverview,
} from "./decode.js";
import { ArgumentError, ProtocolError, ScopeError, UnsupportedServerError } from "./errors.js";
import { validateScopes, type Scope } from "./scope.js";
import type { CallOptions } from "./transport.js";
import type {
  ApiHandoff,
  ApiHandoffsArgs,
  ApiObservationsArgs,
  ApiPageArgs,
  ApiPageResult,
  ApiRecentArgs,
  ApiRetrievalsArgs,
  ApiSearchArgs,
  ApiSearchExplain,
  ApiSearchHit,
  ApiSessionsArgs,
  ApiUsageArgs,
  Briefing,
  ObservationsResult,
  PageSummary,
  PendingCounts,
  ProjectSummary,
  RetrievalHistory,
  ScopedArgs,
  SessionSummary,
  UsageReport,
  WorkspaceSummary,
  WorkstreamOverview,
} from "./types.js";

/** Exclusive cutoff that lists every page. */
const EPOCH = "1970-01-01T00:00:00Z";
/** Bound on cursor rounds so a hostile server cannot loop the client. */
const DEFAULT_MAX_ROUNDS = 1_000;
/** Keep GET requests within an 8 KB URL budget, including percent encoding. */
const MAX_SEARCH_URL_LENGTH = 8_000;

/**
 * One URL path segment. Dot segments are refused: the URL parser would
 * resolve them and send the request to a different route. A literal percent
 * sign is escaped before the URL parser sees it.
 */
function segment(value: string, name: string, where: string): string {
  if (value === "" || value === "." || value === "..") {
    throw new ArgumentError(`${where}: ${name} must not be empty or a dot segment`);
  }
  return encodeURIComponent(value);
}

function projectPath(scope: Scope, where: string): string {
  return (
    `/api/v1/workspaces/${segment(scope.workspace, "workspace", where)}` +
    `/projects/${segment(scope.project, "project", where)}`
  );
}

function numberParam(value: number | undefined): string | undefined {
  return value === undefined ? undefined : String(value);
}

/**
 * Read-only `/api/v1` routes. Reach it through {@link AiMemoryClient.api}.
 */
export class ApiNamespace {
  readonly #core: Core;

  /** @internal */
  constructor(core: Core) {
    this.#core = core;
  }

  async #get(path: string, query: Record<string, string | undefined>, options?: CallOptions) {
    return this.#core.transport.json("GET", path, { query, route: "api", mutating: false }, options);
  }

  /** Every workspace the caller can see. `GET /api/v1/workspaces`. */
  async workspaces(options?: CallOptions): Promise<WorkspaceSummary[]> {
    const body = await this.#get("/api/v1/workspaces", {}, options);
    return array(body, "/api/v1/workspaces").map((item, index) =>
      workspaceSummary(item, `/api/v1/workspaces[${index}]`),
    );
  }

  /** Projects, optionally in one workspace. `GET /api/v1/projects`. */
  async projects(
    args: { workspace?: string } = {},
    options?: CallOptions,
  ): Promise<ProjectSummary[]> {
    const a = argsObject(args, "api.projects");
    if (a.workspace !== undefined) requireText(a.workspace, "workspace", "api.projects");
    const body = await this.#get("/api/v1/projects", { workspace: a.workspace }, options);
    return array(body, "/api/v1/projects").map((item, index) =>
      projectSummary(item, `/api/v1/projects[${index}]`),
    );
  }

  /** Latest pages of one project. `GET /api/v1/workspaces/{w}/projects/{p}/pages`. */
  async pages(args?: ScopedArgs, options?: CallOptions): Promise<PageSummary[]> {
    const where = "api.pages";
    const scope = this.#core.scope(argsObject(args, where).scope, where);
    const path = `${projectPath(scope, where)}/pages`;
    const body = await this.#get(path, {}, options);
    return array(body, path).map((item, index) => pageSummary(item, `${path}[${index}]`));
  }

  /**
   * One full page, with its `ETag`. Pass a previous `ETag` as `ifNoneMatch`
   * to get `{ notModified: true }` when it has not changed. The page's `id`
   * is the version token for a conditional write.
   * `GET /api/v1/workspaces/{w}/projects/{p}/pages/{path}`.
   */
  async page(path: string, args?: ApiPageArgs, options?: CallOptions): Promise<ApiPageResult> {
    const where = "api.page";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(path, "path", where);
    const route = `${projectPath(scope, where)}/pages/${path
      .split("/")
      .map((part) => segment(part, "path segment", where))
      .join("/")}`;
    const headers: Record<string, string> = {};
    if (a.ifNoneMatch !== undefined) {
      requireText(a.ifNoneMatch, "ifNoneMatch", where);
      if (!/^[\x20-\x7e]+$/.test(a.ifNoneMatch)) {
        throw new ArgumentError(`${where}: ifNoneMatch must be printable ASCII`);
      }
      headers["If-None-Match"] = a.ifNoneMatch;
    }
    const transport = this.#core.transport;
    const response = await transport.request(
      "GET",
      route,
      { headers, route: "api", mutating: false },
      options,
    );
    const etag = response.headers.get("etag") ?? undefined;
    if (response.status === 304) return { notModified: true, etag };
    if (response.status < 200 || response.status >= 300) {
      throw transport.httpError(route, response, "api");
    }
    let body: unknown;
    try {
      body = JSON.parse(response.text);
    } catch {
      throw new ProtocolError(`${route} answered with invalid JSON`, transport.safeText(response.text));
    }
    return { notModified: false, page: apiPage(body, route), etag };
  }

  /**
   * Pages updated after `updatedSince`, oldest first, following
   * `next_cursor` until the server says there are no more. The iterator
   * stops with {@link ProtocolError} after `maxRounds` requests. Superseded,
   * expired and deleted pages are not listed.
   * `GET /api/v1/workspaces/{w}/projects/{p}/recent?updated_since=...`.
   *
   * Scope and arguments are checked when this is called, before any request.
   */
  recent(args?: ApiRecentArgs, options?: CallOptions): AsyncIterableIterator<PageSummary> {
    const where = "api.recent";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    const since = a.updatedSince ?? EPOCH;
    requireText(since, "updatedSince", where);
    const maxRounds = a.maxRounds ?? DEFAULT_MAX_ROUNDS;
    if (!Number.isInteger(maxRounds) || maxRounds < 1) {
      throw new ArgumentError(`${where}: maxRounds must be a positive integer`);
    }
    const path = `${projectPath(scope, where)}/recent`;
    const limit = numberParam(a.limit);
    const get = this.#get.bind(this);
    return (async function* (): AsyncGenerator<PageSummary> {
      let cursor: string | undefined;
      for (let round = 0; ; round += 1) {
        if (round >= maxRounds) {
          throw new ProtocolError(`${path}: pagination did not finish within ${maxRounds} rounds`);
        }
        const query =
          cursor === undefined ? { updated_since: since, limit } : { cursor, limit };
        const body = await get(path, query, options);
        if (Array.isArray(body)) {
          throw new UnsupportedServerError(
            "incremental /api/v1 recent",
            MINIMUM_SERVER_VERSION,
          );
        }
        const o = record(body, path);
        for (const page of requiredList(o, "pages", path, pageSummary)) yield page;
        const next = o["next_cursor"];
        if (next === null || next === undefined) return;
        // Server cursors are URL-safe base64 of at most 8192 characters.
        if (typeof next !== "string" || !/^[\x21-\x7e]{1,8192}$/.test(next)) {
          throw new ProtocolError(`${path}: next_cursor is malformed`);
        }
        cursor = next;
      }
    })();
  }

  /**
   * Search pages. One project (the call's `scope` or the default) and
   * `scopes` use the same hybrid ranker as `query`. On server 3.7 and later
   * they accept `kind`, `tier`, `pathPrefix` and `tag` before ranking.
   * `global: true` runs cross-project FTS5 without page filters.
   * `GET` or `POST /api/v1/search`.
   */
  async search(args: ApiSearchArgs, options?: CallOptions): Promise<ApiSearchHit[]> {
    const body = await this.#search("/api/v1/search", "api.search", args, options);
    return array(body, "/api/v1/search").map((item, index) =>
      apiSearchHit(item, `/api/v1/search[${index}]`),
    );
  }

  /**
   * The same search as {@link ApiNamespace.search}, with the recall trace:
   * per-hit stream ranks (scoped searches), the streams that ran and their
   * timings. `GET` or `POST /api/v1/search/explain`.
   */
  async searchExplain(args: ApiSearchArgs, options?: CallOptions): Promise<ApiSearchExplain> {
    const path = "/api/v1/search/explain";
    return apiSearchExplain(await this.#search(path, "api.searchExplain", args, options), path);
  }

  async #search(
    path: string,
    where: string,
    args: ApiSearchArgs,
    options?: CallOptions,
  ): Promise<unknown> {
    const a = argsObject(args, where) as ApiSearchArgs & Record<string, unknown>;
    requireText(a.query, "query", where);
    // JavaScript callers can pass null. JSON accepts it as absent, but
    // URLSearchParams would send the literal string "null".
    const limit = a.limit ?? undefined;
    const filters = {
      ...(a.kind === undefined || a.kind === null ? {} : { kind: a.kind }),
      ...(a.tier === undefined || a.tier === null ? {} : { tier: a.tier }),
      ...(a.pathPrefix === undefined || a.pathPrefix === null ? {} : { path_prefix: a.pathPrefix }),
      ...(a.tag === undefined || a.tag === null ? {} : { tag: a.tag }),
    };
    let scope: Scope | undefined;
    let scopes: Scope[] | undefined;
    if (a.global === true) {
      if (a.scope !== undefined || a.scopes !== undefined) {
        throw new ScopeError(`${where}: global: true takes no scope or scopes`);
      }
      if (Object.values(filters).some((value) => typeof value !== "string" || value.trim() !== "")) {
        throw new ScopeError(`${where}: page filters require a project or scopes`);
      }
    } else if (a.scopes !== undefined) {
      if (a.scope !== undefined) throw new ScopeError(`${where}: pass scope or scopes, not both`);
      scopes = validateScopes(a.scopes, where);
    } else {
      scope = this.#core.scope(a.scope as Scope | undefined, where);
    }

    // A variable passed to query() can also satisfy ApiSearchArgs. Both
    // HTTP searches return only current, unexpired pages.
    const asOf = a["asOf"];
    if (typeof asOf === "string" && asOf.trim() !== "") {
      throw new ArgumentError(`${where}: use query with a single project for asOf`);
    }
    for (const name of ["includeExpired", "includeSuperseded"]) {
      if (a[name] === true) throw new ArgumentError(`${where}: use query for ${name}`);
    }

    const transport = this.#core.transport;
    if (scopes === undefined && a.query.length <= MAX_SEARCH_URL_LENGTH) {
      const query = {
        q: a.query,
        ...scope,
        ...filters,
        ...(limit === undefined ? {} : { limit: String(limit) }),
      };
      const urlLength =
        transport.serverUrl.length + path.length + 1 + new URLSearchParams(query).toString().length;
      if (urlLength <= MAX_SEARCH_URL_LENGTH) return this.#get(path, query, options);
    }
    return transport.json(
      "POST",
      path,
      { json: { q: a.query, ...scope, scopes, ...filters, limit }, route: "api", mutating: false },
      options,
    );
  }

  /** The structured briefing. `GET /api/v1/workspaces/{w}/projects/{p}/briefing`. */
  async briefing(
    args: ScopedArgs & { limit?: number } = {},
    options?: CallOptions,
  ): Promise<Briefing> {
    const where = "api.briefing";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    const path = `${projectPath(scope, where)}/briefing`;
    return briefing(await this.#get(path, { limit: numberParam(a.limit) }, options), path);
  }

  /**
   * Handoff history (every state unless `state` is set), owner-filtered.
   * Use `handoffs.list` or `handoffs.history` for `after` or `acceptedBySession`.
   * `GET /api/v1/workspaces/{w}/projects/{p}/handoffs`.
   */
  async handoffs(args?: ApiHandoffsArgs, options?: CallOptions): Promise<ApiHandoff[]> {
    const where = "api.handoffs";
    const a = argsObject(args, where) as ApiHandoffsArgs & Record<string, unknown>;
    const scope = this.#core.scope(a.scope, where);
    if (a["anyOwner"] === true && a.allOwners !== true) {
      throw new ArgumentError(`${where}: use allOwners to list every operator's handoffs`);
    }
    // An object reused from handoffs.list can satisfy both types, but HTTP
    // cannot resume an MCP cursor or filter by the accepting session.
    for (const name of ["after", "acceptedBySession"]) {
      if (a[name] !== undefined && a[name] !== null) {
        throw new ArgumentError(`${where}: use handoffs.list or handoffs.history for ${name}`);
      }
    }
    const path = `${projectPath(scope, where)}/handoffs`;
    const body = await this.#get(
      path,
      {
        state: a.state,
        limit: numberParam(a.limit),
        all_owners: a.allOwners === true ? "true" : undefined,
      },
      options,
    );
    return requiredList(record(body, path), "handoffs", path, apiHandoff);
  }

  /** Sessions that touched a project, newest first. `GET .../sessions`. */
  async sessions(args?: ApiSessionsArgs, options?: CallOptions): Promise<SessionSummary[]> {
    const where = "api.sessions";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    const path = `${projectPath(scope, where)}/sessions`;
    const body = await this.#get(
      path,
      {
        limit: numberParam(a.limit),
        offset: numberParam(a.offset),
        include_open: a.includeOpen === true ? "true" : undefined,
      },
      options,
    );
    return requiredList(record(body, path), "sessions", path, sessionSummary);
  }

  /** One session's observations, paged. `GET .../sessions/{id}/observations`. */
  async observations(
    sessionId: string,
    args?: ApiObservationsArgs,
    options?: CallOptions,
  ): Promise<ObservationsResult> {
    const where = "api.observations";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(sessionId, "sessionId", where);
    const path = `${projectPath(scope, where)}/sessions/${segment(sessionId, "sessionId", where)}/observations`;
    // The MCP tool treats null as omitted. URLSearchParams would send "null".
    const body = await this.#get(
      path,
      {
        limit: numberParam(a.limit ?? undefined),
        offset: numberParam(a.offset ?? undefined),
        order: a.order ?? undefined,
        kinds: a.kinds?.join(","),
        q: a.query ?? undefined,
        body_max_chars: numberParam(a.bodyMaxChars ?? undefined),
      },
      options,
    );
    return observationsResult(body, path);
  }

  /**
   * The project's token usage, as the dashboard's Tokens tab shows it.
   * `GET /api/v1/workspaces/{w}/projects/{p}/usage`.
   */
  async usage(args?: ApiUsageArgs, options?: CallOptions): Promise<UsageReport> {
    const where = "api.usage";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    const path = `${projectPath(scope, where)}/usage`;
    return usageReport(await this.#get(path, usageQuery(a), options), path);
  }

  /**
   * One session's token usage, as its dashboard page shows it.
   * `GET .../sessions/{id}/usage`.
   */
  async sessionUsage(
    sessionId: string,
    args?: ApiUsageArgs,
    options?: CallOptions,
  ): Promise<UsageReport> {
    const where = "api.sessionUsage";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(sessionId, "sessionId", where);
    const path = `${projectPath(scope, where)}/sessions/${segment(sessionId, "sessionId", where)}/usage`;
    return usageReport(await this.#get(path, usageQuery(a), options), path);
  }

  /**
   * A session's recorded retrievals, newest first (servers with
   * `[retrieval] record_history`). `GET .../sessions/{id}/retrievals`.
   */
  async retrievals(
    sessionId: string,
    args?: ApiRetrievalsArgs,
    options?: CallOptions,
  ): Promise<RetrievalHistory> {
    const where = "api.retrievals";
    const a = argsObject(args, where);
    const scope = this.#core.scope(a.scope, where);
    requireText(sessionId, "sessionId", where);
    const path = `${projectPath(scope, where)}/sessions/${segment(sessionId, "sessionId", where)}/retrievals`;
    return retrievalHistory(
      await this.#get(path, { offset: numberParam(a.offset), limit: numberParam(a.limit) }, options),
      path,
    );
  }

  /**
   * The managed-workstream overview across every scope. Root only once the
   * server distinguishes operators. `GET /api/v1/workstreams`.
   */
  async workstreams(args?: { page?: number }, options?: CallOptions): Promise<WorkstreamOverview> {
    const a = argsObject(args, "api.workstreams");
    const path = "/api/v1/workstreams";
    return workstreamOverview(await this.#get(path, { page: numberParam(a.page) }, options), path);
  }

  /**
   * Pending agent mail per readable project, counts only.
   * `GET /api/v1/inbox/pending-counts`.
   */
  async pendingCounts(options?: CallOptions): Promise<PendingCounts> {
    const path = "/api/v1/inbox/pending-counts";
    return pendingCounts(await this.#get(path, {}, options), path);
  }
}

function usageQuery(a: ApiUsageArgs): Record<string, string | undefined> {
  // Filters loaded from JSON can be null. URLSearchParams would send the word "null".
  return {
    calls_q: a.search ?? undefined,
    calls_sort: a.sort ?? undefined,
    calls_signal: a.signalsOnly === true ? "signals" : undefined,
    calls_offset: numberParam(a.offset ?? undefined),
    calls_model: a.model ?? undefined,
    calls_agent: a.agent ?? undefined,
    calls_session: a.session ?? undefined,
    calls_from: a.from ?? undefined,
    calls_until: a.until ?? undefined,
    calls_turn: a.turn ?? undefined,
    calls_tool: a.tool ?? undefined,
  };
}
