//! Pinned retrieval benchmarks, end to end through the real stack.
//!
//! Per question: replay its haystack sessions through `POST /hook/batch`
//! (production hook cadence), query with `memory_query` over MCP, and
//! score session-level hit@k / recall@k / recall-all@k against the dataset's
//! evidence labels. See `docs/benchmarks/` for published baselines and
//! `evals/README.md` for how to run.
//!
//! ## R2: A/B + the accuracy/latency/context triple
//!
//! With a candidate config (`--candidate` plus any `--candidate-*` knob),
//! the same question set runs through TWO server configs — a baseline and
//! a candidate — and the report gains a baseline→candidate delta. Every
//! run, single or A/B, now reports a triple per slice: retrieval accuracy
//! (hit@k / recall@k / recall-all@k), `memory_query` latency (p50/p95), and
//! the context tokens a result would cost the agent (chars/4 over returned
//! snippets).
//! Without a candidate config the single-config path is unchanged.
//!
//! ## Decomposing the retrieval gap
//!
//! Four opt-in instruments split a hit@k number into capture loss and
//! ranking loss (defaults reproduce the published baselines):
//!
//! - `--reachability` checks whether each answer-bearing turn survives
//!   into the page, the observations, and the embedder's 512-token window;
//! - `--engine grep` scores a whole-session term-overlap baseline with no
//!   server, calibrated against agentmemory's grep adapter;
//! - `--ingest whole-session|captured-session` writes one page per session
//!   through the real page write path instead of replaying hooks;
//! - `--date-prefix turn|session-start|none` moves the per-turn date.
//!
//! `--engine raw-rag` is an independent local-model reference over source
//! windows, with its own `--raw-rag-*` protocol settings and no server.

pub(crate) mod compare;
pub(crate) mod dataset;
pub(crate) mod grep;
pub(crate) mod ingest;
pub(crate) mod qa;
pub(crate) mod query;
mod raw_rag;
mod reachability;
pub(crate) mod report;
mod score;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use ai_memory_core::Sanitizer;
use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use tokio::sync::Semaphore;

use dataset::{DatasetVariant, Question};
use ingest::{DatePrefix, IngestMode, project_for, stored_session_uuid};
use server::{EvalEmbeddings, EvalServer, LaunchConfig};

mod server;

#[derive(clap::Args, Debug)]
pub struct RetrievalArgs {
    /// Dataset file in LongMemEval JSON format. Defaults to the selected
    /// variant's pinned path.
    #[arg(long)]
    dataset: Option<PathBuf>,

    /// Pinned dataset: `s` or `s-cleaned` for LongMemEval, or the bundled
    /// offline coding-session corpus `coding-v1`.
    #[arg(long, value_enum, default_value_t = Variant::S)]
    dataset_variant: Variant,

    /// Download the dataset first if the file is missing.
    #[arg(long)]
    fetch: bool,

    /// `ai-memory` server binary to benchmark. Build it first:
    /// `cargo build --release -p ai-memory-cli`.
    #[arg(long, default_value = "target/release/ai-memory")]
    server_bin: PathBuf,

    /// Score only the first N questions (deterministic prefix) — smoke
    /// runs and iteration. Omit for the entire selected dataset.
    #[arg(long)]
    sample: Option<usize>,

    /// Score only the first N scored (non-abstention) questions of each
    /// question type: a deterministic sample that covers every slice.
    /// Applied after `--sample`.
    #[arg(long)]
    stratify: Option<usize>,

    /// Score only these question ids (comma-separated or repeated), in
    /// dataset order. Applied before `--sample` and `--stratify`: a
    /// targeted re-run of a few questions without a full pass.
    #[arg(long = "question-id", value_delimiter = ',')]
    question_ids: Vec<String>,

    /// `server` drives a real `ai-memory serve`; `grep` scores whole-session
    /// term overlap; `raw-rag` runs local dense-window retrieval and a
    /// cross-encoder without a server (see the `--raw-rag-*` options).
    #[arg(long, value_enum, default_value_t = Engine::Server)]
    engine: Engine,

    #[command(flatten)]
    raw_rag: raw_rag::Args,

    /// After ingest, report how much answer-bearing evidence reaches the
    /// page, the observations, and the local embedder's 512-token window.
    /// Needs the local model's tokenizer (fetched into `evals/models/`).
    #[arg(long)]
    reachability: bool,

    /// Positive cutoffs for hit@k / recall@k / recall-all@k. The server
    /// supports up to 100 hits and Raw-RAG uses --raw-rag-top-k.
    #[arg(long, value_delimiter = ',', default_values_t = vec![1, 3, 5, 10])]
    ks: Vec<usize>,

    /// Maximum concurrent questions per server run. Zero runs one at a time.
    #[arg(long, default_value_t = 8)]
    concurrency: usize,

    /// Per-request HTTP timeout, seconds. Hook batches slow down as the
    /// store grows, and a timed-out batch cannot be retried safely (the
    /// server may have applied it), so long full runs need headroom.
    #[arg(long, default_value_t = 120)]
    http_timeout_secs: u64,

    /// Output root; a timestamped run dir is created under it.
    #[arg(long, default_value = "evals/runs")]
    out: PathBuf,

    /// Keep the server's temp data dir for post-mortem inspection.
    #[arg(long)]
    keep_data_dir: bool,

    /// Embed every haystack document live instead of reusing vectors cached
    /// under `evals/.cache/embeddings/` by earlier local-embeddings runs.
    /// This takes precedence over an explicit cache directory on either side.
    /// Query embeddings are never cached either way.
    #[arg(long)]
    no_embedding_cache: bool,

    // ---- baseline config knobs ----
    /// Baseline embedding mode: `none` (zero-LLM, vectors off, the
    /// default) or `local` (in-process all-MiniLM-L6-v2, vectors on; the
    /// model is fetched once into `evals/models/`, checksum-pinned).
    #[arg(long, default_value = "none")]
    embeddings: String,

    /// Turn the post-RRF reranker on for the baseline
    /// (`AI_MEMORY_RERANKER=llm`). Requires an LLM provider, which you
    /// must supply via `--server-env` — otherwise the server ignores it.
    #[arg(long)]
    reranker: bool,

    /// Turn the in-process local cross-encoder reranker on for the baseline
    /// (`AI_MEMORY_RERANKER=local`, `hindsight-ai/hs-rerank-1`; fetched once
    /// into `evals/models/`).
    #[arg(long)]
    local_reranker: bool,

    /// Extra server env for the baseline, `KEY=VALUE`, repeatable. The
    /// general escape hatch for any server knob (reranker provider,
    /// retrieval flags, future toggles).
    #[arg(long = "server-env", value_name = "KEY=VALUE")]
    server_env: Vec<String>,

