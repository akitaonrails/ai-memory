//! Local in-process cross-encoder reranker (`reranker = "local"`).
//!
//! Runs the MIT-licensed [`hindsight-ai/hs-rerank-1`] 114M multilingual
//! ModernBERT cross-encoder (98M vocabulary embedding table + 15M 8-layer
//! transformer, `en/es/fr/de/pt/ja/ko/zh`) on CPU via safe `candle` without an
//! external server, ONNX runtime, or API key.
//!
//! Model files (`model.safetensors`, `tokenizer.json`, `config.json`) live
//! under `<data_dir>/models/hs-rerank-1/` and are verified against pinned
//! SHA-256 digests in memory before parsing JSON, loading the tokenizer, or
//! reading safetensors weights.
//!
//! Note on `candle-transformers` 0.11: `ModernBertForSequenceClassification`
//! applies `softmax` across the final logit axis, which collapses a 1-logit
//! regression output `[x]` (`id2label.len() == 1`) to `1.0` for every
//! candidate. [`LocalReranker`] loads the public `ModernBert` backbone directly
//! and runs the `head.dense -> gelu -> head.norm -> classifier -> sigmoid`
//! regression head in safe `candle_nn`, matching `CrossEncoder` relevance
//! probabilities in `[0, 1]`.
//!
//! [`hindsight-ai/hs-rerank-1`]: https://huggingface.co/hindsight-ai/hs-rerank-1

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use candle_core::{DType, Device, IndexOp, Tensor};
use candle_nn::{
    LayerNorm, Linear, Module, VarBuilder, layer_norm, layer_norm_no_bias, linear, linear_no_bias,
};
use candle_transformers::models::modernbert::{
    ClassifierPooling, Config as ModernBertConfig, ModernBert,
};
use rayon::prelude::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokenizers::Tokenizer;
use tokio::sync::{Semaphore, oneshot};

use crate::embedding_capacity::local_capacity;
use crate::error::{LlmError, LlmResult};
use crate::health::ProviderHealth;
use crate::reranker::{
    QUERY_BUDGET_BYTES, RerankCandidate, RerankScore, Reranker, SNIPPET_BUDGET_BYTES,
    TITLE_BUDGET_BYTES, truncate_prompt_value,
};

/// Canonical model identifier reported by [`LocalReranker::model`].
pub const LOCAL_RERANK_MODEL: &str = "hindsight-ai/hs-rerank-1";

/// Subdirectory under `<data_dir>/models/` holding the pinned files.
pub const LOCAL_RERANK_DIR: &str = "hs-rerank-1";

/// Immutable Hugging Face revision commit for [`LOCAL_RERANK_MODEL`].
pub const LOCAL_RERANK_REVISION: &str = "6bc7caf42bfcd5873ed76309cd0785cb1f550f51";

/// Base URL used by [`fetch_local_rerank_model`] to download missing files.
pub const LOCAL_RERANK_BASE_URL: &str = "https://huggingface.co/hindsight-ai/hs-rerank-1/resolve/6bc7caf42bfcd5873ed76309cd0785cb1f550f51";

/// Approximate total download size in megabytes (`model.safetensors` 227.6 MB
/// FP16 + `tokenizer.json` 34.4 MB + `config.json` 1.7 KB).
pub const LOCAL_RERANK_APPROX_DOWNLOAD_MB: u32 = 250;

/// Token ceiling per `(query, document)` pair. `hs-rerank-1` supports up to
/// 8,192 tokens; 1,024 comfortably covers `QUERY_BUDGET_BYTES` (1,000 B) +
/// `TITLE_BUDGET_BYTES` (200 B) + `SNIPPET_BUDGET_BYTES` (600 B) while keeping
/// CPU inference fast and RoPE tables compact.
const MAX_RERANK_TOKENS: usize = 1024;

/// Maximum per-file download size accepted by [`fetch_local_rerank_model_for`]
/// (`300 MiB`), preventing an oversized upstream response from exhausting RAM.
const MAX_MODEL_FILE_BYTES: usize = 300 * 1024 * 1024;

/// Pinned `(filename, sha256_hex)` digests for [`LOCAL_RERANK_MODEL`] at
/// [`LOCAL_RERANK_REVISION`].
pub const HS_RERANK_1_FILES: [(&str, &str); 3] = [
    (
        "model.safetensors",
        "4a3b0d9a505dd9fe810bfa411e23a45c33d6c6d5801e1b680f390edea7db2782",
    ),
    (
        "tokenizer.json",
        "609d8f4c067cd3950f88594c5a802616cea245823836ef5848ee4fc40aab5b6f",
    ),
    (
        "config.json",
        "e251098b9dd6498b2086bb1c21934a755cb41459001b80ffc19b9a6d9c030747",
    ),
];

/// Static specification for a pinned in-process cross-encoder reranker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalRerankSpec {
    /// Canonical model identity reported by [`Reranker::model`].
    pub id: &'static str,
    /// Subdirectory name under `<data_dir>/models/`.
    pub dir_name: &'static str,
    /// Base URL for fetching the pinned model files.
    pub base_url: &'static str,
    /// Pinned `(filename, sha256_hex)` pairs required to load the model.
    pub files: [(&'static str, &'static str); 3],
    /// Approximate total download size in megabytes (for startup logs).
    pub approx_download_mb: u32,
}

