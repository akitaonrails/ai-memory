//! This crate's integration tests. Every file here is a module of the lib's
//! test harness (see the `integration` module in `src/lib.rs`), so they cost
//! no extra binary; a new file must be declared below.

mod common;

mod access_reinforcement;
mod admin_audit_log;
mod admin_backup;
mod admin_bootstrap;
mod admin_compact_background;
mod admin_llm_test;
mod admin_metrics;
mod admin_move;
mod admin_move_session;
mod admin_pending_writes_session;
mod admin_phase3;
mod admin_profile_routes;
mod admin_provider_error_logging;
mod admin_purge;
mod admin_read_page;
mod admin_reclaim_ledger_versions;
mod admin_redact;
mod admin_rename;
mod admin_repair_session_times;
mod admin_status_search;
mod admin_write_page;
mod agent_messages_briefing;
mod agent_messages_receipt;
mod agent_messages_scope;
mod agent_messages_session;
mod agent_messages_tools;
mod agent_messages_webhook;
mod autoscope_multiuser;
mod code_stale_lint;
mod dual_key_scope;
mod grant_revoked_mid_request;
mod handoff_admission;
mod handoff_identity;
mod launch_scope_fallback;
mod llm_request_subject;
mod llm_scheduler_health;
mod managed_launch_binding;
mod mcp_client_activity_label;
mod mcp_stateless_http;
mod message_routes;
mod oauth_authorize;
mod oauth_bearer;
mod oauth_clients;
mod oauth_token;
mod open_sessions_routes;
mod proxy_reserved_scopes;
mod query_answer;
mod query_default_limit;
mod query_extra_scopes;
mod query_min_relevance;
mod query_observation_stream;
mod query_pin_first;
mod query_reasoning;
mod query_retrieval_history;
mod query_superseded;
mod read_page_page_id_hint;
mod read_page_related;
mod recap_identity;
mod restore_page_authz;
mod retrieval_via_tools;
mod self_service_keys;
mod session_management;
mod similar_existing_pages;
mod slot_identity;
mod stress_autoscope;
mod tool_profile;
mod trust_class;

#[cfg(feature = "management-ui")]
mod management;
mod web_browser_csrf;
mod web_search_parity;