    /// Extra `memory_query` argument for the baseline, `KEY=JSON`,
    /// repeatable (e.g. `--query-arg include_expired=true`). The value is
    /// parsed as JSON, falling back to a string. Lets future query knobs
    /// (`pin_first`, `include_superseded`, …) be A/B'd without new flags.
    /// `query`/`workspace`/`project`/`limit` are reserved by the harness.
    #[arg(long = "query-arg", value_name = "KEY=JSON")]
    query_arg: Vec<String>,

    /// How the haystack reaches the baseline server: `hooks` (the shipped
    /// capture path), `whole-session` (one page per raw session), or
    /// `captured-session` (one page per session holding the captured text).
    #[arg(long, value_enum, default_value_t = IngestMode::Hooks)]
    ingest: IngestMode,

    /// Where the baseline replay puts each session's date: `turn` (every
    /// turn, the published baselines), `session-start`, or `none`.
    #[arg(long, value_enum, default_value_t = DatePrefix::Turn)]
    date_prefix: DatePrefix,

    // ---- candidate config knobs (A/B mode) ----
    /// Enable A/B mode. Any `--candidate-*` option also enables it.
    /// The candidate inherits the baseline's embedding mode, ingest mode
    /// and date prefix unless overridden. To match the baseline, repeat
    /// any reranker, server environment and query options with their
    /// `--candidate-*` equivalents.
    #[arg(long)]
    candidate: bool,

    /// Candidate embedding mode (`none`/`local`); defaults to the
    /// baseline's `--embeddings`.
    #[arg(long)]
    candidate_embeddings: Option<String>,

    /// Turn the reranker on for the candidate.
    #[arg(long)]
    candidate_reranker: bool,

    /// Turn the in-process local cross-encoder reranker on for the candidate
    /// (`AI_MEMORY_RERANKER=local`, `hindsight-ai/hs-rerank-1`).
    #[arg(long)]
    candidate_local_reranker: bool,

    /// Extra server env for the candidate, `KEY=VALUE`, repeatable.
    #[arg(long = "candidate-server-env", value_name = "KEY=VALUE")]
    candidate_server_env: Vec<String>,

    /// Extra `memory_query` argument for the candidate, `KEY=JSON`,
    /// repeatable.
    #[arg(long = "candidate-query-arg", value_name = "KEY=JSON")]
    candidate_query_arg: Vec<String>,

    /// Candidate ingest mode; defaults to the baseline's `--ingest`.
    #[arg(long, value_enum)]
    candidate_ingest: Option<IngestMode>,

    /// Candidate date placement; defaults to the baseline's `--date-prefix`.
    #[arg(long, value_enum)]
    candidate_date_prefix: Option<DatePrefix>,

    // ---- QA-accuracy mode (R2b, opt-in, live LLM) ----
    #[command(flatten)]
    qa: qa::QaArgs,
}

impl RetrievalArgs {
    /// A/B mode is on when `--candidate` is set or any candidate knob is.
    fn ab_mode(&self) -> bool {
        self.candidate
            || self.candidate_embeddings.is_some()
            || self.candidate_reranker
            || self.candidate_local_reranker
            || !self.candidate_server_env.is_empty()
            || !self.candidate_query_arg.is_empty()
            || self.candidate_ingest.is_some()
            || self.candidate_date_prefix.is_some()
    }
}

/// `--dataset-variant`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Variant {
    S,
    SCleaned,
    CodingV1,
}

impl Variant {
    fn pinned(self) -> &'static DatasetVariant {
        match self {
            Self::S => &dataset::VARIANT_S,
            Self::SCleaned => &dataset::VARIANT_S_CLEANED,
            Self::CodingV1 => &dataset::VARIANT_CODING_V1,
        }
    }
}

/// `--engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Engine {
    Server,
    Grep,
    RawRag,
}

/// Where local-embeddings runs keep haystack document vectors between runs,
/// keyed by provider, model, dimension and text hash (gitignored).
const EMBEDDING_CACHE_DIR: &str = "evals/.cache/embeddings";
const EMBEDDING_CACHE_ENV: &str = "AI_MEMORY_EVAL_EMBEDDING_CACHE_DIR";

/// One resolved server + query configuration.
struct Knobs {
    /// Short label for reports (`baseline` / `candidate`).
    side: &'static str,
    embeddings: EvalEmbeddings,
    /// Effective embedding mode for report provenance.
    mode: &'static str,
    models_root: Option<PathBuf>,
    /// Effective document-embedding cache root for the server and report.
    embedding_cache: Option<PathBuf>,
    reranker: bool,
    local_reranker: bool,
    env: Vec<(String, String)>,
    query_args: serde_json::Map<String, serde_json::Value>,
    ingest: IngestMode,
    date_prefix: DatePrefix,
    /// Human-readable knob summary for the report.
    summary: String,
}