/// Pinned specification for [`LOCAL_RERANK_MODEL`] (`hindsight-ai/hs-rerank-1`).
pub const DEFAULT_LOCAL_RERANK_MODEL: &LocalRerankSpec = &LocalRerankSpec {
    id: LOCAL_RERANK_MODEL,
    dir_name: LOCAL_RERANK_DIR,
    base_url: LOCAL_RERANK_BASE_URL,
    files: HS_RERANK_1_FILES,
    approx_download_mb: LOCAL_RERANK_APPROX_DOWNLOAD_MB,
};

/// Directory `spec` lives in under `<data_dir>/models/`.
#[must_use]
pub fn local_rerank_model_dir_for(models_root: &Path, spec: &LocalRerankSpec) -> PathBuf {
    models_root.join(spec.dir_name)
}

/// Directory the default (`hs-rerank-1`) reranker lives in under `<data_dir>/models/`.
#[must_use]
pub fn local_rerank_model_dir(models_root: &Path) -> PathBuf {
    local_rerank_model_dir_for(models_root, DEFAULT_LOCAL_RERANK_MODEL)
}

/// Whether every required file for `spec` exists on disk (SHA-256 digests are
/// verified unconditionally at load time).
#[must_use]
pub fn local_rerank_model_present_for(models_root: &Path, spec: &LocalRerankSpec) -> bool {
    let dir = local_rerank_model_dir_for(models_root, spec);
    spec.files.iter().all(|(name, _)| dir.join(name).exists())
}

/// Whether every required file for [`DEFAULT_LOCAL_RERANK_MODEL`] exists on disk.
#[must_use]
pub fn local_rerank_model_present(models_root: &Path) -> bool {
    local_rerank_model_present_for(models_root, DEFAULT_LOCAL_RERANK_MODEL)
}

/// Download missing or checksum-mismatched files for `spec` with atomic `.part`
/// staging and SHA-256 verification before installation.
///
/// # Errors
/// Returns an error on network failure, oversized payloads, checksum mismatch,
/// or filesystem errors.
pub async fn fetch_local_rerank_model_for(
    models_root: &Path,
    spec: &LocalRerankSpec,
) -> LlmResult<()> {
    let dir = local_rerank_model_dir_for(models_root, spec);
    std::fs::create_dir_all(&dir).map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
    let client = crate::local::model_download_client()?;
    for (name, pinned) in spec.files {
        let dest = dir.join(name);
        if let Ok(existing) = std::fs::read(&dest)
            && hex(&Sha256::digest(&existing)) == pinned
        {
            continue;
        }
        tracing::info!(
            model = spec.id,
            file = name,
            "fetching local reranker model file"
        );
        let mut response = client
            .get(format!("{}/{name}", spec.base_url))
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len().saturating_add(chunk.len()) > MAX_MODEL_FILE_BYTES {
                return Err(LlmError::UnexpectedShape(format!(
                    "downloaded {name} exceeds {MAX_MODEL_FILE_BYTES} byte safety ceiling"
                )));
            }
            bytes.extend_from_slice(&chunk);
        }
        let digest = hex(&Sha256::digest(&bytes));
        if digest != pinned {
            return Err(LlmError::UnexpectedShape(format!(
                "downloaded {name} sha256 {digest} does not match pin {pinned}; \
                 refusing to install an unverified reranker model"
            )));
        }
        let tmp = dest.with_extension("part");
        std::fs::write(&tmp, &bytes).map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
        std::fs::rename(&tmp, &dest).map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
    }
    Ok(())
}

/// Download missing or checksum-mismatched files for [`DEFAULT_LOCAL_RERANK_MODEL`].
///
/// # Errors
/// See [`fetch_local_rerank_model_for`].
pub async fn fetch_local_rerank_model(models_root: &Path) -> LlmResult<()> {
    fetch_local_rerank_model_for(models_root, DEFAULT_LOCAL_RERANK_MODEL).await
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone, Copy)]
enum HeadActivation {
    GeluPytorchTanh,
    GeluErf,
}

#[derive(Debug, Deserialize)]
struct ExtraClassifierFields {
    #[serde(default = "default_classifier_activation")]
    classifier_activation: String,
    #[serde(default)]
    classifier_pooling: ClassifierPooling,
}

fn default_classifier_activation() -> String {
    "gelu_pytorch_tanh".to_owned()
}

struct Inner {
    model_id: &'static str,
    backbone: ModernBert,
    head_dense: Linear,
    head_activation: HeadActivation,
    head_norm: LayerNorm,
    classifier: Linear,
    pooling: ClassifierPooling,
    tokenizer: Tokenizer,
    device: Device,
    worker_threads: usize,
    pool: rayon::ThreadPool,
}

/// In-process ModernBERT cross-encoder reranker (`hindsight-ai/hs-rerank-1`).
///
/// Cheap to clone; shares weights behind an `Arc` and bounds concurrent CPU
/// inference on `spawn_blocking` via a `local_capacity`-sized [`Semaphore`].
#[derive(Clone)]
pub struct LocalReranker {
    inner: Arc<Inner>,
    gate: Arc<Semaphore>,
    health: Option<ProviderHealth>,
}

impl LocalReranker {
    /// Load [`DEFAULT_LOCAL_RERANK_MODEL`] (`hindsight-ai/hs-rerank-1`) from
    /// `<models_root>/hs-rerank-1/`, verifying all three files against their
    /// pinned SHA-256 digests in memory before parsing or loading tensors.
    ///
    /// # Errors
    /// Returns [`LlmError::NotConfigured`] when files are missing or fail
    /// SHA-256 verification, and [`LlmError::UnexpectedShape`] if config,
    /// tokenizer, or safetensors construction fails.
    pub fn load(models_root: &Path) -> LlmResult<Self> {
        Self::load_with_spec(models_root, DEFAULT_LOCAL_RERANK_MODEL)
    }

