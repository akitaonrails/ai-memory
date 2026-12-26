//! This crate's integration tests. Every file here is a module of the lib's
//! test harness (see the `integration` module in `src/lib.rs`), so they cost
//! no extra binary; a new file must be declared below.

mod anthropic_provider;
mod bedrock_provider;
mod copilot_embedder;
mod copilot_provider;
mod cursor_provider;
mod decisions_reranker;
mod embedder_retry_after;
mod extra_headers_on_the_wire;
mod fallback_provider;
mod gemini_decisions_reranker;
mod gemini_provider;
mod openai_compat_api_key_file;
mod openai_compat_embedder;
mod openai_compat_guardrails;
mod openai_compat_retry_after;
mod openai_compat_strict;
mod opencode_responses;
mod redirect_credentials;
mod rerank_api_reranker;
mod vertex_provider;