impl Knobs {
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn parse(
        side: &'static str,
        embeddings: &str,
        reranker: bool,
        server_env: &[String],
        query_arg: &[String],
        ingest: IngestMode,
        date_prefix: DatePrefix,
    ) -> Result<Self> {
        Self::parse_with_local_reranker(
            side,
            embeddings,
            reranker,
            false,
            server_env,
            query_arg,
            ingest,
            date_prefix,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn parse_with_local_reranker(
        side: &'static str,
        embeddings: &str,
        reranker: bool,
        local_reranker_flag: bool,
        server_env: &[String],
        query_arg: &[String],
        ingest: IngestMode,
        date_prefix: DatePrefix,
    ) -> Result<Self> {
        if reranker && local_reranker_flag {
            bail!("{side}: pass at most one of --reranker and --local-reranker");
        }
        if !matches!(embeddings, "none" | "local") {
            bail!("{side}: --embeddings must be `none` or `local`, got {embeddings}");
        }
        let mut env = parse_env(side, server_env)?;
        // The last override wins in the child. Normalize the key so a
        // mixed-case spelling cannot leave two competing values on Unix.
        let mut provider = embeddings;
        let mut reranker_backend = if local_reranker_flag {
            "local"
        } else if reranker {
            "llm"
        } else {
            ""
        };
        for (key, value) in &mut env {
            if key.eq_ignore_ascii_case("AI_MEMORY_EMBEDDING_PROVIDER") {
                key.make_ascii_uppercase();
                provider = value.trim();
            } else if key.eq_ignore_ascii_case("AI_MEMORY_RERANKER") {
                key.make_ascii_uppercase();
                reranker_backend = value.trim();
            }
        }
        let (embeddings_kind, mode, embeddings) = match provider {
            "none" | "off" | "disabled" => (EvalEmbeddings::None, "zero-llm", "none"),
            "local" => (EvalEmbeddings::Local, "local-embeddings", "local"),
            // An empty provider lets the server download a model even on a
            // run intended to have vectors off.
            "" => bail!(
                "{side}: AI_MEMORY_EMBEDDING_PROVIDER is empty, use 'none' to disable embeddings"
            ),
            _ => (EvalEmbeddings::External, "external-embeddings", "external"),
        };
        let local_reranker = reranker_backend.eq_ignore_ascii_case("local")
            || reranker_backend.eq_ignore_ascii_case("hs-rerank-1");
        let reranker = reranker_backend.eq_ignore_ascii_case("llm");
        let models_root = (local_reranker || embeddings_kind == EvalEmbeddings::Local)
            .then(|| PathBuf::from("evals/models"));
        let query_args = parse_query_args(side, query_arg)?;

        let reranker_label = if local_reranker {
            "local"
        } else if reranker_backend.is_empty() {
            "off"
        } else {
            "on"
        };
        let mut summary = format!("embeddings={embeddings} reranker={reranker_label}");
        // A value kept in the summary still goes through the built-in
        // sanitizer: a name check cannot see a password inside a URL or a
        // provider key passed under an unrelated name.
        let sanitizer = Sanitizer::builtin();
        for (k, v) in &env {
            // The summary is the report's `config:` line, which gets copied
            // into docs/benchmarks/: a credential is named, never printed.
            let shown = if is_credential_env_name(k) {
                "<redacted>".to_owned()
            } else {
                sanitizer.scrub(v)
            };
            summary.push_str(&format!(" env:{k}={shown}"));
        }
        for (k, v) in &query_args {
            let shown = sanitizer.scrub(&v.to_string());
            summary.push_str(&format!(" arg:{k}={shown}"));
        }
        // Only non-default ablations are named, so a default run's summary
        // reads exactly as the published baselines do.
        if ingest != IngestMode::Hooks {
            summary.push_str(&format!(" ingest={}", ingest.as_str()));
        }
        if date_prefix != DatePrefix::Turn {
            summary.push_str(&format!(" date_prefix={}", date_prefix.as_str()));
        }

        Ok(Self {
            side,
            embeddings: embeddings_kind,
            mode,
            models_root,
            embedding_cache: None,
            reranker,
            local_reranker,
            env,
            query_args,
            ingest,
            date_prefix,
            summary,
        })
    }

    /// Resolve the last explicit directory once, before launching the server.
    /// Consume the overrides so they cannot re-enable caching on a cold run.
    fn configure_embedding_cache(&mut self, default_root: Option<&std::path::Path>) {
        let mut explicit = None;
        self.env.retain(|(key, value)| {
            if key.eq_ignore_ascii_case(EMBEDDING_CACHE_ENV) {
                explicit = Some(PathBuf::from(value));
                return false;
            }
            true
        });
        self.embedding_cache = match (self.embeddings, default_root, explicit) {
            (EvalEmbeddings::None, _, _) => None,
            (_, None, Some(path)) if !path.as_os_str().is_empty() => {
                self.summary.push_str(" --no-embedding-cache");
                None
            }
            (_, None, _) => None,
            (_, _, Some(path)) => (!path.as_os_str().is_empty()).then_some(path),
            (EvalEmbeddings::Local, Some(root), None) => Some(root.to_path_buf()),
            (EvalEmbeddings::External, _, None) => None,
        };
    }

    fn launch_config(&self) -> LaunchConfig<'_> {
        LaunchConfig {
            embeddings: self.embeddings,
            models_root: self.models_root.as_deref(),
            embedding_cache: self.embedding_cache.as_deref(),
            reranker: self.reranker,
            local_reranker: self.local_reranker,
            env: &self.env,
        }
    }
}

fn parse_env(side: &str, items: &[String]) -> Result<Vec<(String, String)>> {
    items
        .iter()
        .map(|item| {
            let (k, v) = item.split_once('=').ok_or_else(|| {
                anyhow::anyhow!("{side}: --server-env `{item}` must be KEY=VALUE")
            })?;
            if k.is_empty() {
                bail!("{side}: --server-env `{item}` has an empty key");
            }
            Ok((k.to_string(), v.to_string()))
        })
        .collect()
}

/// Whether a `--server-env` name holds a credential, judged by its
/// `_`-separated words. Words rather than a closed list of names, because
/// `[[llm_fallbacks]] api_key_env` lets an operator pick any variable name;
/// `HEADERS` covers an `Authorization` header in `AI_MEMORY_LLM_HEADERS`.
/// A false positive only hides a value from the report.
fn is_credential_env_name(name: &str) -> bool {
    const WORDS: [&str; 8] = [
        "KEY",
        "APIKEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIALS",
        "HEADERS",
    ];
    name.split('_')
        .any(|word| WORDS.iter().any(|w| word.eq_ignore_ascii_case(w)))
}

/// Reserved args the harness always sets; a config may not override them.
const RESERVED_QUERY_ARGS: [&str; 4] = ["query", "workspace", "project", "limit"];

fn parse_query_args(
    side: &str,
    items: &[String],
) -> Result<serde_json::Map<String, serde_json::Value>> {
    let mut map = serde_json::Map::new();
    for item in items {
        let (k, v) = item
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("{side}: --query-arg `{item}` must be KEY=JSON"))?;
        if k.is_empty() {
            bail!("{side}: --query-arg `{item}` has an empty key");
        }
        if RESERVED_QUERY_ARGS.contains(&k) {
            bail!("{side}: --query-arg key `{k}` is reserved by the harness");
        }
        // Parse as JSON, else treat the raw text as a string value.
        let value = serde_json::from_str::<serde_json::Value>(v)
            .unwrap_or_else(|_| serde_json::Value::String(v.to_string()));
        map.insert(k.to_string(), value);
    }
    Ok(map)
}