    /// Load a pinned [`LocalRerankSpec`] from `<models_root>/<spec.dir_name>/`,
    /// verifying every file's SHA-256 digest before parsing or loading weights.
    ///
    /// # Errors
    /// Missing files, SHA-256 mismatches, and model-construction errors.
    pub fn load_with_spec(models_root: &Path, spec: &LocalRerankSpec) -> LlmResult<Self> {
        let dir = local_rerank_model_dir_for(models_root, spec);
        let mut verified: [Option<Vec<u8>>; 3] = [None, None, None];
        for (slot, (name, pinned)) in verified.iter_mut().zip(spec.files) {
            let path = dir.join(name);
            let bytes = std::fs::read(&path).map_err(|_| {
                LlmError::NotConfigured(format!(
                    "local reranker model file missing: {}. Start the server once \
                     with network access to fetch it, or download \
                     {}/{name} manually into {}",
                    path.display(),
                    spec.base_url,
                    dir.display(),
                ))
            })?;
            let digest = hex(&Sha256::digest(&bytes));
            if digest != pinned {
                return Err(LlmError::NotConfigured(format!(
                    "local reranker model file {} sha256 {digest} does not match \
                     the pinned {pinned}; delete it and re-fetch",
                    path.display(),
                )));
            }
            *slot = Some(bytes);
        }
        let [
            Some(safetensors_bytes),
            Some(tokenizer_bytes),
            Some(config_bytes),
        ] = verified
        else {
            return Err(LlmError::UnexpectedShape(
                "incomplete verified reranker file set".into(),
            ));
        };
        Self::from_verified_bytes(spec.id, &config_bytes, &tokenizer_bytes, safetensors_bytes)
    }

    #[cfg(test)]
    pub(crate) fn load_unverified(model_dir: &Path) -> LlmResult<Self> {
        let config_bytes = std::fs::read(model_dir.join("config.json"))
            .map_err(|e| LlmError::UnexpectedShape(format!("reading config.json: {e}")))?;
        let tokenizer_bytes = std::fs::read(model_dir.join("tokenizer.json"))
            .map_err(|e| LlmError::UnexpectedShape(format!("reading tokenizer.json: {e}")))?;
        let safetensors_bytes = std::fs::read(model_dir.join("model.safetensors"))
            .map_err(|e| LlmError::UnexpectedShape(format!("reading model.safetensors: {e}")))?;
        Self::from_verified_bytes(
            LOCAL_RERANK_MODEL,
            &config_bytes,
            &tokenizer_bytes,
            safetensors_bytes,
        )
    }

    fn from_verified_bytes(
        model_id: &'static str,
        config_bytes: &[u8],
        tokenizer_bytes: &[u8],
        safetensors_bytes: Vec<u8>,
    ) -> LlmResult<Self> {
        let mut config: ModernBertConfig = serde_json::from_slice(config_bytes)
            .map_err(|e| LlmError::UnexpectedShape(format!("parsing reranker config: {e}")))?;
        let extra: ExtraClassifierFields = serde_json::from_slice(config_bytes)
            .map_err(|e| LlmError::UnexpectedShape(format!("parsing reranker head config: {e}")))?;
        let max_tokens = config.max_position_embeddings.clamp(1, MAX_RERANK_TOKENS);
        config.max_position_embeddings = max_tokens;

        let head_activation = match extra.classifier_activation.as_str() {
            "gelu_erf" => HeadActivation::GeluErf,
            "gelu" | "gelu_new" | "gelu_pytorch_tanh" => HeadActivation::GeluPytorchTanh,
            other => {
                return Err(LlmError::UnexpectedShape(format!(
                    "unsupported ModernBERT classifier_activation: {other}"
                )));
            }
        };

        let mut tokenizer = Tokenizer::from_bytes(tokenizer_bytes)
            .map_err(|e| LlmError::UnexpectedShape(format!("loading reranker tokenizer: {e}")))?;
        // Score each (query, doc) pair unpadded so sliding-window attention
        // rows never see all-pad neighborhoods.
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(Some(tokenizers::TruncationParams {
                max_length: max_tokens,
                ..Default::default()
            }))
            .map_err(|e| LlmError::UnexpectedShape(format!("configuring truncation: {e}")))?;

        let device = Device::Cpu;
        // Safe buffered loader: upcasts FP16 safetensors weights to F32 on CPU
        // without mmap (`unsafe_code = "forbid"`).
        let vb = VarBuilder::from_buffered_safetensors(safetensors_bytes, DType::F32, &device)
            .map_err(|e| LlmError::UnexpectedShape(format!("loading reranker weights: {e}")))?;
        let backbone = ModernBert::load(vb.clone(), &config)
            .map_err(|e| LlmError::UnexpectedShape(format!("building ModernBERT backbone: {e}")))?;

        let h = config.hidden_size;
        let eps = config.layer_norm_eps;
        let head_dense = if vb.contains_tensor("head.dense.bias") {
            linear(h, h, vb.pp("head.dense"))
        } else {
            linear_no_bias(h, h, vb.pp("head.dense"))
        }
        .map_err(|e| LlmError::UnexpectedShape(format!("loading head.dense: {e}")))?;
        let head_norm = if vb.contains_tensor("head.norm.bias") {
            layer_norm(h, eps, vb.pp("head.norm"))
        } else {
            layer_norm_no_bias(h, eps, vb.pp("head.norm"))
        }
        .map_err(|e| LlmError::UnexpectedShape(format!("loading head.norm: {e}")))?;
        let classifier = if vb.contains_tensor("classifier.bias") {
            linear(h, 1, vb.pp("classifier"))
        } else {
            linear_no_bias(h, 1, vb.pp("classifier"))
        }
        .map_err(|e| LlmError::UnexpectedShape(format!("loading classifier: {e}")))?;

        let cores = std::thread::available_parallelism()
            .map(|c| c.get())
            .unwrap_or(4);
        let worker_threads = (cores / 2).clamp(1, 4);
        // Candle splits each matmul over the rayon pool it runs in. On the
        // global pool, sized to every core, the workers of one search
        // contend for all of them (#3386).
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(cores.clamp(1, 4))
            .thread_name(|i| format!("ai-memory-rerank-{i}"))
            .build()
            .map_err(|e| LlmError::UnexpectedShape(format!("building rerank thread pool: {e}")))?;
        let gate_permits = (local_capacity(cores) / 2).max(2);
        Ok(Self {
            inner: Arc::new(Inner {
                model_id,
                backbone,
                head_dense,
                head_activation,
                head_norm,
                classifier,
                pooling: extra.classifier_pooling,
                tokenizer,
                device,
                worker_threads,
                pool,
            }),
            gate: Arc::new(Semaphore::new(gate_permits)),
            health: None,
        })
    }