pub async fn run(args: RetrievalArgs) -> Result<()> {
    if args.ks.is_empty() || args.ks.contains(&0) {
        bail!("--ks must be a nonempty list of positive cutoffs");
    }
    // memory_query silently clamps the requested limit to 100. A report
    // labeled hit@150 would still only have the first 100 hits to score.
    if args.engine == Engine::Server && args.ks.iter().any(|&k| k > 100) {
        bail!("server --ks must be within 1..=100, the memory_query result limit");
    }
    if args.engine != Engine::RawRag && !args.raw_rag.is_default() {
        bail!("--raw-rag-* options require --engine raw-rag");
    }
    if args.engine == Engine::RawRag {
        args.raw_rag.validate()?;
        if args.ab_mode()
            || args.reachability
            || args.reranker
            || args.local_reranker
            || args.embeddings != "none"
            || !args.server_env.is_empty()
            || !args.query_arg.is_empty()
            || args.ingest != IngestMode::Hooks
            || args.date_prefix != DatePrefix::Turn
            || args.keep_data_dir
            || args.no_embedding_cache
        {
            bail!(
                "--engine raw-rag runs alone: use --raw-rag-* options, not server/candidate/ingest/reachability knobs; --qa is supported"
            );
        }
    }
    if args.engine == Engine::Server && args.concurrency > Semaphore::MAX_PERMITS {
        bail!(
            "server --concurrency cannot exceed {} (got {})",
            Semaphore::MAX_PERMITS,
            args.concurrency
        );
    }
    // Captured at launch: a long run must not stamp its report with a
    // commit that landed while it was in flight.
    let commit = report::commit_sha();
    let variant = args.dataset_variant.pinned();
    let dataset_path = args
        .dataset
        .clone()
        .unwrap_or_else(|| PathBuf::from(variant.default_path));
    if args.fetch && !dataset_path.exists() {
        dataset::fetch(&dataset_path, variant).await?;
    }
    let mut questions = dataset::load(&dataset_path, variant)?;
    let total_loaded = questions.len();
    if !args.question_ids.is_empty() {
        let unknown: Vec<&String> = args
            .question_ids
            .iter()
            .filter(|id| !questions.iter().any(|q| &q.question_id == *id))
            .collect();
        if !unknown.is_empty() {
            bail!("--question-id not in the dataset: {unknown:?}");
        }
        questions.retain(|q| args.question_ids.contains(&q.question_id));
    }
    if let Some(n) = args.sample {
        questions.truncate(n);
    }
    let abstention: Vec<Question> = questions
        .iter()
        .filter(|q| q.is_abstention())
        .cloned()
        .collect();
    questions.retain(|q| !q.is_abstention());
    if let Some(per_type) = args.stratify {
        questions = dataset::stratify(questions, per_type);
    }
    if questions.is_empty() {
        bail!(
            "no questions to score after filtering. Check --question-id, --sample and --stratify. Abstention questions are excluded."
        );
    }
    tracing::info!(
        loaded = total_loaded,
        scored = questions.len(),
        abstention_excluded = abstention.len(),
        "dataset ready"
    );

    let stamp: String = Timestamp::now()
        .to_string()
        .chars()
        .map(|c| if c == ':' || c == '.' { '-' } else { c })
        .collect();
    let run_dir = args.out.join(format!("{stamp}-retrieval"));

    if args.engine == Engine::Grep {
        if args.ab_mode() || args.reachability || args.qa.enabled {
            bail!("--engine grep runs alone: no candidate, --reachability, or --qa");
        }
        let report = run_grep(&args, variant, &questions, abstention.len(), &commit);
        std::fs::create_dir_all(&run_dir)?;
        std::fs::write(
            run_dir.join("report.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        let md = report::to_markdown(&report);
        std::fs::write(run_dir.join("report.md"), &md)?;
        println!("{md}");
        println!("run dir: {}", run_dir.display());
        return Ok(());
    }

    if args.engine == Engine::RawRag {
        let run = RunContext {
            args: &args,
            variant,
            questions: &questions,
            abstention_n: abstention.len(),
            commit: &commit,
            qa: resolve_qa(&args.qa),
            embed_window: None,
        };
        let report = raw_rag::run(&run).await?;
        std::fs::create_dir_all(&run_dir)?;
        std::fs::write(
            run_dir.join("report.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        let md = report::to_markdown(&report);
        std::fs::write(run_dir.join("report.md"), &md)?;
        println!("{md}");
        println!("run dir: {}", run_dir.display());
        return Ok(());
    }

    if !args.server_bin.exists() {
        bail!(
            "server binary {} not found — run `cargo build --release -p ai-memory-cli` first",
            args.server_bin.display()
        );
    }

    let mut baseline = Knobs::parse_with_local_reranker(
        "baseline",
        &args.embeddings,
        args.reranker,
        args.local_reranker,
        &args.server_env,
        &args.query_arg,
        args.ingest,
        args.date_prefix,
    )?;
    let mut candidate = if args.ab_mode() {
        let embeddings = args
            .candidate_embeddings
            .clone()
            .unwrap_or_else(|| args.embeddings.clone());
        Some(Knobs::parse_with_local_reranker(
            "candidate",
            &embeddings,
            args.candidate_reranker,
            args.candidate_local_reranker,
            &args.candidate_server_env,
            &args.candidate_query_arg,
            args.candidate_ingest.unwrap_or(args.ingest),
            args.candidate_date_prefix.unwrap_or(args.date_prefix),
        )?)
    } else {
        None
    };

    let cache_root = (!args.no_embedding_cache)
        .then(|| std::path::absolute(EMBEDDING_CACHE_DIR))
        .transpose()
        .context("resolving the embedding cache directory")?;
    for knobs in std::iter::once(&mut baseline).chain(candidate.as_mut()) {
        knobs.configure_embedding_cache(cache_root.as_deref());
    }

    // Fetch each local embedding model required by baseline, candidate, or
    // `--reachability` (inspecting `AI_MEMORY_EMBEDDING_MODEL` per side).
    let local_models = required_local_models(&baseline, candidate.as_ref(), args.reachability)?;
    if !local_models.is_empty() {
        let root = PathBuf::from("evals/models");
        for spec in local_models {
            if !ai_memory_llm::model_present_for(&root, spec) {
                tracing::info!(
                    model = spec.id,
                    approx_mb = spec.approx_download_mb,
                    "fetching local embedding model into evals/models"
                );
                ai_memory_llm::fetch_model_for(&root, spec).await?;
            } else if args.fetch {
                // Verify pinned SHA-256 digests when `--fetch` is requested so
                // a partial or drifted cached file is repaired before launch.
                ai_memory_llm::fetch_model_for(&root, spec).await?;
            }
        }
    }

    let needs_local_rerank =
        baseline.local_reranker || candidate.as_ref().is_some_and(|c| c.local_reranker);
    if needs_local_rerank {
        let root = PathBuf::from("evals/models");
        if !ai_memory_llm::local_rerank_model_present(&root) {
            tracing::info!(
                "fetching the local cross-encoder reranker (hindsight-ai/hs-rerank-1) into evals/models (~250 MB)"
            );
            ai_memory_llm::fetch_local_rerank_model(&root).await?;
        }
    }

    // QA-accuracy mode (R2b): opt-in, live LLM. Resolve the answerer +
    // grader once and share them across both configs. If QA is requested but
    // a provider/key can't be resolved, SKIP cleanly (retrieval metrics are
    // unaffected) rather than failing the run — mirroring live-LLM tests.
    let qa_engine = resolve_qa(&args.qa);

    // The embedder-window check reads the model's own tokenizer.
    let embed_window = if args.reachability {
        Some(Arc::new(reachability::EmbedWindow::load(
            std::path::Path::new("evals/models"),
        )?))
    } else {
        None
    };

    let abstention_n = abstention.len();
    let run = RunContext {
        args: &args,
        variant,
        questions: &questions,
        abstention_n,
        commit: &commit,
        qa: qa_engine.clone(),
        embed_window,
    };
    let baseline_report = run_config(&run, &baseline).await?;

    // Timestamped run dir shared by single-config and A/B outputs.
    std::fs::create_dir_all(&run_dir)?;

    match candidate {
        None => {
            std::fs::write(
                run_dir.join("report.json"),
                serde_json::to_vec_pretty(&baseline_report)?,
            )?;
            let md = report::to_markdown(&baseline_report);
            std::fs::write(run_dir.join("report.md"), &md)?;
            println!("{md}");
        }
        Some(candidate) => {
            let candidate_report = run_config(&run, &candidate).await?;
            let ab = report::AbReport::new(baseline_report, candidate_report);
            std::fs::write(run_dir.join("report.json"), serde_json::to_vec_pretty(&ab)?)?;
            let md = report::ab_to_markdown(&ab);
            std::fs::write(run_dir.join("report.md"), &md)?;
            println!("{md}");
        }
    }
    println!("run dir: {}", run_dir.display());
    Ok(())
}

fn local_model_for_knobs(knobs: &Knobs) -> Result<Option<&'static ai_memory_llm::LocalModelSpec>> {
    if knobs.embeddings != EvalEmbeddings::Local {
        return Ok(None);
    }
    let model_override = knobs
        .env
        .iter()
        .rfind(|(k, _)| k.eq_ignore_ascii_case("AI_MEMORY_EMBEDDING_MODEL"))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty());
    match model_override {
        Some(name) => ai_memory_llm::resolve_local_model(name)
            .map(Some)
            .with_context(|| format!("{}: invalid AI_MEMORY_EMBEDDING_MODEL", knobs.side)),
        None => Ok(Some(ai_memory_llm::DEFAULT_LOCAL_MODEL)),
    }
}

fn required_local_models(
    baseline: &Knobs,
    candidate: Option<&Knobs>,
    reachability: bool,
) -> Result<Vec<&'static ai_memory_llm::LocalModelSpec>> {
    let mut specs = Vec::new();
    let mut push = |spec: &'static ai_memory_llm::LocalModelSpec| {
        if !specs.contains(&spec) {
            specs.push(spec);
        }
    };
    if let Some(spec) = local_model_for_knobs(baseline)? {
        push(spec);
    }
    if let Some(cand) = candidate
        && let Some(spec) = local_model_for_knobs(cand)?
    {
        push(spec);
    }
    if reachability {
        push(ai_memory_llm::DEFAULT_LOCAL_MODEL);
    }
    Ok(specs)
}