    /// Record local rerank calls in the server's `rerank` workload telemetry.
    #[must_use]
    pub fn with_health(mut self, health: ProviderHealth) -> Self {
        self.health = Some(health);
        self
    }

    fn format_document(candidate: &RerankCandidate) -> String {
        let title = truncate_prompt_value(&candidate.title, TITLE_BUDGET_BYTES);
        let snippet = truncate_prompt_value(&candidate.snippet, SNIPPET_BUDGET_BYTES);
        if title.trim().is_empty() {
            snippet
        } else if snippet.trim().is_empty() {
            title
        } else {
            format!("{title}\n{snippet}")
        }
    }

    fn score_pair_blocking(inner: &Inner, query: &str, doc: &str) -> LlmResult<f32> {
        let encoding = inner
            .tokenizer
            .encode((query, doc), true)
            .map_err(|e| LlmError::UnexpectedShape(format!("tokenizing rerank pair: {e}")))?;
        let ids = encoding.get_ids();
        if ids.is_empty() {
            return Err(LlmError::UnexpectedShape(
                "empty tokenization for rerank pair".into(),
            ));
        }
        let mask_vals = encoding.get_attention_mask();
        let input_ids = Tensor::new(ids, &inner.device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
        let attention_mask = Tensor::new(mask_vals, &inner.device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;

        let output = inner
            .backbone
            .forward(&input_ids, &attention_mask)
            .map_err(|e| LlmError::UnexpectedShape(format!("ModernBERT forward: {e}")))?;

        let pooled = match inner.pooling {
            ClassifierPooling::CLS => output
                .i((.., 0, ..))
                .and_then(|t| t.contiguous())
                .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?,
            ClassifierPooling::MEAN => {
                let mask_f = attention_mask
                    .to_dtype(DType::F32)
                    .and_then(|m| m.unsqueeze(2))
                    .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
                let masked = output
                    .broadcast_mul(&mask_f)
                    .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
                let denom = mask_vals.iter().map(|&m| m as f64).sum::<f64>().max(1.0);
                masked
                    .sum(1)
                    .and_then(|t| t / denom)
                    .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?
            }
        };

        let hidden = inner
            .head_dense
            .forward(&pooled)
            .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
        let hidden = match inner.head_activation {
            HeadActivation::GeluPytorchTanh => hidden.gelu(),
            HeadActivation::GeluErf => hidden.gelu_erf(),
        }
        .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
        let hidden = inner
            .head_norm
            .forward(&hidden)
            .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
        let logit = inner
            .classifier
            .forward(&hidden)
            .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;
        let score = candle_nn::ops::sigmoid(&logit)
            .and_then(|t| t.squeeze(0))
            .and_then(|t| t.squeeze(0))
            .and_then(|t| t.to_scalar::<f32>())
            .map_err(|e| LlmError::UnexpectedShape(e.to_string()))?;

        if !score.is_finite() {
            return Err(LlmError::UnexpectedShape(
                "local reranker produced a non-finite score".into(),
            ));
        }
        Ok(score.clamp(0.0, 1.0))
    }
}

const RERANK_CANCELLED: &str = "local rerank cancelled before completion";

fn score_chunk(
    pairs: &[(String, String)],
    request: &oneshot::Sender<()>,
    mut score: impl FnMut(&str) -> LlmResult<f32>,
) -> LlmResult<Vec<RerankScore>> {
    let mut scores = Vec::with_capacity(pairs.len());
    for (id, doc) in pairs {
        if request.is_closed() {
            return Err(LlmError::UnexpectedShape(RERANK_CANCELLED.into()));
        }
        let relevance = score(doc)?;
        scores.push(RerankScore {
            id: id.clone(),
            relevance,
        });
    }
    Ok(scores)
}

struct LocalRerankRecording<'a> {
    health: Option<&'a ProviderHealth>,
    started: Instant,
    estimated_input_tokens: u64,
    finished: bool,
}

impl Drop for LocalRerankRecording<'_> {
    fn drop(&mut self) {
        if !self.finished
            && let Some(health) = self.health
        {
            let cancelled: LlmResult<()> = Err(LlmError::UnexpectedShape(RERANK_CANCELLED.into()));
            health.record_rerank_result(
                self.started.elapsed(),
                self.estimated_input_tokens,
                &cancelled,
                None,
            );
        }
    }
}

#[async_trait]
impl Reranker for LocalReranker {
    fn name(&self) -> &'static str {
        "local"
    }

    fn model(&self) -> &str {
        self.inner.model_id
    }

    async fn rerank(
        &self,
        query: &str,
        candidates: &[RerankCandidate],
    ) -> LlmResult<Vec<RerankScore>> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let truncated_query = truncate_prompt_value(query, QUERY_BUDGET_BYTES);
        let pairs: Vec<(String, String)> = candidates
            .iter()
            .map(|c| (c.id.clone(), Self::format_document(c)))
            .collect();
        let total_bytes: usize = pairs
            .iter()
            .map(|(_, doc)| truncated_query.len().saturating_add(doc.len()))
            .sum();
        let estimated_input_tokens = u64::try_from(total_bytes).unwrap_or(u64::MAX).div_ceil(4);

        let mut recording = LocalRerankRecording {
            health: self.health.as_ref(),
            started: Instant::now(),
            estimated_input_tokens,
            finished: false,
        };

        let result = async {
            let permit = self
                .gate
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| LlmError::UnexpectedShape("local reranker gate closed".into()))?;
            let inner = Arc::clone(&self.inner);
            // The receiver closes when a timed-out or abandoned request is
            // dropped. Running forward passes keep their permit until they finish.
            let (request, _request_lifetime) = oneshot::channel::<()>();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let workers = inner.worker_threads.min(pairs.len()).max(1);
                let score = |doc: &str| Self::score_pair_blocking(&inner, &truncated_query, doc);
                inner.pool.install(|| {
                    if workers == 1 {
                        return score_chunk(&pairs, &request, score);
                    }
                    let chunk_size = pairs.len().div_ceil(workers);
                    let chunks = pairs
                        .par_chunks(chunk_size)
                        .map(|chunk| score_chunk(chunk, &request, score))
                        .collect::<LlmResult<Vec<_>>>()?;
                    Ok(chunks.into_iter().flatten().collect())
                })
            })
            .await
            .map_err(|e| LlmError::UnexpectedShape(format!("local reranker task: {e}")))?
        }
        .await;

        if let Some(health) = recording.health {
            health.record_rerank_result(
                recording.started.elapsed(),
                recording.estimated_input_tokens,
                &result,
                None,
            );
        }
        recording.finished = true;
        result
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::reranker::{RERANK_TIMEOUT, RerankStage};

    #[test]
    fn scoring_stops_between_candidates_when_the_request_is_dropped() {
        let pairs = [
            ("one".into(), "first".into()),
            ("two".into(), "second".into()),
        ];
        let (request, receiver) = oneshot::channel();
        let mut receiver = Some(receiver);
        let mut scored = Vec::new();

        let result = score_chunk(&pairs, &request, |doc| {
            scored.push(doc.to_owned());
            drop(receiver.take());
            Ok(0.5)
        });

        assert!(
            matches!(result, Err(LlmError::UnexpectedShape(message)) if message == RERANK_CANCELLED)
        );
        assert_eq!(scored, ["first"]);
    }

    /// Write a tiny 2-layer ModernBERT cross-encoder (`hidden_size = 4`,
    /// layer 0 global attention without `attn_norm`, layer 1 sliding local
    /// attention with `attn_norm`, 1-logit `classifier` with bias) to `dir`,
    /// returning the SHA-256 hex digest of `(safetensors, tokenizer, config)`.
    fn write_tiny_modernbert_files(dir: &Path) -> (String, String, String) {
        std::fs::create_dir_all(dir).unwrap();
        let config_json = serde_json::json!({
            "architectures": ["ModernBertForSequenceClassification"],
            "classifier_activation": "gelu_pytorch_tanh",
            "classifier_bias": false,
            "classifier_pooling": "cls",
            "global_attn_every_n_layers": 2,
            "global_rope_theta": 160000.0,
            "hidden_size": 4,
            "id2label": { "0": "LABEL_0" },
            "intermediate_size": 8,
            "label2id": { "LABEL_0": 0 },
            "layer_norm_eps": 1e-5,
            "local_attention": 8,
            "local_rope_theta": 160000.0,
            "max_position_embeddings": 64,
            "num_attention_heads": 2,
            "num_hidden_layers": 2,
            "pad_token_id": 0,
            "vocab_size": 8
        });
        let config_bytes = serde_json::to_vec(&config_json).unwrap();
        std::fs::write(dir.join("config.json"), &config_bytes).unwrap();

        let tokenizer_json = serde_json::json!({
            "version": "1.0",
            "truncation": null,
            "padding": null,
            "added_tokens": [
                { "id": 0, "content": "<pad>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true },
                { "id": 1, "content": "<eos>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true },
                { "id": 2, "content": "<bos>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true },
                { "id": 3, "content": "<unk>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true }
            ],
            "normalizer": null,
            "pre_tokenizer": { "type": "Whitespace" },
            "post_processor": {
                "type": "TemplateProcessing",
                "single": [
                    { "SpecialToken": { "id": "<bos>", "type_id": 0 } },
                    { "Sequence": { "id": "A", "type_id": 0 } },
                    { "SpecialToken": { "id": "<eos>", "type_id": 0 } }
                ],
                "pair": [
                    { "SpecialToken": { "id": "<bos>", "type_id": 0 } },
                    { "Sequence": { "id": "A", "type_id": 0 } },
                    { "SpecialToken": { "id": "<eos>", "type_id": 0 } },
                    { "Sequence": { "id": "B", "type_id": 0 } },
                    { "SpecialToken": { "id": "<eos>", "type_id": 0 } }
                ],
                "special_tokens": {
                    "<bos>": { "id": "<bos>", "ids": [2], "tokens": ["<bos>"] },
                    "<eos>": { "id": "<eos>", "ids": [1], "tokens": ["<eos>"] }
                }
            },
            "decoder": null,
            "model": {
                "type": "WordLevel",
                "vocab": {
                    "<pad>": 0,
                    "<eos>": 1,
                    "<bos>": 2,
                    "<unk>": 3,
                    "budget": 4,
                    "tooltips": 5,
                    "running": 6,
                    "sunday": 7
                },
                "unk_token": "<unk>"
            }
        });
        let tokenizer_bytes = serde_json::to_vec(&tokenizer_json).unwrap();
        std::fs::write(dir.join("tokenizer.json"), &tokenizer_bytes).unwrap();

        let dev = Device::Cpu;
        // Distinct token vectors so `<bos>` pooling after attention distinguishes
        // `budget tooltips` (positive) from `running sunday` (negative).
        let tok_emb = Tensor::from_slice(
            &[
                0.0_f32, 0.0, 0.0, 0.0, // <pad>
                0.1, 0.1, 0.0, 0.0, // <eos>
                0.5, 0.0, 0.0, 0.0, // <bos>
                0.0, 0.0, 0.1, 0.1, // <unk>
                2.0, 1.5, -1.0, -1.0, // budget
                2.5, 2.0, -1.5, -1.0, // tooltips
                -2.0, -1.5, 2.0, 1.5, // running
                -2.5, -2.0, 2.5, 2.0, // sunday
            ],
            (8, 4),
            &dev,
        )
        .unwrap();
        let ones4 = Tensor::ones(4, DType::F32, &dev).unwrap();
        let eye4 = Tensor::eye(4, DType::F32, &dev).unwrap();
        // Wqkv shape (12, 4): stack three identity matrices so Q = K = V = X.
        let wqkv = Tensor::cat(&[&eye4, &eye4, &eye4], 0).unwrap();
        // Wi shape (16, 4), Wo shape (4, 8): small residual MLP so CLS retains
        // the attention-mixed signal cleanly.
        let wi = (Tensor::ones((16, 4), DType::F32, &dev).unwrap() * 0.05).unwrap();
        let wo = (Tensor::ones((4, 8), DType::F32, &dev).unwrap() * 0.05).unwrap();
        let classifier_w = Tensor::from_slice(&[2.5_f32, 2.0, -2.5, -2.0], (1, 4), &dev).unwrap();
        let classifier_b = Tensor::from_slice(&[-0.25_f32], 1, &dev).unwrap();

        let tensors = HashMap::from([
            ("model.embeddings.tok_embeddings.weight".to_owned(), tok_emb),
            ("model.embeddings.norm.weight".to_owned(), ones4.clone()),
            // Layer 0: global attention, no attn_norm (matches hs-rerank-1).
            ("model.layers.0.attn.Wqkv.weight".to_owned(), wqkv.clone()),
            ("model.layers.0.attn.Wo.weight".to_owned(), eye4.clone()),
            ("model.layers.0.mlp_norm.weight".to_owned(), ones4.clone()),
            ("model.layers.0.mlp.Wi.weight".to_owned(), wi.clone()),
            ("model.layers.0.mlp.Wo.weight".to_owned(), wo.clone()),
            // Layer 1: sliding local attention, with attn_norm.
            ("model.layers.1.attn_norm.weight".to_owned(), ones4.clone()),
            ("model.layers.1.attn.Wqkv.weight".to_owned(), wqkv),
            ("model.layers.1.attn.Wo.weight".to_owned(), eye4.clone()),
            ("model.layers.1.mlp_norm.weight".to_owned(), ones4.clone()),
            ("model.layers.1.mlp.Wi.weight".to_owned(), wi),
            ("model.layers.1.mlp.Wo.weight".to_owned(), wo),
            ("model.final_norm.weight".to_owned(), ones4.clone()),
            ("head.dense.weight".to_owned(), eye4),
            ("head.norm.weight".to_owned(), ones4),
            ("classifier.weight".to_owned(), classifier_w),
            ("classifier.bias".to_owned(), classifier_b),
        ]);
        let st_path = dir.join("model.safetensors");
        candle_core::safetensors::save(&tensors, &st_path).unwrap();
        let st_bytes = std::fs::read(&st_path).unwrap();

        (
            hex(&Sha256::digest(&st_bytes)),
            hex(&Sha256::digest(&tokenizer_bytes)),
            hex(&Sha256::digest(&config_bytes)),
        )
    }

    #[test]
    fn presence_probe_and_pinned_load_refuse_missing_or_tampered_files() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!local_rerank_model_present(tmp.path()));

        let missing = match LocalReranker::load(tmp.path()) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("missing files must fail closed"),
        };
        assert!(missing.contains("model.safetensors"), "{missing}");
        assert!(missing.contains(LOCAL_RERANK_BASE_URL), "{missing}");

        let dir = local_rerank_model_dir(tmp.path());
        let (st_sha, tok_sha, cfg_sha) = write_tiny_modernbert_files(&dir);
        assert!(local_rerank_model_present(tmp.path()));

        // Against the production HS_RERANK_1_FILES pins, synthetic files are refused.
        let tampered_default = match LocalReranker::load(tmp.path()) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("unpinned weights must be refused by LocalReranker::load"),
        };
        assert!(
            tampered_default.contains("does not match"),
            "{tampered_default}"
        );

        // Control: exact matching SHA-256 pins load cleanly, and tampering with
        // any single file (safetensors, tokenizer, or config) fails closed.
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        let valid_spec = LocalRerankSpec {
            id: "test/tiny-rerank",
            dir_name: LOCAL_RERANK_DIR,
            base_url: "https://example.invalid/tiny",
            files: [
                ("model.safetensors", leak(st_sha)),
                ("tokenizer.json", leak(tok_sha)),
                ("config.json", leak(cfg_sha)),
            ],
            approx_download_mb: 1,
        };
        let loaded = LocalReranker::load_with_spec(tmp.path(), &valid_spec)
            .expect("matching SHA-256 pins must load");
        assert_eq!(loaded.name(), "local");
        assert_eq!(loaded.model(), "test/tiny-rerank");

        for target_file in ["model.safetensors", "tokenizer.json", "config.json"] {
            let path = dir.join(target_file);
            let original = std::fs::read(&path).unwrap();
            let mut corrupted = original.clone();
            corrupted[0] ^= 0x01;
            std::fs::write(&path, &corrupted).unwrap();
            let err = match LocalReranker::load_with_spec(tmp.path(), &valid_spec) {
                Err(e) => e.to_string(),
                Ok(_) => panic!("tampered {target_file} must be refused"),
            };
            assert!(err.contains(target_file), "{err}");
            assert!(err.contains("does not match"), "{err}");
            std::fs::write(&path, &original).unwrap();
        }
    }

    #[tokio::test]
    async fn scores_from_the_rerank_pool_stay_with_their_candidates() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = local_rerank_model_dir(tmp.path());
        write_tiny_modernbert_files(&dir);
        let reranker = LocalReranker::load_unverified(&dir).unwrap();
        assert!((1..=4).contains(&reranker.inner.pool.current_num_threads()));

        let candidates: Vec<RerankCandidate> = (0..9)
            .map(|i| RerankCandidate {
                id: format!("page-{i}.md"),
                title: if i % 3 == 0 {
                    "Budget".into()
                } else {
                    "Sunday".into()
                },
                snippet: "budget tooltips running sunday"
                    .split(' ')
                    .cycle()
                    .skip(i)
                    .take(i % 4 + 1)
                    .collect::<Vec<_>>()
                    .join(" "),
            })
            .collect();
        let scores = reranker.rerank("budget", &candidates).await.unwrap();
        assert_eq!(
            scores.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            candidates.iter().map(|c| c.id.as_str()).collect::<Vec<_>>()
        );
        for (candidate, score) in candidates.iter().zip(&scores) {
            let alone = reranker
                .rerank("budget", std::slice::from_ref(candidate))
                .await
                .unwrap();
            assert!(
                (alone[0].relevance - score.relevance).abs() < 1e-6,
                "{}: {} alone, {} in the batch",
                candidate.id,
                alone[0].relevance,
                score.relevance
            );
        }
    }

    #[tokio::test]
    async fn synthetic_modernbert_produces_calibrated_sigmoid_scores_and_reorders_stage() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = local_rerank_model_dir(tmp.path());
        write_tiny_modernbert_files(&dir);

        let health = ProviderHealth::default();
        let reranker = LocalReranker::load_unverified(&dir)
            .unwrap()
            .with_health(health.clone());
        assert_eq!(reranker.name(), "local");
        assert_eq!(reranker.model(), LOCAL_RERANK_MODEL);

        // Empty candidate list returns immediately without recording a call.
        assert!(reranker.rerank("budget", &[]).await.unwrap().is_empty());
        assert!(health.snapshot().llm_workloads.is_empty());

        let candidates = vec![
            RerankCandidate {
                id: "irrelevant.md".into(),
                title: "Sunday".into(),
                snippet: "running sunday".into(),
            },
            RerankCandidate {
                id: "relevant.md".into(),
                title: "Budget".into(),
                snippet: "budget tooltips".into(),
            },
        ];
        let scores = reranker.rerank("budget", &candidates).await.unwrap();
        assert_eq!(scores.len(), 2);
        assert_eq!(scores[0].id, "irrelevant.md");
        assert_eq!(scores[1].id, "relevant.md");
        for s in &scores {
            assert!(s.relevance.is_finite(), "{s:?}");
            // Regression guard against single-logit softmax collapsing every
            // candidate to 1.0: both scores must lie strictly inside (0, 1).
            assert!(
                s.relevance > 0.0 && s.relevance < 1.0,
                "score must be a non-degenerate sigmoid probability: {s:?}"
            );
        }
        assert!(
            scores[1].relevance > scores[0].relevance,
            "matching candidate must outscore unrelated candidate: {scores:?}"
        );

        let stage = RerankStage::new(Arc::new(reranker));
        let reordered = stage
            .apply(
                "budget",
                candidates,
                2,
                RERANK_TIMEOUT,
                Clone::clone,
                |_, _| {},
            )
            .await;
        assert_eq!(reordered[0].id, "relevant.md");
        assert_eq!(reordered[1].id, "irrelevant.md");

        let snapshot = health.snapshot();
        let row = snapshot
            .llm_workloads
            .iter()
            .find(|r| r.workload == crate::LlmWorkload::Rerank)
            .expect("rerank workload recorded");
        assert_eq!((row.calls, row.successes, row.errors), (2, 2, 0));
    }

    #[tokio::test]
    #[ignore = "fetches or reads the 250 MB hindsight-ai/hs-rerank-1 model"]
    async fn real_hs_rerank_1_matches_reference_scores_and_measures_cpu_latency() {
        let root = std::env::var("AI_MEMORY_TEST_RERANK_MODELS_DIR")
            .unwrap_or_else(|_| "/tmp/hs-rerank-1-cache".into());
        let root_path = Path::new(&root);
        fetch_local_rerank_model(root_path)
            .await
            .expect("pinned fetch and SHA-256 verification must succeed");
        let reranker = LocalReranker::load(root_path).expect("load verified hs-rerank-1");

        let query = "¿Qué app de presupuesto estoy creando?";
        let reference = vec![
            RerankCandidate {
                id: "pos".into(),
                title: String::new(),
                snippet: "El usuario quiere tooltips en su app de presupuesto.".into(),
            },
            RerankCandidate {
                id: "neg".into(),
                title: String::new(),
                snippet: "El usuario corre los domingos por la mañana.".into(),
            },
        ];
        let scores = reranker.rerank(query, &reference).await.unwrap();
        eprintln!(
            "hs-rerank-1 reference parity: score[0]={:.6} (expected ~0.9647), score[1]={:.6} (expected ~0.0003)",
            scores[0].relevance, scores[1].relevance
        );
        assert!(
            (scores[0].relevance - 0.9647).abs() < 1e-3,
            "pos={}",
            scores[0].relevance
        );
        assert!(
            (scores[1].relevance - 0.0003).abs() < 1e-3,
            "neg={}",
            scores[1].relevance
        );

        for count in [10_usize, 20] {
            let pool: Vec<RerankCandidate> = (0..count)
                .map(|i| RerankCandidate {
                    id: format!("page-{i}.md"),
                    title: format!("Session {i} architecture notes"),
                    snippet: if i == count - 1 {
                        "El usuario quiere tooltips en su app de presupuesto con gráficas mensuales."
                            .into()
                    } else {
                        format!(
                            "Unrelated debugging note {i}: SQLite writer actor channel capacity \
                             and WAL checkpoint scheduling during background maintenance."
                        )
                    },
                })
                .collect();
            // Warmup pass.
            let _ = reranker.rerank(query, &pool[..2]).await.unwrap();
            let mut samples_ms = Vec::new();
            for _ in 0..5 {
                let t0 = Instant::now();
                let out = reranker.rerank(query, &pool).await.unwrap();
                samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                let best = out
                    .iter()
                    .max_by(|a, b| a.relevance.total_cmp(&b.relevance))
                    .unwrap();
                assert_eq!(best.id, format!("page-{}.md", count - 1));
            }
            samples_ms.sort_by(f64::total_cmp);
            let median_ms = samples_ms[samples_ms.len() / 2];
            let mean_ms = samples_ms.iter().sum::<f64>() / samples_ms.len() as f64;
            eprintln!(
                "hs-rerank-1 CPU latency ({count} candidates): median={median_ms:.1} ms, mean={mean_ms:.1} ms, runs={samples_ms:.1?}"
            );
        }
    }

    #[tokio::test]
    async fn fetch_local_rerank_model_for_enforces_https_only_redirects() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        // 1. Cleartext redirect (`302` -> `http://...`) is refused before
        // connecting to the cleartext target, leaving no installed file.
        let origin = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin.local_addr().unwrap();
        let http_target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_target_addr = http_target.local_addr().unwrap();
        let redirect_http = format!("http://{http_target_addr}/model.safetensors");
        let origin_serving = tokio::spawn(async move {
            let (mut socket, _) = origin.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {redirect_http}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        });

        let tmp = tempfile::tempdir().unwrap();
        let spec = LocalRerankSpec {
            id: "test-rerank-redirect",
            dir_name: "test-rerank-redirect",
            base_url: Box::leak(format!("http://{origin_addr}").into_boxed_str()),
            files: HS_RERANK_1_FILES,
            approx_download_mb: 1,
        };
        let err = fetch_local_rerank_model_for(tmp.path(), &spec)
            .await
            .expect_err("cleartext redirect must be refused");
        let rendered = err.to_string();
        assert!(
            rendered.contains("non-https origin") || rendered.contains("redirect"),
            "expected redirect refusal error, got: {rendered}"
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), http_target.accept())
                .await
                .is_err(),
            "cleartext redirect target must never receive a connection"
        );
        assert!(!local_rerank_model_present_for(tmp.path(), &spec));
        origin_serving.await.unwrap();

        // 2. Cross-origin HTTPS redirect (`302` -> `https://...`) is followed
        // to the CDN listener (failing only at TLS handshake when closed).
        let origin2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin2_addr = origin2.local_addr().unwrap();
        let https_cdn = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let https_cdn_addr = https_cdn.local_addr().unwrap();
        let redirect_https = format!("https://{https_cdn_addr}/model.safetensors");
        let origin2_serving = tokio::spawn(async move {
            let (mut socket, _) = origin2.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {redirect_https}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        });
        let cdn_serving = tokio::spawn(async move {
            let accepted =
                tokio::time::timeout(std::time::Duration::from_secs(5), https_cdn.accept())
                    .await
                    .expect("HTTPS CDN listener must receive redirected connection")
                    .expect("accept succeeds");
            drop(accepted);
        });

        let spec2 = LocalRerankSpec {
            id: "test-rerank-https-hop",
            dir_name: "test-rerank-https-hop",
            base_url: Box::leak(format!("http://{origin2_addr}").into_boxed_str()),
            files: HS_RERANK_1_FILES,
            approx_download_mb: 1,
        };
        let err2 = fetch_local_rerank_model_for(tmp.path(), &spec2)
            .await
            .expect_err("closed TLS socket fails after following HTTPS hop");
        assert!(
            !err2.to_string().contains("non-https origin"),
            "cross-origin HTTPS hop must not be rejected by redirect policy: {err2}"
        );
        origin2_serving.await.unwrap();
        cdn_serving.await.unwrap();
    }
}