fn resolve_qa(args: &qa::QaArgs) -> Option<Arc<qa::QaEngine>> {
    if !args.enabled {
        return None;
    }
    match qa::QaEngine::resolve(args) {
        Ok(engine) => {
            println!("QA-accuracy mode ON (live LLM): {}", engine.summary());
            tracing::info!(qa = engine.summary(), "QA-accuracy mode enabled");
            Some(Arc::new(engine))
        }
        Err(e) => {
            println!("QA-accuracy mode requested but SKIPPED: {e:#}");
            tracing::warn!(error = %format!("{e:#}"), "QA-accuracy mode skipped");
            None
        }
    }
}

/// Everything a config run shares with its A/B twin.
struct RunContext<'a> {
    args: &'a RetrievalArgs,
    variant: &'static DatasetVariant,
    questions: &'a [Question],
    abstention_n: usize,
    commit: &'a str,
    qa: Option<Arc<qa::QaEngine>>,
    embed_window: Option<Arc<reachability::EmbedWindow>>,
}

/// What one question's task hands back for aggregation.
struct QuestionRun {
    score: score::QuestionScore,
    ingest: ingest::IngestStats,
    reach: Option<reachability::QuestionReach>,
}

/// Launch one server config, replay + query + score the whole question
/// set through it, and build its [`report::Report`]. Each config gets a
/// fresh server (and fresh data dir) so ingestion never bleeds between
/// baseline and candidate.
async fn run_config(run: &RunContext<'_>, knobs: &Knobs) -> Result<report::Report> {
    let args = run.args;
    let server = EvalServer::launch(&args.server_bin, args.keep_data_dir, &knobs.launch_config())
        .await
        .with_context(|| format!("launching {} server", knobs.side))?;
    tracing::info!(
        side = knobs.side,
        url = server.base_url,
        data_dir = %server.data_dir_path.display(),
        config = knobs.summary,
        "eval server up"
    );

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(args.http_timeout_secs))
        .build()?;
    let max_k = args.ks.iter().copied().max().unwrap_or(10);
    let ks = Arc::new(args.ks.clone());
    let base_url = Arc::new(server.base_url.clone());
    let client = Arc::new(client);
    let query_args = Arc::new(knobs.query_args.clone());
    let (ingest_mode, date_prefix) = (knobs.ingest, knobs.date_prefix);
    let reach_on = args.reachability;

    let started = std::time::Instant::now();
    let concurrency = args.concurrency.max(1);
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let mut tasks = tokio::task::JoinSet::new();
    for q in run.questions.iter().cloned() {
        let permit = semaphore.clone().acquire_owned().await?;
        let (client, base_url, ks, query_args, qa, embed_window) = (
            client.clone(),
            base_url.clone(),
            ks.clone(),
            query_args.clone(),
            run.qa.clone(),
            run.embed_window.clone(),
        );
        tasks.spawn(async move {
            let _permit = permit;
            let ingest_stats = match ingest_mode {
                IngestMode::Hooks => {
                    ingest::ingest_question(&client, &base_url, &q, date_prefix).await
                }
                mode => {
                    ingest::write_session_pages(&client, &base_url, &q, mode, date_prefix).await
                }
            }
            .with_context(|| format!("ingesting {}", q.question_id))?;
            let outcome = query::memory_query(
                &client,
                &base_url,
                ingest::EVAL_WORKSPACE,
                &project_for(&q),
                &q.question,
                max_k,
                &query_args,
            )
            .await
            .with_context(|| format!("querying {}", q.question_id))?;
            let evidence: HashSet<uuid::Uuid> = q
                .answer_session_ids
                .iter()
                .map(|s| stored_session_uuid(&q, s))
                .collect();
            let mut score = score::score_question(
                &q.question_id,
                &q.question_type,
                &evidence,
                &outcome.retrieved,
                &ks,
                outcome.latency.as_millis(),
                outcome.context_tokens,
            );
            score.top_five_context_tokens = Some(outcome.top_five_context_tokens());
            score.ingest_ms = ingest_stats.elapsed.as_millis();
            score.raw_hits = outcome.raw_hits;
            score.vector_stream_active = outcome.vector_stream_active;
            // Read back only after the query, so the measurement never
            // changes what the query saw.
            let reach = if reach_on {
                Some(
                    reachability::measure_question(
                        &client,
                        &base_url,
                        &q,
                        ingest_mode,
                        date_prefix,
                        embed_window.as_deref(),
                    )
                    .await
                    .with_context(|| format!("reachability for {}", q.question_id))?,
                )
            } else {
                None
            };
            // QA-accuracy (R2b): answer + grade. A QA failure for one
            // question is logged and left ungraded — it must not waste the
            // whole retrieval run (retrieval numbers are already collected).
            if let Some(engine) = qa.as_ref() {
                match engine
                    .evaluate(&q.question, &q.gold_answer_text(), &outcome)
                    .await
                {
                    Ok(qa_outcome) => score.qa = Some(qa_outcome),
                    Err(e) => tracing::warn!(
                        question = q.question_id,
                        error = %format!("{e:#}"),
                        "QA grading failed; question left ungraded"
                    ),
                }
            }
            tracing::info!(
                question = q.question_id,
                items = ingest_stats.items,
                retrieved = outcome.retrieved.len(),
                latency_ms = outcome.latency.as_millis() as u64,
                context_tokens = outcome.context_tokens,
                hit_at_max = score.hit_at.values().next_back().copied().unwrap_or(0.0),
                qa_correct = score.qa.as_ref().map(|o| o.correct),
                "scored"
            );
            anyhow::Ok(QuestionRun {
                score,
                ingest: ingest_stats,
                reach,
            })
        });
    }

    // Collect everything before judging: one bad question must not waste
    // the other 499, but a partial run must never masquerade as a
    // publishable number either — any failure aborts before reporting.
    let mut scores = Vec::new();
    let mut ingests = Vec::new();
    let mut reaches = Vec::new();
    let mut failures = Vec::new();
    while let Some(res) = tasks.join_next().await {
        match res.context("task panicked")? {
            Ok(done) => {
                scores.push(done.score);
                ingests.push(done.ingest);
                reaches.extend(done.reach);
            }
            Err(e) => failures.push(format!("{e:#}")),
        }
    }
    if !failures.is_empty() {
        for f in &failures {
            tracing::error!("{f}");
        }
        bail!(
            "{} config: {} of {} questions failed; no report written",
            knobs.side,
            failures.len(),
            failures.len() + scores.len()
        );
    }
    let wall = started.elapsed();
    scores.sort_by(|a, b| a.question_id.cmp(&b.question_id));
    reaches.sort_by(|a, b| a.question_id.cmp(&b.question_id));

    let slices = score::aggregate(&scores, &args.ks);
    Ok(report::Report {
        generated_at: Timestamp::now().to_string(),
        commit: run.commit.to_string(),
        hardware: report::hardware(),
        dataset: run.variant.name,
        dataset_sha256: run.variant.sha256,
        mode: knobs.mode,
        config: knobs.summary.clone(),
        embedding_cache: knobs.embedding_cache.is_some(),
        questions_scored: scores.len(),
        abstention_excluded: run.abstention_n,
        ks: args.ks.clone(),
        qa: run.qa.as_ref().map(|e| e.report_meta()),
        ingest: Some(report::IngestSummary::new(
            ingest_mode,
            date_prefix,
            concurrency,
            &ingests,
            wall,
        )),
        reachability: (!reaches.is_empty()).then(|| report::ReachabilityReport {
            slices: reachability::aggregate(&reaches),
            per_question: reaches,
        }),
        raw_rag: None,
        slices,
        per_question: scores,
    })
}

/// `--engine grep`: rank every question's raw haystack in-process.
fn run_grep(
    args: &RetrievalArgs,
    variant: &'static DatasetVariant,
    questions: &[Question],
    abstention_n: usize,
    commit: &str,
) -> report::Report {
    let scores: Vec<score::QuestionScore> = questions
        .iter()
        .map(|q| {
            let started = std::time::Instant::now();
            let ranked = grep::rank_question(q);
            let latency = started.elapsed().as_millis();
            let retrieved: Vec<query::Retrieved> = ranked
                .into_iter()
                .map(|id| query::Retrieved {
                    session_uuid: Some(id),
                })
                .collect();
            let evidence: HashSet<uuid::Uuid> = q
                .answer_session_ids
                .iter()
                .map(|s| stored_session_uuid(q, s))
                .collect();
            score::score_question(
                &q.question_id,
                &q.question_type,
                &evidence,
                &retrieved,
                &args.ks,
                latency,
                0,
            )
        })
        .collect();
    let slices = score::aggregate(&scores, &args.ks);
    report::Report {
        generated_at: Timestamp::now().to_string(),
        commit: commit.to_string(),
        hardware: report::hardware(),
        dataset: variant.name,
        dataset_sha256: variant.sha256,
        mode: "grep",
        config: "engine=grep (whole raw session, term overlap, no server)".into(),
        embedding_cache: false,
        questions_scored: scores.len(),
        abstention_excluded: abstention_n,
        ks: args.ks.clone(),
        qa: None,
        ingest: None,
        reachability: None,
        raw_rag: None,
        slices,
        per_question: scores,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_args_parse_json_and_string_and_reject_reserved() {
        let m = parse_query_args(
            "baseline",
            &[
                "include_expired=true".into(),
                "note=hello world".into(),
                "top=5".into(),
            ],
        )
        .unwrap();
        assert_eq!(m["include_expired"], serde_json::json!(true));
        assert_eq!(m["note"], serde_json::json!("hello world"));
        assert_eq!(m["top"], serde_json::json!(5));

        let err = parse_query_args("baseline", &["query=x".into()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("reserved"), "{err}");
        let err = parse_query_args("baseline", &["bad".into()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("KEY=JSON"), "{err}");
    }

    #[test]
    fn server_env_parses_key_value_pairs() {
        let e = parse_env(
            "baseline",
            &["AI_MEMORY_RERANKER=llm".into(), "A=b=c".into()],
        )
        .unwrap();
        assert_eq!(e[0], ("AI_MEMORY_RERANKER".into(), "llm".into()));
        // split_once keeps everything after the first `=` in the value.
        assert_eq!(e[1], ("A".into(), "b=c".into()));
        assert!(parse_env("baseline", &["nope".into()]).is_err());
    }

    #[test]
    fn knobs_summary_reflects_the_matrix() {
        let k = Knobs::parse(
            "candidate",
            "local",
            true,
            &["AI_MEMORY_LLM_PROVIDER=openai".into()],
            &["include_expired=true".into()],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        assert!(k.summary.contains("embeddings=local"));
        assert!(k.summary.contains("reranker=on"));
        assert!(k.summary.contains("env:AI_MEMORY_LLM_PROVIDER=openai"));
        assert!(k.summary.contains("arg:include_expired=true"));
        assert_eq!(k.mode, "local-embeddings");
        // Default ablations stay out of the summary (baseline reports
        // read as before); non-default ones are named.
        assert!(!k.summary.contains("ingest="));
        assert!(!k.summary.contains("date_prefix="));
        let k = Knobs::parse(
            "candidate",
            "none",
            false,
            &[],
            &[],
            IngestMode::WholeSession,
            DatePrefix::SessionStart,
        )
        .unwrap();
        assert!(k.summary.contains("ingest=whole-session"));
        assert!(k.summary.contains("date_prefix=session-start"));
    }

    #[test]
    fn embedding_cache_defaults_to_local_embedding_servers() {
        let root = std::path::Path::new("/cache");
        let parse = |embeddings| {
            Knobs::parse(
                "baseline",
                embeddings,
                false,
                &[],
                &[],
                IngestMode::Hooks,
                DatePrefix::Turn,
            )
            .unwrap()
        };
        let mut local = parse("local");
        assert_eq!(local.launch_config().embedding_cache, None);
        local.configure_embedding_cache(Some(root));
        assert_eq!(local.launch_config().embedding_cache, Some(root));
        // The published config line stays comparable with earlier runs.
        assert_eq!(local.summary, "embeddings=local reranker=off");

        let mut fts = parse("none");
        fts.configure_embedding_cache(Some(root));
        assert_eq!(fts.launch_config().embedding_cache, None);
    }

    #[test]
    fn embedding_cache_overrides_match_the_server_and_report() {
        let root = std::path::Path::new("/default");
        let check = |side, provider, values: &[&str], cold: bool, expected: Option<&str>| {
            let mut env = vec![format!("AI_MEMORY_EMBEDDING_PROVIDER={provider}")];
            for value in values {
                env.push(format!("AI_MEMORY_EVAL_EMBEDDING_CACHE_DIR={value}"));
            }
            let mut knobs = Knobs::parse(
                side,
                "none",
                false,
                &env,
                &[],
                IngestMode::Hooks,
                DatePrefix::Turn,
            )
            .unwrap();
            knobs.configure_embedding_cache((!cold).then_some(root));
            let launch = knobs.launch_config();
            assert_eq!(launch.embedding_cache, expected.map(std::path::Path::new));
            assert_eq!(knobs.summary.contains(" --no-embedding-cache"), cold);
            // No later environment override may change the reported setting.
            assert!(
                !launch
                    .env
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case(EMBEDDING_CACHE_ENV))
            );
        };
        check("baseline", "local", &["/cache", ""], false, None);
        check("candidate", "local", &["", "/cache"], false, Some("/cache"));
        check(
            "baseline",
            "openai-compat",
            &["/cache"],
            false,
            Some("/cache"),
        );
        check("candidate", "none", &["/cache"], false, None);
        for provider in ["local", "openai-compat"] {
            check("candidate", provider, &["/cache"], true, None);
        }
    }

    #[test]
    fn provider_overrides_control_model_seeding_cache_and_reports() {
        let cache = std::path::Path::new("/cache");
        let parse = |flag, env: &[String]| {
            let mut knobs = Knobs::parse(
                "baseline",
                flag,
                false,
                env,
                &[],
                IngestMode::Hooks,
                DatePrefix::Turn,
            )
            .unwrap();
            knobs.configure_embedding_cache(Some(cache));
            knobs
        };
        for provider in ["none", "off", "disabled"] {
            let disabled = parse(
                "local",
                &[
                    "AI_MEMORY_EMBEDDING_PROVIDER=local".into(),
                    format!("AI_MEMORY_EMBEDDING_PROVIDER={provider}"),
                ],
            );
            assert!(local_model_for_knobs(&disabled).unwrap().is_none());
            let launch = disabled.launch_config();
            assert!(launch.embeddings == EvalEmbeddings::None);
            assert_eq!(launch.models_root, None);
            assert_eq!(launch.embedding_cache, None);
            assert_eq!(disabled.mode, "zero-llm");
            assert!(disabled.summary.starts_with("embeddings=none "));
        }

        let local = parse("none", &["ai_memory_embedding_provider=local".into()]);
        assert!(local_model_for_knobs(&local).unwrap().is_some());
        let launch = local.launch_config();
        assert!(launch.embeddings == EvalEmbeddings::Local);
        assert_eq!(launch.env[0].0, "AI_MEMORY_EMBEDDING_PROVIDER");
        assert_eq!(
            launch.models_root,
            Some(std::path::Path::new("evals/models"))
        );
        assert_eq!(launch.embedding_cache, Some(cache));
        assert_eq!(local.mode, "local-embeddings");
        assert!(local.summary.starts_with("embeddings=local "));
    }

    #[test]
    fn blank_provider_does_not_start_an_implicit_model_download() {
        let result = Knobs::parse(
            "candidate",
            "none",
            false,
            &["AI_MEMORY_EMBEDDING_PROVIDER= ".into()],
            &[],
            IngestMode::Hooks,
            DatePrefix::Turn,
        );
        assert!(
            matches!(result, Err(err) if err.to_string().contains("AI_MEMORY_EMBEDDING_PROVIDER is empty"))
        );
    }

    #[test]
    fn knobs_summary_names_credentials_without_their_values() {
        let k = Knobs::parse(
            "candidate",
            "none",
            true,
            &[
                "OPENAI_API_KEY=sk-test-123".into(),
                "AI_MEMORY_AUTH_TOKEN=tok-456".into(),
                "AI_MEMORY_LLM_HEADERS=authorization=Bearer hdr-789".into(),
                "MY_ROUTER_SECRET=sec-000".into(),
                "AI_MEMORY_LLM_PROVIDER=openai".into(),
                "AI_MEMORY_RETRIEVAL__OBSERVATION_STREAM=true".into(),
            ],
            &[],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        for secret in ["sk-test-123", "tok-456", "hdr-789", "sec-000"] {
            assert!(
                !k.summary.contains(secret),
                "{secret} leaked: {}",
                k.summary
            );
        }
        assert!(k.summary.contains("env:OPENAI_API_KEY=<redacted>"));
        assert!(k.summary.contains("env:AI_MEMORY_AUTH_TOKEN=<redacted>"));
        // Other knobs keep their value: a published report says what ran.
        assert!(k.summary.contains("env:AI_MEMORY_LLM_PROVIDER=openai"));
        assert!(
            k.summary
                .contains("env:AI_MEMORY_RETRIEVAL__OBSERVATION_STREAM=true")
        );
        // The server still gets the real value.
        assert!(
            k.env
                .contains(&("OPENAI_API_KEY".into(), "sk-test-123".into()))
        );
    }

    #[test]
    fn knobs_summary_scrubs_secrets_in_values_it_keeps() {
        let k = Knobs::parse(
            "candidate",
            "none",
            true,
            &[
                "AI_MEMORY_LLM_BASE_URL=https://evaluser:hunter2pass@llm.example.test/v1".into(),
                "AI_MEMORY_RERANKER_MODEL=sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
                "AI_MEMORY_LLM_PROVIDER=openai".into(),
            ],
            &[r#"filter={"note":"ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#.into()],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        for secret in [
            "hunter2pass",
            "sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "ghp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        ] {
            assert!(
                !k.summary.contains(secret),
                "{secret} leaked: {}",
                k.summary
            );
        }
        // Control: a value with nothing secret in it reads as given.
        assert!(k.summary.contains("env:AI_MEMORY_LLM_PROVIDER=openai"));
        assert!(k.summary.contains("env:AI_MEMORY_LLM_BASE_URL="));
        // The server and the query still get the real values.
        assert!(k.env.iter().any(|(_, v)| v.contains("hunter2pass")));
    }

    #[test]
    fn credential_env_names_match_whole_words() {
        for name in [
            "OPENAI_API_KEY",
            "LLM_API_KEY",
            "ai_memory_auth_token",
            "AI_MEMORY_LLM_HEADERS",
            "ROUTER_APIKEY",
            "PROXY_PASSWD",
        ] {
            assert!(is_credential_env_name(name), "{name}");
        }
        for name in [
            "AI_MEMORY_LLM_PROVIDER",
            "AI_MEMORY_EVAL_SKIP_WIKI_CHECKPOINTS",
            "MONKEY_MODE",
        ] {
            assert!(!is_credential_env_name(name), "{name}");
        }
    }

    #[test]
    fn last_reranker_override_controls_model_staging_and_report() {
        let parse = |llm, local, env: &[&str]| {
            Knobs::parse_with_local_reranker(
                "candidate",
                "none",
                llm,
                local,
                &env.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                &[],
                IngestMode::Hooks,
                DatePrefix::Turn,
            )
            .unwrap()
        };
        let off = parse(
            true,
            false,
            &["AI_MEMORY_RERANKER=local", "ai_memory_reranker="],
        );
        assert!(!off.local_reranker && !off.reranker);
        assert_eq!(off.launch_config().models_root, None);
        assert_eq!(off.env[1].0, "AI_MEMORY_RERANKER");
        assert!(off.summary.starts_with("embeddings=none reranker=off "));

        let remote = parse(false, true, &["AI_MEMORY_RERANKER=decisions-choice"]);
        assert!(!remote.local_reranker);
        assert_eq!(remote.launch_config().models_root, None);
        assert!(remote.summary.starts_with("embeddings=none reranker=on "));

        let local = parse(true, false, &["AI_MEMORY_RERANKER= HS-RERANK-1 "]);
        assert!(local.local_reranker && !local.reranker);
        assert!(local.launch_config().models_root.is_some());
        assert!(local.summary.starts_with("embeddings=none reranker=local "));
    }

    #[test]
    fn local_reranker_knobs_seed_models_and_reject_conflicting_flags() {
        let flag = Knobs::parse_with_local_reranker(
            "candidate",
            "none",
            false,
            true,
            &[],
            &[],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        assert!(flag.local_reranker);
        assert_eq!(flag.summary, "embeddings=none reranker=local");
        assert_eq!(
            flag.launch_config().models_root,
            Some(std::path::Path::new("evals/models"))
        );

        let via_env = Knobs::parse(
            "candidate",
            "none",
            false,
            &["AI_MEMORY_RERANKER=local".into()],
            &[],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        assert!(via_env.local_reranker);
        assert_eq!(
            via_env.launch_config().models_root,
            Some(std::path::Path::new("evals/models"))
        );

        assert!(
            Knobs::parse_with_local_reranker(
                "candidate",
                "none",
                true,
                true,
                &[],
                &[],
                IngestMode::Hooks,
                DatePrefix::Turn,
            )
            .is_err()
        );
    }

    #[test]
    fn required_local_models_respects_embedding_model_overrides_and_reachability() {
        let base_default = Knobs::parse(
            "baseline",
            "local",
            false,
            &[],
            &[],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        let cand_bge = Knobs::parse(
            "candidate",
            "local",
            false,
            &["AI_MEMORY_EMBEDDING_MODEL=bge-small-en-v1.5".into()],
            &[],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        let ab_specs = required_local_models(&base_default, Some(&cand_bge), false).unwrap();
        assert_eq!(
            ab_specs.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec!["all-MiniLM-L6-v2", "BAAI/bge-small-en-v1.5"]
        );

        let single_bge = Knobs::parse(
            "baseline",
            "local",
            false,
            &["AI_MEMORY_EMBEDDING_MODEL=BAAI/bge-small-en-v1.5".into()],
            &[],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        let bge_only = required_local_models(&single_bge, None, false).unwrap();
        assert_eq!(
            bge_only.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec!["BAAI/bge-small-en-v1.5"]
        );
        let bge_with_reachability = required_local_models(&single_bge, None, true).unwrap();
        assert_eq!(
            bge_with_reachability
                .iter()
                .map(|s| s.id)
                .collect::<Vec<_>>(),
            vec!["BAAI/bge-small-en-v1.5", "all-MiniLM-L6-v2"]
        );

        let mut remote_override = Knobs::parse(
            "candidate",
            "local",
            false,
            &[
                "AI_MEMORY_EMBEDDING_PROVIDER=openai".into(),
                "AI_MEMORY_EMBEDDING_MODEL=text-embedding-3-small".into(),
            ],
            &[],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        remote_override.configure_embedding_cache(Some(std::path::Path::new("/cache")));
        assert_eq!(remote_override.mode, "external-embeddings");
        assert_eq!(remote_override.launch_config().models_root, None);
        assert_eq!(remote_override.launch_config().embedding_cache, None);
        assert!(
            required_local_models(&remote_override, None, false)
                .unwrap()
                .is_empty()
        );

        let invalid = Knobs::parse(
            "candidate",
            "local",
            false,
            &["AI_MEMORY_EMBEDDING_MODEL=not-a-local-model".into()],
            &[],
            IngestMode::Hooks,
            DatePrefix::Turn,
        )
        .unwrap();
        let err = required_local_models(&base_default, Some(&invalid), false)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("candidate: invalid AI_MEMORY_EMBEDDING_MODEL"),
            "{err}"
        );
    }
}
