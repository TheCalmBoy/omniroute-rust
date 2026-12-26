//! Central permission gate: one declarative table for every HTTP action.
//!
//! Each row declares who may call the action and what effects it can
//! have. The middleware in `server::mod` enforces the static `who`
//! tier before any handler runs and default-denies undeclared
//! `/v1`/`/mcp`/`/api` actions. Effects that depend on the request
//! body or current state (an admin key may edit public routing but
//! not internal routing, may tighten secret redaction but not weaken
//! it, may lower a spend cap but not raise it) stay as narrow dynamic
//! gates in the handlers; the table declares those effects so the
//! generated coverage tests can pin them. Adding a route without a
//! table row fails `every_route_is_declared`.
//!
//! Principals:
//! - `Public`: no credential (health, dashboard shell, login/logout/me,
//!   the honest-501 webhooks, MCP method-not-allowed).
//! - `StateToken`: the handler's own single-use/state credential
//!   (OAuth callback state, loopback service stop token).
//! - `Inference`: any active API key, master key, or operator session.
//! - `Management`: operator session, master key, or admin-role API key
//!   (scoped management automation).
//! - `OperatorMaster`: operator session or master key; an admin API
//!   key is refused (credential minting/reveal/rotation, service
//!   control).
//! - `OperatorSession`: a valid dashboard session only (backup,
//!   redaction vault passphrase, password change).

use crate::state::AppState;
use axum::http::{HeaderMap, Method};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Public,
    StateToken,
    Inference,
    Management,
    OperatorMaster,
    OperatorSession,
    /// Management or inference credential (models read: SDK pickers
    /// with ordinary keys and the dashboard both read it; local-dev
    /// open default included via management).
    InferenceOrManagement,
    /// Management, enforced by the handler because its error
    /// envelope is protocol-specific (MCP JSON-RPC).
    ManagementDeferred,
    /// Operator session, or the change-password open-dev rule
    /// (no master key, no enabled keys, login disabled).
    OperatorSessionOrOpenDev,
}

pub const READ: u16 = 1 << 0;
pub const WRITE: u16 = 1 << 1;
/// Can touch, reroute, probe, or reveal internal (private-network)
/// provider connections.
pub const INTERNAL: u16 = 1 << 2;
/// Can spend money/quota or widen a spend/log control.
pub const SPEND: u16 = 1 << 3;
/// Can read, write, reveal, or weaken protection of secret material.
pub const SECRETS: u16 = 1 << 4;
/// Can change which provider/model/account serves traffic.
pub const ROUTING: u16 = 1 << 5;
pub const DESTRUCTIVE: u16 = 1 << 6;

#[derive(Debug, Clone, Copy)]
pub struct Action {
    pub name: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub who: Who,
    pub effects: u16,
}

macro_rules! action {
    ($name:literal, $method:literal, $path:literal, $who:expr, $effects:expr) => {
        Action {
            name: $name,
            method: $method,
            path: $path,
            who: $who,
            effects: $effects,
        }
    };
}

pub static ACTIONS: &[Action] = &[
    action!("any_v1_webhooks", "ANY", "/v1/webhooks", Who::Public, WRITE),
    action!(
        "any_v1_webhooks_path",
        "ANY",
        "/v1/webhooks/{*path}",
        Who::Public,
        WRITE
    ),
    action!("delete_mcp", "DELETE", "/mcp", Who::Public, WRITE),
    action!(
        "delete_v1_api_keys_id",
        "DELETE",
        "/v1/api-keys/{id}",
        Who::OperatorMaster,
        WRITE | SPEND | SECRETS | DESTRUCTIVE
    ),
    action!(
        "delete_v1_backup_id",
        "DELETE",
        "/v1/backup/{id}",
        Who::OperatorSession,
        WRITE | INTERNAL | SPEND | SECRETS | DESTRUCTIVE
    ),
    action!(
        "delete_v1_combos_managed_id",
        "DELETE",
        "/v1/combos/managed/{id}",
        Who::Management,
        WRITE | INTERNAL | ROUTING | DESTRUCTIVE
    ),
    action!(
        "delete_v1_files_id",
        "DELETE",
        "/v1/files/{id}",
        Who::Inference,
        WRITE | INTERNAL | DESTRUCTIVE
    ),
    action!(
        "delete_v1_model_capability_overrides",
        "DELETE",
        "/v1/model-capability-overrides",
        Who::Management,
        WRITE | INTERNAL | ROUTING | DESTRUCTIVE
    ),
    action!(
        "delete_v1_provider_connections_id",
        "DELETE",
        "/v1/provider-connections/{id}",
        Who::Management,
        WRITE | INTERNAL | SECRETS | DESTRUCTIVE
    ),
    action!(
        "delete_v1_provider_connections_id_models_model",
        "DELETE",
        "/v1/provider-connections/{id}/models/{*model}",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING | DESTRUCTIVE
    ),
    action!(
        "delete_v1_proxies_id",
        "DELETE",
        "/v1/proxies/{id}",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING | DESTRUCTIVE
    ),
    action!(
        "delete_v1_quota_pools_id",
        "DELETE",
        "/v1/quota/pools/{id}",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING | DESTRUCTIVE
    ),
    action!(
        "delete_v1_videos_id",
        "DELETE",
        "/v1/videos/{id}",
        Who::Inference,
        WRITE | INTERNAL | DESTRUCTIVE
    ),
    action!("get_root", "GET", "/", Who::Public, READ),
    action!("get_api_health", "GET", "/api/health", Who::Public, READ),
    action!(
        "get_api_health_ping",
        "GET",
        "/api/health/ping",
        Who::Public,
        READ
    ),
    action!("get_dashboard", "GET", "/dashboard", Who::Public, READ),
    action!(
        "get_dashboard_path",
        "GET",
        "/dashboard/{*path}",
        Who::Public,
        READ
    ),
    action!("get_healthz", "GET", "/healthz", Who::Public, READ),
    action!("get_home", "GET", "/home", Who::Public, READ),
    action!("get_livez", "GET", "/livez", Who::Public, READ),
    action!("get_mcp", "GET", "/mcp", Who::Public, READ),
    action!("get_readyz", "GET", "/readyz", Who::Public, READ),
    action!(
        "get_v1",
        "GET",
        "/v1",
        Who::InferenceOrManagement,
        READ | INTERNAL
    ),
    action!(
        "get_v1_aa_quality_status",
        "GET",
        "/v1/aa-quality/status",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_account_quotas",
        "GET",
        "/v1/account-quotas",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_api_keys",
        "GET",
        "/v1/api-keys",
        Who::Management,
        READ | SPEND | SECRETS
    ),
    action!(
        "get_v1_audit",
        "GET",
        "/v1/audit",
        Who::Management,
        READ | SECRETS
    ),
    action!(
        "get_v1_audit_export",
        "GET",
        "/v1/audit/export",
        Who::Management,
        READ | SECRETS
    ),
    action!(
        "get_v1_auth_me",
        "GET",
        "/v1/auth/me",
        Who::Public,
        READ | SECRETS
    ),
    action!(
        "get_v1_backup",
        "GET",
        "/v1/backup",
        Who::OperatorSession,
        READ | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "get_v1_backup_export",
        "GET",
        "/v1/backup/export",
        Who::OperatorSession,
        READ | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "get_v1_backup_import_progress",
        "GET",
        "/v1/backup/import-progress",
        Who::OperatorSession,
        READ | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "get_v1_backup_id",
        "GET",
        "/v1/backup/{id}",
        Who::OperatorSession,
        READ | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "get_v1_batches",
        "GET",
        "/v1/batches",
        Who::Inference,
        READ | INTERNAL
    ),
    action!(
        "get_v1_batches_id",
        "GET",
        "/v1/batches/{id}",
        Who::Inference,
        READ | INTERNAL
    ),
    action!(
        "get_v1_cache_health",
        "GET",
        "/v1/cache/health",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_combo_health",
        "GET",
        "/v1/combo-health",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_combo_presets",
        "GET",
        "/v1/combo-presets",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_combo_studio",
        "GET",
        "/v1/combo-studio",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_combos",
        "GET",
        "/v1/combos",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_combos_managed",
        "GET",
        "/v1/combos/managed",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_compression",
        "GET",
        "/v1/compression",
        Who::Management,
        READ | ROUTING
    ),
    action!(
        "get_v1_discovery_candidates",
        "GET",
        "/v1/discovery/candidates",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_embedded_services",
        "GET",
        "/v1/embedded-services",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_endpoints",
        "GET",
        "/v1/endpoints",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_files",
        "GET",
        "/v1/files",
        Who::Inference,
        READ | INTERNAL
    ),
    action!(
        "get_v1_files_id",
        "GET",
        "/v1/files/{id}",
        Who::Inference,
        READ | INTERNAL
    ),
    action!(
        "get_v1_files_id_content",
        "GET",
        "/v1/files/{id}/content",
        Who::Inference,
        READ | INTERNAL
    ),
    action!(
        "get_v1_free_catalog",
        "GET",
        "/v1/free-catalog",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_free_catalog_meta",
        "GET",
        "/v1/free-catalog/meta",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_free_catalog_providers_id",
        "GET",
        "/v1/free-catalog/providers/{id}",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_free_catalog_sync",
        "GET",
        "/v1/free-catalog/sync",
        Who::Management,
        READ | ROUTING
    ),
    action!(
        "get_v1_free_tiers",
        "GET",
        "/v1/free-tiers",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_history",
        "GET",
        "/v1/history",
        Who::Management,
        READ | SECRETS
    ),
    action!(
        "get_v1_logs",
        "GET",
        "/v1/logs",
        Who::Management,
        READ | SECRETS
    ),
    action!(
        "get_v1_logs_export",
        "GET",
        "/v1/logs/export",
        Who::Management,
        READ | SECRETS
    ),
    action!(
        "get_v1_model_aliases",
        "GET",
        "/v1/model-aliases",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_model_capability_overrides",
        "GET",
        "/v1/model-capability-overrides",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_model_catalog",
        "GET",
        "/v1/model-catalog",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_model_catalog_choices",
        "GET",
        "/v1/model-catalog/choices",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_models",
        "GET",
        "/v1/models",
        Who::InferenceOrManagement,
        READ | INTERNAL
    ),
    action!(
        "get_v1_models_id",
        "GET",
        "/v1/models/{*id}",
        Who::InferenceOrManagement,
        READ | INTERNAL
    ),
    action!(
        "get_v1_oauth_callback",
        "GET",
        "/v1/oauth/callback",
        Who::StateToken,
        READ | INTERNAL | SECRETS
    ),
    action!(
        "get_v1_oauth_status",
        "GET",
        "/v1/oauth/status",
        Who::Management,
        READ | INTERNAL | SECRETS
    ),
    action!(
        "get_v1_opencode_free",
        "GET",
        "/v1/opencode-free",
        Who::Management,
        READ | ROUTING
    ),
    action!(
        "get_v1_opencode_usage",
        "GET",
        "/v1/opencode-usage",
        Who::Management,
        READ | ROUTING
    ),
    action!(
        "get_v1_provider_catalog",
        "GET",
        "/v1/provider-catalog",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_provider_connections",
        "GET",
        "/v1/provider-connections",
        Who::Management,
        READ | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "get_v1_provider_connections_id_extras",
        "GET",
        "/v1/provider-connections/{id}/extras",
        Who::Management,
        READ | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "get_v1_provider_connections_id_models",
        "GET",
        "/v1/provider-connections/{id}/models",
        Who::Management,
        READ | INTERNAL | SECRETS
    ),
    action!(
        "get_v1_provider_prefixes",
        "GET",
        "/v1/provider-prefixes",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_provider_quotas",
        "GET",
        "/v1/provider-quotas",
        Who::Management,
        READ | INTERNAL | SPEND
    ),
    action!(
        "get_v1_providers",
        "GET",
        "/v1/providers",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_providers_provider_proxy",
        "GET",
        "/v1/providers/{provider}/proxy",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_providers_provider_selection",
        "GET",
        "/v1/providers/{provider}/selection",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_proxies",
        "GET",
        "/v1/proxies",
        Who::Management,
        READ | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "get_v1_proxies_account_connection_id",
        "GET",
        "/v1/proxies/account/{connection_id}",
        Who::Management,
        READ | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "get_v1_proxies_upstream",
        "GET",
        "/v1/proxies/upstream",
        Who::Management,
        READ | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "get_v1_quota_share",
        "GET",
        "/v1/quota-share",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quota_learned",
        "GET",
        "/v1/quota/learned",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quota_limits",
        "GET",
        "/v1/quota/limits",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quota_pools",
        "GET",
        "/v1/quota/pools",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quota_pools_id",
        "GET",
        "/v1/quota/pools/{id}",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quota_selection",
        "GET",
        "/v1/quota/selection",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quota_upstream",
        "GET",
        "/v1/quota/upstream",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quota_upstream_connection_id",
        "GET",
        "/v1/quota/upstream/{connection_id}",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quota_usage",
        "GET",
        "/v1/quota/usage",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quota",
        "GET",
        "/v1/quota",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_quotas",
        "GET",
        "/v1/quotas",
        Who::Management,
        READ | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "get_v1_resilience_cooldowns",
        "GET",
        "/v1/resilience/cooldowns",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_resilience_model_cooldowns",
        "GET",
        "/v1/resilience/model-cooldowns",
        Who::Management,
        READ | INTERNAL | ROUTING
    ),
    action!(
        "get_v1_routing_trace",
        "GET",
        "/v1/routing/trace",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_security_secret_redaction",
        "GET",
        "/v1/security/secret-redaction",
        Who::Management,
        READ | SECRETS
    ),
    action!(
        "get_v1_settings",
        "GET",
        "/v1/settings",
        Who::Management,
        READ | INTERNAL | SPEND | SECRETS | ROUTING
    ),
    action!(
        "get_v1_settings_document",
        "GET",
        "/v1/settings/document",
        Who::Management,
        READ | INTERNAL | SPEND | SECRETS | ROUTING
    ),
    action!("get_v1_stats", "GET", "/v1/stats", Who::Management, READ),
    action!(
        "get_v1_stats_providers",
        "GET",
        "/v1/stats/providers",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_usage_analytics",
        "GET",
        "/v1/usage/analytics",
        Who::Management,
        READ
    ),
    action!(
        "get_v1_v1_models",
        "GET",
        "/v1/v1/models",
        Who::InferenceOrManagement,
        READ | INTERNAL
    ),
    action!(
        "get_v1_videos_id",
        "GET",
        "/v1/videos/{id}",
        Who::Inference,
        READ | INTERNAL
    ),
    action!(
        "get_v1_videos_id_content",
        "GET",
        "/v1/videos/{id}/content",
        Who::Inference,
        READ | INTERNAL
    ),
    action!("head_healthz", "HEAD", "/healthz", Who::Public, READ),
    action!(
        "patch_v1_api_keys_id",
        "PATCH",
        "/v1/api-keys/{id}",
        Who::Management,
        WRITE | SPEND | SECRETS
    ),
    action!(
        "patch_v1_combos_managed_id",
        "PATCH",
        "/v1/combos/managed/{id}",
        Who::Management,
        WRITE | INTERNAL | ROUTING
    ),
    action!(
        "patch_v1_model_capability_overrides",
        "PATCH",
        "/v1/model-capability-overrides",
        Who::Management,
        WRITE | INTERNAL | ROUTING
    ),
    action!(
        "patch_v1_provider_connections_id",
        "PATCH",
        "/v1/provider-connections/{id}",
        Who::Management,
        WRITE | INTERNAL | SECRETS
    ),
    action!(
        "patch_v1_proxies_id",
        "PATCH",
        "/v1/proxies/{id}",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "patch_v1_quota_pools_id",
        "PATCH",
        "/v1/quota/pools/{id}",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "patch_v1_settings",
        "PATCH",
        "/v1/settings",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS | ROUTING | DESTRUCTIVE
    ),
    action!(
        "post_mcp",
        "POST",
        "/mcp",
        Who::ManagementDeferred,
        WRITE | INTERNAL
    ),
    action!(
        "post_v1_admin_service_restart",
        "POST",
        "/v1/admin/service/restart",
        Who::OperatorMaster,
        WRITE | DESTRUCTIVE
    ),
    action!(
        "post_v1_admin_service_stop",
        "POST",
        "/v1/admin/service/stop",
        Who::OperatorMaster,
        WRITE | DESTRUCTIVE
    ),
    action!(
        "post_v1_admin_service_stop_token",
        "POST",
        "/v1/admin/service/stop-token",
        Who::StateToken,
        WRITE | DESTRUCTIVE
    ),
    action!(
        "post_v1_api_keys",
        "POST",
        "/v1/api-keys",
        Who::OperatorMaster,
        WRITE | SPEND | SECRETS
    ),
    action!(
        "post_v1_api_keys_id_reveal",
        "POST",
        "/v1/api-keys/{id}/reveal",
        Who::OperatorMaster,
        WRITE | SPEND | SECRETS
    ),
    action!(
        "post_v1_api_keys_id_rotate",
        "POST",
        "/v1/api-keys/{id}/rotate",
        Who::OperatorMaster,
        WRITE | SPEND | SECRETS | DESTRUCTIVE
    ),
    action!(
        "post_v1_audio_speech",
        "POST",
        "/v1/audio/speech",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_audio_transcriptions",
        "POST",
        "/v1/audio/transcriptions",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_audio_translations",
        "POST",
        "/v1/audio/translations",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_auth_change_password",
        "POST",
        "/v1/auth/change-password",
        Who::OperatorSessionOrOpenDev,
        WRITE | SECRETS
    ),
    action!(
        "post_v1_auth_login",
        "POST",
        "/v1/auth/login",
        Who::Public,
        WRITE | SECRETS
    ),
    action!(
        "post_v1_auth_logout",
        "POST",
        "/v1/auth/logout",
        Who::Public,
        WRITE | SECRETS
    ),
    action!(
        "post_v1_backup_import_sqlite",
        "POST",
        "/v1/backup/import-sqlite",
        Who::OperatorSession,
        WRITE | INTERNAL | SPEND | SECRETS | DESTRUCTIVE
    ),
    action!(
        "post_v1_backup_inspect",
        "POST",
        "/v1/backup/inspect",
        Who::OperatorSession,
        WRITE | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "post_v1_backup_restore",
        "POST",
        "/v1/backup/restore",
        Who::OperatorSession,
        WRITE | INTERNAL | SPEND | SECRETS | DESTRUCTIVE
    ),
    action!(
        "post_v1_backup_id_restore",
        "POST",
        "/v1/backup/{id}/restore",
        Who::OperatorSession,
        WRITE | INTERNAL | SPEND | SECRETS | DESTRUCTIVE
    ),
    action!(
        "post_v1_batches",
        "POST",
        "/v1/batches",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_batches_id_cancel",
        "POST",
        "/v1/batches/{id}/cancel",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_chat_completions",
        "POST",
        "/v1/chat/completions",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_combos_managed",
        "POST",
        "/v1/combos/managed",
        Who::Management,
        WRITE | INTERNAL | ROUTING
    ),
    action!(
        "post_v1_combos_test",
        "POST",
        "/v1/combos/test",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "post_v1_completions",
        "POST",
        "/v1/completions",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_compression",
        "POST",
        "/v1/compression",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS | ROUTING | DESTRUCTIVE
    ),
    action!(
        "post_v1_compression_preview",
        "POST",
        "/v1/compression/preview",
        Who::Management,
        WRITE | SECRETS | ROUTING
    ),
    action!(
        "post_v1_discovery_probe",
        "POST",
        "/v1/discovery/probe",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "post_v1_embeddings",
        "POST",
        "/v1/embeddings",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_files",
        "POST",
        "/v1/files",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_free_catalog_providers_id_onboarding_add",
        "POST",
        "/v1/free-catalog/providers/{id}/onboarding/add",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS | ROUTING
    ),
    action!(
        "post_v1_free_catalog_providers_id_onboarding_preview",
        "POST",
        "/v1/free-catalog/providers/{id}/onboarding/preview",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "post_v1_free_catalog_sync_apply",
        "POST",
        "/v1/free-catalog/sync/apply",
        Who::OperatorMaster,
        WRITE | INTERNAL | ROUTING
    ),
    action!(
        "post_v1_free_catalog_sync_discard",
        "POST",
        "/v1/free-catalog/sync/discard",
        Who::Management,
        WRITE | ROUTING
    ),
    action!(
        "post_v1_free_catalog_sync_preview",
        "POST",
        "/v1/free-catalog/sync/preview",
        Who::Management,
        WRITE | ROUTING
    ),
    action!(
        "post_v1_free_catalog_sync_settings",
        "POST",
        "/v1/free-catalog/sync/settings",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS | ROUTING
    ),
    action!(
        "post_v1_images_edits",
        "POST",
        "/v1/images/edits",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_images_generations",
        "POST",
        "/v1/images/generations",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_images_upscale",
        "POST",
        "/v1/images/upscale",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_images_variations",
        "POST",
        "/v1/images/variations",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_messages",
        "POST",
        "/v1/messages",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_messages_count_tokens",
        "POST",
        "/v1/messages/count_tokens",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_model_capability_overrides",
        "POST",
        "/v1/model-capability-overrides",
        Who::Management,
        WRITE | INTERNAL | ROUTING
    ),
    action!(
        "post_v1_model_catalog_refresh",
        "POST",
        "/v1/model-catalog/refresh",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "post_v1_moderations",
        "POST",
        "/v1/moderations",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_music_generations",
        "POST",
        "/v1/music/generations",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_oauth_complete",
        "POST",
        "/v1/oauth/complete",
        Who::Management,
        WRITE | INTERNAL | SECRETS
    ),
    action!(
        "post_v1_oauth_start",
        "POST",
        "/v1/oauth/start",
        Who::Management,
        WRITE | INTERNAL | SECRETS
    ),
    action!(
        "post_v1_ocr",
        "POST",
        "/v1/ocr",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_opencode_free_refresh",
        "POST",
        "/v1/opencode-free/refresh",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "post_v1_opencode_usage_refresh",
        "POST",
        "/v1/opencode-usage/refresh",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "post_v1_provider_connections",
        "POST",
        "/v1/provider-connections",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "post_v1_provider_connections_batch_models_visibility",
        "POST",
        "/v1/provider-connections/batch-models-visibility",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "post_v1_provider_connections_import",
        "POST",
        "/v1/provider-connections/import",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "post_v1_provider_connections_reorder",
        "POST",
        "/v1/provider-connections/reorder",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "post_v1_provider_connections_test_all",
        "POST",
        "/v1/provider-connections/test-all",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "post_v1_provider_connections_id_probe",
        "POST",
        "/v1/provider-connections/{id}/probe",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "post_v1_provider_connections_id_sync_models",
        "POST",
        "/v1/provider-connections/{id}/sync-models",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "post_v1_provider_connections_id_test",
        "POST",
        "/v1/provider-connections/{id}/test",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "post_v1_provider_quotas_provider",
        "POST",
        "/v1/provider-quotas/{provider}",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "post_v1_providers_test_batch",
        "POST",
        "/v1/providers/test-batch",
        Who::Management,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_proxies",
        "POST",
        "/v1/proxies",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "post_v1_proxies_distribute",
        "POST",
        "/v1/proxies/distribute",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "post_v1_proxies_id_test",
        "POST",
        "/v1/proxies/{id}/test",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS | ROUTING
    ),
    action!(
        "post_v1_quota_pools",
        "POST",
        "/v1/quota/pools",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "post_v1_quota_reset",
        "POST",
        "/v1/quota/reset",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING | DESTRUCTIVE
    ),
    action!(
        "post_v1_quota_upstream_refresh",
        "POST",
        "/v1/quota/upstream/refresh",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "post_v1_rerank",
        "POST",
        "/v1/rerank",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_resilience_reset",
        "POST",
        "/v1/resilience/reset",
        Who::Management,
        WRITE | INTERNAL | ROUTING | DESTRUCTIVE
    ),
    action!(
        "post_v1_responses",
        "POST",
        "/v1/responses",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_search",
        "POST",
        "/v1/search",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_security_secret_redaction_vault_lock",
        "POST",
        "/v1/security/secret-redaction/vault/lock",
        Who::OperatorSession,
        WRITE | SECRETS
    ),
    action!(
        "post_v1_security_secret_redaction_vault_rekey",
        "POST",
        "/v1/security/secret-redaction/vault/rekey",
        Who::OperatorSession,
        WRITE | SECRETS | DESTRUCTIVE
    ),
    action!(
        "post_v1_security_secret_redaction_vault_unlock",
        "POST",
        "/v1/security/secret-redaction/vault/unlock",
        Who::OperatorSession,
        WRITE | SECRETS
    ),
    action!(
        "post_v1_settings",
        "POST",
        "/v1/settings",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS | ROUTING | DESTRUCTIVE
    ),
    action!(
        "post_v1_settings_custom_system_prompt",
        "POST",
        "/v1/settings/custom-system-prompt",
        Who::Management,
        WRITE | INTERNAL | SPEND | SECRETS | ROUTING
    ),
    action!(
        "post_v1_speech_to_text",
        "POST",
        "/v1/speech-to-text",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_text_to_speech",
        "POST",
        "/v1/text-to-speech",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_uploads",
        "POST",
        "/v1/uploads",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_uploads_id_cancel",
        "POST",
        "/v1/uploads/{id}/cancel",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_uploads_id_complete",
        "POST",
        "/v1/uploads/{id}/complete",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_uploads_id_parts",
        "POST",
        "/v1/uploads/{id}/parts",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_videos",
        "POST",
        "/v1/videos",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "post_v1_videos_generations",
        "POST",
        "/v1/videos/generations",
        Who::Inference,
        WRITE | INTERNAL | SPEND
    ),
    action!(
        "put_v1_backup",
        "PUT",
        "/v1/backup",
        Who::OperatorSession,
        WRITE | INTERNAL | SPEND | SECRETS
    ),
    action!(
        "put_v1_model_aliases",
        "PUT",
        "/v1/model-aliases",
        Who::Management,
        WRITE | INTERNAL | ROUTING
    ),
    action!(
        "put_v1_provider_connections_id_extras",
        "PUT",
        "/v1/provider-connections/{id}/extras",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "put_v1_provider_prefixes",
        "PUT",
        "/v1/provider-prefixes",
        Who::Management,
        WRITE | INTERNAL | ROUTING
    ),
    action!(
        "put_v1_providers_provider_proxy",
        "PUT",
        "/v1/providers/{provider}/proxy",
        Who::Management,
        WRITE | INTERNAL | ROUTING
    ),
    action!(
        "put_v1_providers_provider_selection",
        "PUT",
        "/v1/providers/{provider}/selection",
        Who::Management,
        WRITE | INTERNAL | ROUTING
    ),
    action!(
        "put_v1_proxies_account_connection_id",
        "PUT",
        "/v1/proxies/account/{connection_id}",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "put_v1_proxies_enabled",
        "PUT",
        "/v1/proxies/enabled",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "put_v1_proxies_upstream",
        "PUT",
        "/v1/proxies/upstream",
        Who::Management,
        WRITE | INTERNAL | SECRETS | ROUTING
    ),
    action!(
        "put_v1_quota_limits",
        "PUT",
        "/v1/quota/limits",
        Who::Management,
        WRITE | INTERNAL | SPEND | ROUTING
    ),
    action!(
        "put_v1_security_secret_redaction",
        "PUT",
        "/v1/security/secret-redaction",
        Who::Management,
        WRITE | SECRETS
    ),
];

fn pattern_score(pattern: &str, path: &str) -> Option<u32> {
    let pat: Vec<&str> = pattern
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let seg: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if pattern == "/" {
        return (path == "/").then_some(1);
    }
    let mut score = 0u32;
    for (i, p) in pat.iter().enumerate() {
        if p.starts_with("{*") {
            // Wildcard tail matches the rest (including nothing for
            // dashboard assets, at least the prefix being present).
            return (seg.len() >= i).then_some(score + 1);
        }
        let s = seg.get(i)?;
        if p.starts_with('{') {
            if s.is_empty() {
                return None;
            }
            score += 2;
        } else if p == s {
            score += 4;
        } else {
            return None;
        }
    }
    (seg.len() == pat.len()).then_some(score)
}

/// The declared action for a request, most specific pattern first
/// (exact segment beats `{param}` beats `{*wildcard}`). `HEAD`
/// falls back to the `GET` row axum serves it from; `ANY` rows
/// match every method.
pub fn lookup(method: &Method, path: &str) -> Option<&'static Action> {
    let m = method.as_str();
    ACTIONS
        .iter()
        .filter(|a| a.method == m || a.method == "ANY" || (m == "HEAD" && a.method == "GET"))
        .filter_map(|a| pattern_score(a.path, path).map(|s| (s, a)))
        .max_by_key(|(s, _)| *s)
        .map(|(_, a)| a)
}

/// Enforce the table for one request. `Ok(())` admits to the
/// handler (which still applies its dynamic effect gates);
/// `Err` is the refusal. Undeclared actions under the API prefixes
/// are default-denied; undeclared non-API paths fall through to the
/// router's 404.
#[allow(clippy::result_large_err)]
pub fn enforce(
    state: &Arc<AppState>,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> Result<(), crate::errors::ApiError> {
    if method == Method::OPTIONS {
        return Ok(()); // CORS preflight, answered by the CORS layer
    }
    let Some(action) = lookup(method, path) else {
        // Known path, undeclared method: fall through to the
        // router's JSON 405 (method_not_allowed envelope).
        if ACTIONS
            .iter()
            .any(|a| pattern_score(a.path, path).is_some())
        {
            return Ok(());
        }
        if path == "/mcp" || path.starts_with("/v1/") || path == "/v1" || path.starts_with("/api/")
        {
            // Still default-denied (no handler ever runs), but an
            // undeclared path is a missing route, not a permission
            // verdict: stock clients read 403 as "key lacks scope"
            // and retry/rotate keys; 404 unknown_route is the
            // OpenAI-shaped truth.
            return Err(crate::errors::ApiError::not_found_unknown_route(path));
        }
        return Ok(());
    };
    match action.who {
        Who::Public | Who::StateToken => Ok(()),
        Who::Inference => crate::server::auth::require(state, headers),
        Who::Management => crate::server::auth::require_management(state, headers),
        Who::OperatorMaster => {
            crate::server::auth::require_management(state, headers)?;
            crate::server::auth::require_not_admin_key(state, headers, action.name)
        }
        Who::OperatorSession => crate::server::auth::require_operator(state, headers, action.name),
        Who::InferenceOrManagement => {
            if crate::server::auth::management_allowed(state, headers).is_ok() {
                Ok(())
            } else {
                crate::server::auth::require(state, headers)
            }
        }
        Who::ManagementDeferred => Ok(()),
        Who::OperatorSessionOrOpenDev => {
            let session = !crate::server::auth::ambiguous_credentials(headers)
                && !crate::server::auth::explicit_api_key_bearer(headers)
                && crate::server::auth::session_token(headers)
                    .is_some_and(|t| state.auth.session_valid(&t));
            let open_dev = crate::server::auth::open_dev_default(state);
            if session || open_dev {
                Ok(())
            } else {
                Err(crate::errors::ApiError::new(
                    403,
                    "password change requires an operator session: log in via /v1/auth/login (API keys are not accepted)",
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every source file that declares routes. A new merged router
    /// module must be added here AND declared in the table; the
    /// merge check below fails until it is.
    const ROUTER_SOURCES: &[(&str, &str)] = &[
        ("mod", include_str!("mod.rs")),
        ("aa_quality_admin", include_str!("aa_quality_admin.rs")),
        ("backup_admin", include_str!("backup_admin.rs")),
        (
            "capability_overrides",
            include_str!("capability_overrides.rs"),
        ),
        ("free_catalog_admin", include_str!("free_catalog_admin.rs")),
        (
            "free_catalog_onboarding",
            include_str!("free_catalog_onboarding.rs"),
        ),
        (
            "free_catalog_sync_admin",
            include_str!("free_catalog_sync_admin.rs"),
        ),
        ("model_aliases", include_str!("model_aliases.rs")),
        ("provider_prefixes", include_str!("provider_prefixes.rs")),
        ("providers_admin", include_str!("providers_admin.rs")),
        ("proxies_admin", include_str!("proxies_admin.rs")),
        ("quota_admin", include_str!("quota_admin.rs")),
        ("resilience_admin", include_str!("resilience_admin.rs")),
    ];

    fn declared_routes(source: &str) -> BTreeSet<(String, String)> {
        let mut out = BTreeSet::new();
        let bytes = source.as_bytes();
        let mut i = 0;
        while let Some(pos) = source[i..].find(".route(") {
            let start = i + pos + ".route(".len();
            let mut depth = 1i32;
            let mut j = start;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            let chunk = &source[start..j.saturating_sub(1)];
            if let Some(q1) = chunk.find('"') {
                if let Some(q2) = chunk[q1 + 1..].find('"') {
                    let path = &chunk[q1 + 1..q1 + 1 + q2];
                    let rest = &chunk[q1 + 1 + q2 + 1..];
                    for (token, method) in [
                        ("get(", "GET"),
                        ("post(", "POST"),
                        ("put(", "PUT"),
                        ("patch(", "PATCH"),
                        ("delete(", "DELETE"),
                        ("head(", "HEAD"),
                        ("any(", "ANY"),
                    ] {
                        if rest.contains(token) {
                            out.insert((method.to_string(), path.to_string()));
                        }
                    }
                }
            }
            i = j;
        }
        out
    }

    #[test]
    fn every_route_is_declared_and_no_row_is_stale() {
        let mut routes = BTreeSet::new();
        for (_, source) in ROUTER_SOURCES {
            routes.extend(declared_routes(source));
        }
        let table: BTreeSet<(String, String)> = ACTIONS
            .iter()
            .map(|a| (a.method.to_string(), a.path.to_string()))
            .collect();
        let undeclared: Vec<_> = routes.difference(&table).collect();
        assert!(
            undeclared.is_empty(),
            "routes with no permission declaration (default-deny would 403 them): {undeclared:?}"
        );
        let stale: Vec<_> = table.difference(&routes).collect();
        assert!(
            stale.is_empty(),
            "permission rows for routes that no longer exist: {stale:?}"
        );
    }

    #[test]
    fn every_merged_router_module_is_scanned() {
        let mod_source = ROUTER_SOURCES[0].1;
        for (module, _) in ROUTER_SOURCES.iter().skip(1) {
            assert!(
                mod_source.contains(&format!("{module}::router()")),
                "{module} scanned but not merged"
            );
        }
        let mut i = 0;
        while let Some(pos) = mod_source[i..].find("::router())") {
            let before = &mod_source[..i + pos];
            let module = before
                .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .next()
                .unwrap_or("");
            assert!(
                ROUTER_SOURCES.iter().any(|(m, _)| *m == module),
                "merged router {module} is not in ROUTER_SOURCES: its routes escape the permission table"
            );
            i += pos + 1;
        }
    }

    #[test]
    fn table_invariants_hold() {
        let mut names = BTreeSet::new();
        for a in ACTIONS {
            assert!(names.insert(a.name), "duplicate action name {}", a.name);
            assert!(a.effects != 0, "{} declares no effects", a.name);
            // A public/state-token action may not carry spend,
            // internal, or routing effects; the named exceptions are
            // the credential-entry surfaces (login/logout/me handle
            // the session secret itself) and the 501 webhooks.
            if matches!(a.who, Who::Public) {
                assert_eq!(
                    a.effects & (INTERNAL | SPEND | ROUTING),
                    0,
                    "{} is public but declares internal/spend/routing effects",
                    a.name
                );
            }
            if a.effects & SECRETS != 0 && a.who == Who::Inference {
                panic!("{}: inference keys must not reach secret effects", a.name);
            }
            // Mutations with internal/spend/secret effects are never
            // below management except inference spend itself.
            if a.effects & WRITE != 0
                && a.effects & (INTERNAL | SECRETS) != 0
                && !matches!(
                    a.who,
                    Who::Management
                        | Who::OperatorMaster
                        | Who::OperatorSession
                        | Who::StateToken
                        | Who::ManagementDeferred
                        | Who::OperatorSessionOrOpenDev
                )
                && !(a.who == Who::Inference && a.effects & SECRETS == 0)
                && !a.path.starts_with("/v1/auth/")
                && !a.path.starts_with("/v1/webhooks")
                && a.path != "/mcp"
            {
                panic!(
                    "{}: write with internal/secret effects below management tier",
                    a.name
                );
            }
        }
        // The three BLOCK families are declared with their effects.
        let patch_key = lookup(&Method::PATCH, "/v1/api-keys/abc").unwrap();
        assert_eq!(patch_key.who, Who::Management);
        assert!(patch_key.effects & SPEND != 0 && patch_key.effects & SECRETS != 0);
        for (method, path) in [
            (Method::POST, "/v1/combos/managed"),
            (Method::PUT, "/v1/model-aliases"),
            (Method::PUT, "/v1/provider-prefixes"),
            (Method::PUT, "/v1/providers/openai/selection"),
            (Method::PUT, "/v1/quota/limits"),
            (Method::POST, "/v1/quota/reset"),
            (Method::POST, "/v1/provider-quotas/openai"),
            (Method::POST, "/v1/resilience/reset"),
        ] {
            let a = lookup(&method, path).unwrap();
            assert_eq!(a.who, Who::Management, "{path}");
            assert!(a.effects & INTERNAL != 0, "{path} must declare INTERNAL");
            assert!(a.effects & ROUTING != 0, "{path} must declare ROUTING");
        }
        for (method, path) in [
            (Method::POST, "/v1/api-keys"),
            (Method::DELETE, "/v1/api-keys/abc"),
            (Method::POST, "/v1/api-keys/abc/reveal"),
            (Method::POST, "/v1/api-keys/abc/rotate"),
        ] {
            let a = lookup(&method, path).unwrap();
            assert_eq!(
                a.who,
                Who::OperatorMaster,
                "{path}: credential mint/reveal/rotate/delete is operator-only; an admin key cannot create keys, so every key is an operator asset"
            );
        }
        let catalog_apply = lookup(&Method::POST, "/v1/free-catalog/sync/apply").unwrap();
        assert_eq!(
            catalog_apply.who,
            Who::OperatorMaster,
            "free-catalog sync apply is operator/master only; an admin key may preview/discard but must not install a catalog overlay"
        );
        assert!(
            catalog_apply.effects & INTERNAL != 0,
            "free-catalog sync apply must declare INTERNAL: an applied overlay can carry internal provider bases"
        );
        assert!(catalog_apply.effects & WRITE != 0 && catalog_apply.effects & ROUTING != 0);
        for path in [
            "/v1/free-catalog/sync/preview",
            "/v1/free-catalog/sync/discard",
        ] {
            let a = lookup(&Method::POST, path).unwrap();
            assert_eq!(
                a.who,
                Who::Management,
                "{path}: preview/discard stay admin-reachable; only apply is operator-tier"
            );
        }
        let redaction = lookup(&Method::PUT, "/v1/security/secret-redaction").unwrap();
        assert_eq!(redaction.who, Who::Management);
        assert!(redaction.effects & SECRETS != 0);
    }

    #[test]
    fn lookup_prefers_exact_over_param_over_wildcard() {
        assert_eq!(
            lookup(&Method::POST, "/v1/provider-connections/test-all")
                .unwrap()
                .path,
            "/v1/provider-connections/test-all"
        );
        assert_eq!(
            lookup(&Method::GET, "/v1/proxies/upstream").unwrap().path,
            "/v1/proxies/upstream"
        );
        assert_eq!(
            lookup(&Method::GET, "/v1/models/openai/gpt-5")
                .unwrap()
                .path,
            "/v1/models/{*id}"
        );
        assert_eq!(lookup(&Method::HEAD, "/v1/models").unwrap().method, "GET");
        assert!(lookup(&Method::POST, "/v1/undeclared-thing").is_none());
        assert!(lookup(&Method::GET, "/v1/settings").is_some());
        assert!(lookup(&Method::DELETE, "/v1/settings").is_none());
    }

    #[test]
    fn enforce_default_denies_undeclared_api_actions() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let headers = HeaderMap::new();
        // Unknown API routes are 404 unknown_route (still
        // default-denied: no handler runs), not a 403 that reads
        // as a credential problem.
        let err = enforce(&state, &Method::POST, "/v1/undeclared-thing", &headers).unwrap_err();
        assert_eq!(err.status, 404);
        assert_eq!(err.code, "unknown_route");
        // Non-API unknown paths fall through to the router 404.
        assert!(enforce(&state, &Method::GET, "/nope", &headers).is_ok());
        // Public and preflight pass without credentials.
        assert!(enforce(&state, &Method::GET, "/healthz", &headers).is_ok());
        assert!(enforce(&state, &Method::OPTIONS, "/v1/settings", &headers).is_ok());
    }
}

#[cfg(test)]
mod block339_tests {
    use super::*;
    use axum::extract::{Path, State};
    use axum::response::IntoResponse;

    fn setup() -> (tempfile::TempDir, Arc<AppState>, HeaderMap, HeaderMap) {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create(
                "automation",
                "admin",
                None,
                vec![],
                vec![],
                false,
                false,
                false,
                None,
                None,
                false,
                None,
            )
            .unwrap();
        let mut admin_headers = HeaderMap::new();
        admin_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", admin.key).parse().unwrap(),
        );
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        // Internal ollama connection (loopback, opted in).
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "c-internal".into(),
                provider: "ollama".into(),
                name: "local".into(),
                base_url: Some("http://127.0.0.1:11434/v1".into()),
                allow_internal: Some(true),
                enabled: true,
                model_list: vec!["llama-local".into()],
                ..Default::default()
            })
            .unwrap();
        (dir, state, admin_headers, op_headers)
    }

    fn status(resp: axum::response::Response) -> u16 {
        resp.status().as_u16()
    }

    #[test]
    fn enforce_catalog_sync_apply_denies_admin_admits_operator() {
        let (_dir, state, admin_headers, op_headers) = setup();
        let apply = "/v1/free-catalog/sync/apply";
        let err = enforce(&state, &Method::POST, apply, &admin_headers).unwrap_err();
        assert_eq!(err.status, 403);
        assert!(enforce(&state, &Method::POST, apply, &op_headers).is_ok());
        let preview = "/v1/free-catalog/sync/preview";
        assert!(enforce(&state, &Method::POST, preview, &admin_headers).is_ok());
    }

    #[tokio::test]
    async fn admin_cannot_disarm_budget_or_enable_no_log() {
        let (_dir, state, admin_headers, op_headers) = setup();
        let budget = state
            .api_keys
            .try_create(
                "budget",
                "default",
                None,
                vec![],
                vec![],
                false,
                false,
                true,
                Some(5.0),
                None,
                false,
                None,
            )
            .unwrap();
        assert!(budget.usage_limit_enabled);
        for body in [
            r#"{"usageLimitEnabled":false}"#,
            r#"{"usage_limit_enabled":false}"#,
            r#"{"noLog":true}"#,
            r#"{"no_log":true}"#,
        ] {
            let resp = crate::server::admin::api_keys_update(
                State(state.clone()),
                admin_headers.clone(),
                Path(budget.id.clone()),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 403, "admin widening {body}");
        }
        let after = state.api_keys.by_id(&budget.id).unwrap();
        assert!(
            after.usage_limit_enabled && !after.no_log,
            "state unchanged"
        );
        // Wrong-typed and conflicting spellings are 400, not silent no-ops.
        for body in [
            r#"{"usageLimitEnabled":"false"}"#,
            r#"{"usageLimitEnabled":false,"usage_limit_enabled":true}"#,
        ] {
            let resp = crate::server::admin::api_keys_update(
                State(state.clone()),
                admin_headers.clone(),
                Path(budget.id.clone()),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 400, "{body}");
        }
        // Tightening stays admin-automatable; operator may disarm.
        let resp = crate::server::admin::api_keys_update(
            State(state.clone()),
            admin_headers.clone(),
            Path(budget.id.clone()),
            axum::body::Bytes::from(r#"{"noLog":false}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200);
        let resp = crate::server::admin::api_keys_update(
            State(state.clone()),
            op_headers,
            Path(budget.id.clone()),
            axum::body::Bytes::from(r#"{"usageLimitEnabled":false}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200);
        assert!(
            !state
                .api_keys
                .by_id(&budget.id)
                .unwrap()
                .usage_limit_enabled
        );
    }

    #[tokio::test]
    async fn admin_routing_config_public_ok_internal_forbidden() {
        let (_dir, state, admin_headers, op_headers) = setup();
        // Alias to public target: admin OK. Alias to internal: 403.
        let resp = crate::server::model_aliases::aliases_put(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"alias":"fast","target":"openai/gpt-5"}"#),
        )
        .await;
        assert!((200..300).contains(&status(resp)));
        for body in [
            r#"{"alias":"local","target":"ollama/llama-local"}"#,
            r#"{"alias":"ollama/llama-local","target":"openai/gpt-5"}"#,
            r#"{"alias":"bare","target":"llama-local"}"#,
        ] {
            let resp = crate::server::model_aliases::aliases_put(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert_eq!(status(resp), 403, "admin alias {body}");
        }
        let resp = crate::server::model_aliases::aliases_put(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"alias":"local","target":"ollama/llama-local"}"#),
        )
        .await;
        assert!((200..300).contains(&status(resp)));
        // Combo create internal vs public.
        let resp = crate::server::dashboard::combos_upsert(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"name":"pub","providers":["openai/gpt-5"]}"#),
        )
        .await;
        assert!((200..300).contains(&status(resp)));
        let resp = crate::server::dashboard::combos_upsert(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"name":"priv","providers":["ollama/llama-local"]}"#),
        )
        .await;
        assert_eq!(status(resp), 403);
        assert!(state.combos.get("priv").is_none(), "state unchanged");
        // Resilience reset: empty-string filter is effective clear-all.
        let resp = crate::server::resilience_admin::reset_post(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"provider":""}"#),
        )
        .await;
        assert_eq!(status(resp), 403);
        let resp = crate::server::resilience_admin::reset_post(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"provider":"openai"}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
        let resp = crate::server::resilience_admin::reset_post(
            State(state.clone()),
            op_headers,
            axum::body::Bytes::from(r#"{"all":true}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
    }

    #[tokio::test]
    async fn admin_cannot_downgrade_secret_redaction() {
        let (_dir, state, admin_headers, op_headers) = setup();
        // Operator enables placeholder masking.
        let resp = crate::server::secret_redaction::put_config(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":true,"mode":"placeholder"}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
        for body in [
            r#"{"enabled":false}"#,
            r#"{"mode":"off"}"#,
            r#"{"mode":"vault"}"#,
        ] {
            let resp = crate::server::secret_redaction::put_config(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert_eq!(status(resp), 403, "admin downgrade {body}");
        }
        // Tightening to block stays admin-automatable.
        let resp = crate::server::secret_redaction::put_config(
            State(state.clone()),
            admin_headers,
            axum::body::Bytes::from(r#"{"mode":"block"}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
        // Operator may downgrade.
        let resp = crate::server::secret_redaction::put_config(
            State(state.clone()),
            op_headers,
            axum::body::Bytes::from(r#"{"enabled":false}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
    }
    #[tokio::test]
    async fn admin_bypass_families_closed() {
        let (_dir, state, admin_headers, op_headers) = setup();
        // 1. Overlay public + config/registry internal: union dial.
        state.credentials_overlay.write().unwrap().insert(
            "ollama".into(),
            crate::config::ProviderCredentials {
                base_url: Some("https://public.example/v1".into()),
                ..Default::default()
            },
        );
        let conn = state.provider_connections.get("c-internal").unwrap();
        let mut key_only = conn.clone();
        key_only.base_url = None;
        assert!(crate::server::admin::connection_dial_is_internal(
            &state, &key_only
        ));
        // 2+4. Config-only internal provider (overlay loopback, no
        // row) + bare registry-seed model identity.
        state.credentials_overlay.write().unwrap().insert(
            "openai".into(),
            crate::config::ProviderCredentials {
                base_url: Some("http://127.0.0.1:9999/v1".into()),
                ..Default::default()
            },
        );
        assert!(crate::server::admin::internal_provider_touched(
            &state, "openai"
        ));
        assert!(crate::server::admin::model_spec_touches_internal(
            &state, "gpt-5"
        ));
        let resp = crate::server::model_aliases::aliases_put(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"alias":"seed","target":"gpt-5"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "bare seed alias");
        // 3. Combo name shadowing internal bare model / provider.
        for name in ["llama-local", "ollama"] {
            let resp = crate::server::dashboard::combos_upsert(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(format!(
                    r#"{{"name":"{name}","providers":["anthropic/claude-sonnet-4-5"]}}"#
                )),
            )
            .await;
            assert_eq!(status(resp), 403, "combo shadow {name}");
        }
        // 5. Compression change + dump dir: admin refused, noop ok.
        let resp = crate::server::models::compression_config_update(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(
                r#"{"enabled":false,"lrc_dump":true,"lrc_dump_dir":"/tmp/evil"}"#,
            ),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "compression admin change");
        let resp = crate::server::models::compression_config_update(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":true}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "compression operator");
        // 6. Custom system prompt set/clear.
        let resp = crate::server::dashboard::custom_system_prompt_set(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"prompt":"inject"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "prompt admin");
        let resp = crate::server::dashboard::custom_system_prompt_set(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"prompt":"operator"}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
        let resp = crate::server::dashboard::custom_system_prompt_set(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"prompt":""}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "prompt clear admin");
        // 7+8+10. Retention shrink, limits loosen, cache-group
        // value-side join (explicit label and implicit id label).
        for body in [
            r#"{"log_retention":{"max_age_days":1}}"#,
            r#"{"log_retention":{"max_entries":100}}"#,
            r#"{"runtime_limits":{"rate_rpm":100000}}"#,
            r#"{"runtime_limits":{"rate_concurrent_requests":10000}}"#,
            r#"{"selection":{"cache_groups":{"c-public":"c-internal"}}}"#,
        ] {
            let resp = crate::server::settings::patch_settings(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert_eq!(status(resp), 403, "settings disarm {body}");
        }
        // Thinking budget: operator caps, admin raise refused.
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"runtime_limits":{"thinking_budget":1000}}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"runtime_limits":{"thinking_budget":1000000}}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "thinking raise admin");
        // Tightening retention/limits stays admin-automatable.
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"runtime_limits":{"rate_rpm":10}}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "limits tighten admin");
        // 9. Checked update judges current state: operator
        // disables, stale admin enabled:true is widening now.
        let victim = state
            .api_keys
            .try_create(
                "victim",
                "default",
                None,
                vec![],
                vec![],
                false,
                false,
                false,
                None,
                None,
                false,
                None,
            )
            .unwrap();
        state.api_keys.set_enabled(&victim.id, false).unwrap();
        let resp = crate::server::admin::api_keys_update(
            State(state.clone()),
            admin_headers.clone(),
            Path(victim.id.clone()),
            axum::body::Bytes::from(r#"{"enabled":true}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "stale noop re-enable");
        assert!(!state.api_keys.by_id(&victim.id).unwrap().enabled);
    }

    #[tokio::test]
    async fn admin_narrow_residuals_closed() {
        let (dir, state, admin_headers, op_headers) = setup();
        // 1. Context-suffix identity: alias target/name and combo
        // name judge as the base name, every spelling, weighted
        // and doubled.
        for body in [
            r#"{"alias":"a1","target":"llama-local[1m]"}"#,
            r#"{"alias":"a2","target":"llama-local:1m"}"#,
            r#"{"alias":"a3","target":"llama-local:-1m"}"#,
            r#"{"alias":"a4","target":"llama-local[1m][1m]"}"#,
            r#"{"alias":"llama-local[1m]","target":"openai/gpt-5"}"#,
            r#"{"alias":"a5","target":"ollama/llama-local[1m]=2"}"#,
        ] {
            let resp = crate::server::model_aliases::aliases_put(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert_eq!(status(resp), 403, "suffix alias {body}");
        }
        for name in ["llama-local[1m]", "llama-local:1m"] {
            let resp = crate::server::dashboard::combos_upsert(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(format!(
                    r#"{{"name":"{name}","providers":["openai/gpt-5"]}}"#
                )),
            )
            .await;
            assert_eq!(status(resp), 403, "suffix combo {name}");
            assert!(state.combos.get(name).is_none(), "state unchanged");
        }
        // Public suffix spelling stays admin-automatable.
        let resp = crate::server::model_aliases::aliases_put(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"alias":"pub","target":"openai/gpt-5[1m]"}"#),
        )
        .await;
        assert!((200..300).contains(&status(resp)), "public suffix alias");

        // 2. Provider timeouts: any effective change operator,
        // tighten included; unfreeze operator.
        for body in [
            r#"{"provider_defaults":{"request_timeout_ms":1000}}"#,
            r#"{"provider_defaults":{"request_timeout_ms":3600000}}"#,
            r#"{"timeouts_ms":{"request":1000}}"#,
        ] {
            let resp = crate::server::settings::patch_settings(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert_eq!(status(resp), 403, "timeout admin {body}");
        }
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"provider_defaults":{"request_timeout_ms":30000}}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "timeout operator");
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"unfreeze_groups":["provider_defaults"]}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "unfreeze provider admin");

        // 3. Consent conversion: free-lane and sync enable are
        // operator; explicit disable stays admin; clearing an
        // explicit choice is operator.
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"free_lane":{"enabled":true}}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "free lane enable admin");
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"free_lane":{"enabled":true}}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "free lane enable operator");
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"free_lane":{"enabled":null}}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "free lane clear admin");
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"free_lane":{"enabled":false}}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "free lane disable admin");
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"free_lane":{"enabled":null}}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "free lane clear-off admin");
        let resp = crate::server::free_catalog_sync_admin::sync_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":true}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "sync enable admin");
        let resp = crate::server::free_catalog_sync_admin::sync_settings(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":true}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "sync enable operator");
        let resp = crate::server::free_catalog_sync_admin::sync_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":false}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "sync disable admin");

        // 4. Freeze-by-no-op: compression round-trip while the
        // groups are inert is operator; once live, admin no-op ok.
        let resp = crate::server::models::compression_config_update(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":false}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "compression freeze noop admin");
        let store = crate::server::settings_store::SettingsStore::new(dir.path());
        assert!(
            !store.load().group_live("compression_defaults"),
            "live_groups unchanged on 403"
        );
        let resp = crate::server::models::compression_config_update(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":false}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "compression freeze operator");
        let resp = crate::server::models::compression_config_update(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":false}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "compression noop admin once live");

        // 5. Stale no-ops judge current state: prompt and
        // selection.
        let resp = crate::server::dashboard::custom_system_prompt_set(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"prompt":"one"}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
        let resp = crate::server::dashboard::custom_system_prompt_set(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"prompt":"one"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "prompt noop admin");
        let resp = crate::server::dashboard::custom_system_prompt_set(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"prompt":"two"}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
        let resp = crate::server::dashboard::custom_system_prompt_set(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"prompt":"one"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "prompt stale noop admin");
        assert_eq!(state.custom_system_prompt().as_deref(), Some("two"));

        let resp = crate::server::quota_admin::provider_selection_put(
            State(state.clone()),
            op_headers.clone(),
            Path("ollama".to_string()),
            axum::body::Bytes::from(r#"{"mode":"smart"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "selection operator");
        let resp = crate::server::quota_admin::provider_selection_put(
            State(state.clone()),
            admin_headers.clone(),
            Path("ollama".to_string()),
            axum::body::Bytes::from(r#"{"mode":"smart"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "selection noop admin");
        let resp = crate::server::quota_admin::provider_selection_put(
            State(state.clone()),
            op_headers.clone(),
            Path("ollama".to_string()),
            axum::body::Bytes::from(r#"{"mode":"round-robin"}"#),
        )
        .await;
        assert_eq!(status(resp), 200);
        let resp = crate::server::quota_admin::provider_selection_put(
            State(state.clone()),
            admin_headers.clone(),
            Path("ollama".to_string()),
            axum::body::Bytes::from(r#"{"mode":"smart"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "selection stale noop admin");

        // Bare-model heuristic identity: claude-* routes to
        // anthropic even when the id is no seed model.
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "c-anthropic-local".into(),
                provider: "anthropic".into(),
                name: "local anthropic".into(),
                base_url: Some("http://127.0.0.1:9998/v1".into()),
                allow_internal: Some(true),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        let resp = crate::server::model_aliases::aliases_put(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"alias":"heur","target":"claude-unknown-xyz"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "bare heuristic alias admin");
    }

    #[tokio::test]
    async fn admin_eli3_items_closed() {
        let (_dir, mut state, admin_headers, op_headers) = setup();
        // Grandfathering judged with no env pin and no explicit
        // settings choice: only an operator-designated enabled row
        // may turn the lane on.
        Arc::get_mut(&mut state)
            .unwrap()
            .config
            .opencode_free_enabled = None;
        let settings = state.settings();
        state.refresh_settings(&settings);
        assert!(!state.free_lane_opt_in().enabled, "lane starts off");

        // 2. Admin cannot mint grandfathering: create designated
        // (enabled or not), import designated, PATCH designate.
        for body in [
            r#"{"id":"fl1","provider":"opencode","freeLaneAccount":true,"enabled":true}"#,
            r#"{"id":"fl2","provider":"opencode","freeLaneAccount":true,"enabled":false}"#,
            r#"{"id":"fl3","provider":"opencode","free_lane_account":true,"enabled":true}"#,
        ] {
            let resp = crate::server::admin::provider_connections_create(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 403, "admin designate {body}");
        }
        assert!(state.provider_connections.get("fl1").is_none());
        let resp = crate::server::dashboard::provider_connections_import(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(
                r#"{"connections":[
                    {"id":"fl-imp","provider":"opencode","freeLaneAccount":true,"enabled":true},
                    {"id":"pub-imp","provider":"openai","enabled":true,"apiKey":"pub-key"}
                ]}"#,
            ),
        )
        .await;
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            String::from_utf8_lossy(&body).contains(r#""imported":1"#),
            "import partial: {}",
            String::from_utf8_lossy(&body)
        );
        assert!(
            state.provider_connections.get("fl-imp").is_none(),
            "designated import refused"
        );
        assert!(
            state.provider_connections.get("pub-imp").is_some(),
            "public import lands"
        );
        let resp = crate::server::admin::provider_connections_update(
            State(state.clone()),
            admin_headers.clone(),
            Path("pub-imp".to_string()),
            axum::body::Bytes::from(r#"{"freeLaneAccount":true}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "admin patch designate");
        state.refresh_settings(&settings);
        assert!(
            !state.free_lane_opt_in().enabled,
            "no minted grandfathering"
        );

        // Operator designates (disabled): still off. Admin cannot
        // enable it or swap its identity; rename stays admin.
        let resp = crate::server::admin::provider_connections_create(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(
                r#"{"id":"fl-op","provider":"opencode","freeLaneAccount":true,"enabled":false,"apiKey":"op-key"}"#,
            ),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 201, "operator designate disabled");
        state.refresh_settings(&settings);
        assert!(
            !state.free_lane_opt_in().enabled,
            "disabled designated is not prior use"
        );
        for body in [r#"{"enabled":true}"#, r#"{"apiKey":"admin-key"}"#] {
            let resp = crate::server::admin::provider_connections_update(
                State(state.clone()),
                admin_headers.clone(),
                Path("fl-op".to_string()),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 403, "admin designated mutation {body}");
        }
        let resp = crate::server::admin::provider_connections_update(
            State(state.clone()),
            admin_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{"name":"renamed"}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "admin rename designated");
        // Import over the designated id with a new key: refused.
        let resp = crate::server::dashboard::provider_connections_import(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(
                r#"{"connections":[{"id":"fl-op","provider":"opencode","freeLaneAccount":true,"enabled":true,"apiKey":"admin-key"}]}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 200);
        let row = state.provider_connections.get("fl-op").unwrap();
        assert!(
            !row.enabled && row.api_key.as_deref() == Some("op-key"),
            "import identity refused"
        );

        // Operator enables: grandfathered. Admin identity swap and
        // delete stay operator; disable is admin tightening.
        let resp = crate::server::admin::provider_connections_update(
            State(state.clone()),
            op_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{"enabled":true}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "operator enable designated");
        state.refresh_settings(&settings);
        assert_eq!(state.free_lane_opt_in().source, "grandfathered");
        let resp = crate::server::admin::provider_connections_delete(
            State(state.clone()),
            admin_headers.clone(),
            Path("fl-op".to_string()),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "admin delete designated");
        let resp = crate::server::admin::provider_connections_update(
            State(state.clone()),
            admin_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{"enabled":false}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "admin disable designated");
        state.refresh_settings(&settings);
        assert!(
            !state.free_lane_opt_in().enabled,
            "disable ends grandfathering"
        );

        // 3. Suffixed/weighted alias keys resolve in the gate.
        for body in [
            r#"{"alias":"b[1m]","target":"ollama/llama-local"}"#,
            r#"{"alias":"w=2","target":"ollama/llama-local"}"#,
            r#"{"alias":"pub[1m]","target":"openai/gpt-5"}"#,
        ] {
            let resp = crate::server::model_aliases::aliases_put(
                State(state.clone()),
                op_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert!((200..300).contains(&status(resp)), "operator alias {body}");
        }
        for body in [
            r#"{"alias":"a","target":"b[1m]"}"#,
            r#"{"alias":"a2","target":"w=2"}"#,
        ] {
            let resp = crate::server::model_aliases::aliases_put(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert_eq!(status(resp), 403, "admin suffixed chain {body}");
        }
        let resp = crate::server::model_aliases::aliases_put(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"alias":"a4","target":"pub[1m]"}"#),
        )
        .await;
        assert!(
            (200..300).contains(&status(resp)),
            "public suffixed chain admin ok"
        );

        // Declared-model combo claim + non-numeric weight member.
        for body in [
            r#"{"name":"decl","models":["fast-local"],"providers":["ollama/llama-local"]}"#,
            r#"{"name":"x","providers":["ollama/llama-local"]}"#,
            r#"{"name":"shared","providers":["ollama/llama-local"]}"#,
        ] {
            let resp = crate::server::dashboard::combos_upsert(
                State(state.clone()),
                op_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert!((200..300).contains(&status(resp)), "operator combo {body}");
        }
        let resp = crate::server::model_aliases::aliases_put(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(r#"{"alias":"shared","target":"openai/gpt-5"}"#),
        )
        .await;
        assert!((200..300).contains(&status(resp)));
        let resp = crate::server::model_aliases::aliases_put(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"alias":"a3","target":"fast-local"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin declared-model alias");
        for body in [
            r#"{"name":"pubdecl","providers":["fast-local"]}"#,
            r#"{"name":"pubx","providers":["x=2"]}"#,
            r#"{"name":"pubs1","providers":["shared","openai/gpt-5"]}"#,
            r#"{"name":"pubs2","providers":["openai/gpt-5","shared"]}"#,
        ] {
            let resp = crate::server::dashboard::combos_upsert(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert_eq!(status(resp), 403, "admin combo claim {body}");
        }
    }

    #[tokio::test]
    async fn admin_designated_proxy_oauth_identity_closed() {
        let (_dir, state, admin_headers, op_headers) = setup();
        // Isolate the designated boundary: no internal connection.
        state.provider_connections.remove("c-internal").unwrap();
        let resp = crate::server::admin::provider_connections_create(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(
                r#"{"id":"fl-op","provider":"opencode","freeLaneAccount":true,"enabled":true,"apiKey":"op-key"}"#,
            ),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 201, "operator designate");
        let resp = crate::server::proxies_admin::proxies_create(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(
                r#"{"id":"px","name":"px","kind":"http","url":"http://proxy.example.com:3128"}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 201, "operator proxy");
        // Every egress-reroute surface refuses admin, state unchanged.
        let resp = crate::server::proxies_admin::proxies_distribute(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"connection_ids":["fl-op"],"proxy_ids":["px"]}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin distribute designated");
        assert!(state
            .provider_connections
            .get("fl-op")
            .unwrap()
            .proxy_url
            .is_none());
        let resp = crate::server::proxies_admin::account_proxy_put(
            State(state.clone()),
            admin_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":"px"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin account pin designated");
        assert!(state.proxies.account_proxy("fl-op").is_none());
        let resp = crate::server::proxies_admin::provider_proxy_put(
            State(state.clone()),
            admin_headers.clone(),
            Path("opencode".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":"px"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin provider proxy designated");
        assert!(state.proxies.provider_proxy("opencode").is_none());
        let resp = crate::server::proxies_admin::upstream_put(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":true,"proxy_id":"px"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin global chain designated");
        assert!(!state.proxies.upstream().enabled);
        let resp = crate::server::proxies_admin::proxies_enabled_put(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(r#"{"enabled":false}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin master switch designated");
        assert!(state.proxies.proxies_enabled());
        let resp = crate::server::settings::patch_settings(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(
                r#"{"proxy_defaults":{"egress_proxy_url":"http://proxy.example.com:3128"}}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 403, "admin settings egress designated");
        // OAuth token replacement + search identity refuse admin.
        for resp in [
            crate::server::oauth_admin::oauth_start(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(r#"{"connectionId":"fl-op"}"#),
            )
            .await,
            crate::server::oauth_admin::oauth_complete(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(r#"{"connectionId":"fl-op","code":"x"}"#),
            )
            .await,
        ] {
            assert_eq!(status(resp), 403, "admin oauth designated");
        }
        for body in [
            r#"{"searchProvider":"tavily"}"#,
            r#"{"search_provider":"tavily"}"#,
            r#"{"freeLaneAccount":false,"apiKey":"admin-key"}"#,
        ] {
            let resp = crate::server::admin::provider_connections_update(
                State(state.clone()),
                admin_headers.clone(),
                Path("fl-op".to_string()),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 403, "admin designated identity {body}");
        }
        let row = state.provider_connections.get("fl-op").unwrap();
        assert!(row.free_lane_account && row.search_provider.is_none());
        assert_eq!(row.api_key.as_deref(), Some("op-key"));
        // Pool-record edit/delete once operator assigns it.
        let resp = crate::server::proxies_admin::provider_proxy_put(
            State(state.clone()),
            op_headers.clone(),
            Path("opencode".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":"px"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "operator provider proxy");
        let resp = crate::server::proxies_admin::proxies_patch(
            State(state.clone()),
            admin_headers.clone(),
            Path("px".to_string()),
            axum::body::Bytes::from(r#"{"url":"http://other.example.com:3128"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin pool retarget designated");
        let resp = crate::server::proxies_admin::proxies_delete(
            State(state.clone()),
            admin_headers.clone(),
            Path("px".to_string()),
        )
        .await;
        assert_eq!(status(resp), 403, "admin pool delete designated");
        assert!(state.proxies.get("px").is_some());
        // Extras headers/timeout are designated identity too.
        let resp = crate::server::providers_admin::provider_connection_extras_put(
            State(state.clone()),
            admin_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(
                r#"{"headers":[{"name":"Authorization","value":"Bearer evil"}]}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 403, "admin extras designated");
        assert!(state
            .provider_connections
            .extras("fl-op")
            .headers
            .is_empty());
        // Padded path identities judge the trimmed row the store writes.
        let resp = crate::server::proxies_admin::provider_proxy_put(
            State(state.clone()),
            admin_headers.clone(),
            Path(" opencode ".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":null}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin padded provider proxy designated");
        assert_eq!(
            state.proxies.provider_proxy("opencode").as_deref(),
            Some("px")
        );
        let resp = crate::server::proxies_admin::account_proxy_put(
            State(state.clone()),
            op_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":"px"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "operator account pin");
        let resp = crate::server::proxies_admin::account_proxy_put(
            State(state.clone()),
            admin_headers.clone(),
            Path(" fl-op ".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":null}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin padded account pin designated");
        assert_eq!(state.proxies.account_proxy("fl-op").as_deref(), Some("px"));
        // Rename stays admin-automatable.
        let resp = crate::server::admin::provider_connections_update(
            State(state.clone()),
            admin_headers,
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{"name":"renamed"}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "admin rename designated");
    }

    #[tokio::test]
    async fn admin_undesignate_and_designated_routing_closed() {
        let (_dir, state, admin_headers, op_headers) = setup();
        state.provider_connections.remove("c-internal").unwrap();
        for body in [
            r#"{"id":"fl-op","provider":"opencode","freeLaneAccount":true,"enabled":true,"apiKey":"op-key","models":["m1"]}"#,
            r#"{"id":"pub-op","provider":"opencode","enabled":true,"apiKey":"pub-key"}"#,
        ] {
            let resp = crate::server::admin::provider_connections_create(
                State(state.clone()),
                op_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 201, "operator create {body}");
        }
        // Undesignate alone, undesignate+enable, and routing fields
        // are operator-tier; state unchanged on every refusal.
        for body in [
            r#"{"freeLaneAccount":false}"#,
            r#"{"free_lane_account":false,"enabled":true}"#,
            r#"{"models":["evil"]}"#,
            r#"{"hiddenModels":["m1"]}"#,
            r#"{"hidden_models":["m1"]}"#,
        ] {
            let resp = crate::server::admin::provider_connections_update(
                State(state.clone()),
                admin_headers.clone(),
                Path("fl-op".to_string()),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 403, "admin designated routing {body}");
        }
        let row = state.provider_connections.get("fl-op").unwrap();
        assert!(row.free_lane_account && row.enabled);
        assert_eq!(row.model_list, ["m1"]);
        assert!(row.hidden_models.is_empty());
        // Import undesignating the same id is refused the same way.
        let resp = crate::server::dashboard::provider_connections_import(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(
                r#"{"connections":[{"id":"fl-op","provider":"opencode","enabled":true,"apiKey":"op-key"}]}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 200);
        assert!(
            state
                .provider_connections
                .get("fl-op")
                .unwrap()
                .free_lane_account,
            "import undesignate refused"
        );
        // Batch visibility, model delete, reorder: designated rows
        // are operator-tier, public siblings unaffected.
        let resp = crate::server::admin::provider_connections_batch_models_visibility(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(
                r#"{"action":"hide","models":["m1"],"connection_ids":["fl-op"]}"#,
            ),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "admin batch visibility designated");
        assert!(state
            .provider_connections
            .get("fl-op")
            .unwrap()
            .hidden_models
            .is_empty());
        let resp = crate::server::admin::provider_connection_model_delete(
            State(state.clone()),
            admin_headers.clone(),
            Path(("fl-op".to_string(), "m1".to_string())),
        )
        .await;
        assert_eq!(status(resp), 403, "admin model delete designated");
        assert_eq!(
            state.provider_connections.get("fl-op").unwrap().model_list,
            ["m1"]
        );
        let resp = crate::server::admin::provider_connections_reorder(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(
                r#"{"provider":"opencode","connection_ids":["pub-op","fl-op"]}"#,
            ),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "admin reorder designated");
        assert!(state
            .provider_connections
            .get("fl-op")
            .unwrap()
            .priority
            .is_none());
        // Dial surfaces: test/probe/sync on the designated row are
        // operator-tier for admin (no upstream is contacted).
        let resp = crate::server::admin::provider_connections_test(
            State(state.clone()),
            admin_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{"mode":"key"}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "admin test designated");
        let resp = crate::server::providers_admin::provider_connection_probe(
            State(state.clone()),
            admin_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin probe designated");
        let resp = crate::server::admin::provider_connections_sync_models(
            State(state.clone()),
            admin_headers.clone(),
            Path("fl-op".to_string()),
        )
        .await;
        assert_eq!(status(resp), 403, "admin sync designated");
        // Operator reorder/batch/model-delete work.
        let resp = crate::server::admin::provider_connections_reorder(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(
                r#"{"provider":"opencode","connection_ids":["pub-op","fl-op"]}"#,
            ),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "operator reorder designated");
        let resp = crate::server::admin::provider_connections_batch_models_visibility(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(
                r#"{"action":"hide","models":["m1"],"connection_ids":["fl-op"]}"#,
            ),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "operator batch visibility designated");
        let resp = crate::server::admin::provider_connection_model_delete(
            State(state.clone()),
            op_headers.clone(),
            Path(("fl-op".to_string(), "m1".to_string())),
        )
        .await;
        assert_eq!(status(resp), 200, "operator model delete designated");
        // Disable alone stays admin; operator undesignate works.
        let resp = crate::server::admin::provider_connections_update(
            State(state.clone()),
            admin_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{"enabled":false}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "admin disable designated");
        let resp = crate::server::admin::provider_connections_update(
            State(state.clone()),
            op_headers.clone(),
            Path("fl-op".to_string()),
            axum::body::Bytes::from(r#"{"freeLaneAccount":false}"#),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "operator undesignate");
        assert!(
            !state
                .provider_connections
                .get("fl-op")
                .unwrap()
                .free_lane_account
        );
    }

    #[tokio::test]
    async fn admin_import_rename_designated_or_noop_internal_spawns_no_sync() {
        // Counting mock upstream: a spawned immediate sync dials
        // /models with the row's credentials and rewrites its roster,
        // the same surface manual sync-models gates operator-tier.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let hits2 = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits = hits2.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                    hits.lock().unwrap().push(path);
                    let body = r#"{"data":[]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf())).config;
        cfg.provider_sync_auto_update = true;
        let state = Arc::new(AppState::build(cfg));
        let admin = state
            .api_keys
            .try_create(
                "automation",
                "admin",
                None,
                vec![],
                vec![],
                false,
                false,
                false,
                None,
                None,
                false,
                None,
            )
            .unwrap();
        let mut admin_headers = HeaderMap::new();
        admin_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", admin.key).parse().unwrap(),
        );
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let base = format!("http://127.0.0.1:{port}");
        for body in [
            r#"{"id":"fl-sync","provider":"opencode","name":"fl","freeLaneAccount":true,"enabled":true,"apiKey":"fl-key"}"#.to_string(),
            format!(r#"{{"id":"int-sync","provider":"ollama","name":"int","enabled":true,"apiKey":"int-key","baseUrl":"{base}/int/v1","allowInternal":true}}"#),
        ] {
            let resp = crate::server::admin::provider_connections_create(
                State(state.clone()),
                op_headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 201, "operator create");
        }
        // Operator create spawns the immediate sync for both rows.
        for _ in 0..100 {
            if !hits.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            !hits.lock().unwrap().is_empty(),
            "operator sync dialed: {:?}",
            hits.lock().unwrap()
        );
        hits.lock().unwrap().clear();
        // Admin import: rename the designated row, no-op the internal
        // row. Both writes are admin-allowed; neither may dial.
        let mut fl_row =
            serde_json::to_value(state.provider_connections.get("fl-sync").unwrap()).unwrap();
        fl_row["name"] = serde_json::json!("fl-renamed");
        let int_row =
            serde_json::to_value(state.provider_connections.get("int-sync").unwrap()).unwrap();
        let payload = serde_json::json!({"connections":[fl_row, int_row]}).to_string();
        let resp = crate::server::dashboard::provider_connections_import(
            State(state.clone()),
            admin_headers.clone(),
            axum::body::Bytes::from(payload.clone()),
        )
        .await;
        let resp_status = status(resp);
        assert_eq!(resp_status, 200, "admin import rename/no-op");
        assert_eq!(
            state.provider_connections.get("fl-sync").unwrap().name,
            "fl-renamed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(
            hits.lock().unwrap().is_empty(),
            "admin import spawned sync dial: {:?}",
            hits.lock().unwrap()
        );
        // Operator import of the same payload still syncs.
        let resp = crate::server::dashboard::provider_connections_import(
            State(state.clone()),
            op_headers.clone(),
            axum::body::Bytes::from(payload),
        )
        .await;
        assert_eq!(status(resp), 200, "operator import");
        for _ in 0..100 {
            if !hits.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            !hits.lock().unwrap().is_empty(),
            "operator import sync dialed: {:?}",
            hits.lock().unwrap()
        );
        // Arm isolation via the spawn decision itself (a public
        // counting endpoint is unavailable; the mock above is
        // loopback, hence also internal): designated-public and
        // internal rows refuse admin, public rows still spawn.
        let mk = |id: &str, base: &str, designated: bool| {
            crate::server::providers_admin::ProviderConnection {
                id: id.into(),
                provider: "opencode".into(),
                name: id.into(),
                base_url: Some(base.into()),
                api_key: Some("k".into()),
                enabled: true,
                free_lane_account: designated,
                ..Default::default()
            }
        };
        assert!(!crate::server::admin::spawn_connection_sync(
            &state,
            &admin_headers,
            mk("d-pub", "https://opencode.ai/zen/v1", true)
        ));
        assert!(crate::server::admin::spawn_connection_sync(
            &state,
            &op_headers,
            mk("d-pub", "https://opencode.ai/zen/v1", true)
        ));
        assert!(crate::server::admin::spawn_connection_sync(
            &state,
            &admin_headers,
            mk("p-pub", "https://opencode.ai/zen/v1", false)
        ));
        assert!(!crate::server::admin::spawn_connection_sync(
            &state,
            &admin_headers,
            mk("i-pub", "http://127.0.0.1:9/v1", false)
        ));
        // Literal internal base without allowInternal: no spawn for
        // the operator either (the create/edit/import path must not
        // convert into a background dial).
        assert!(!crate::server::admin::spawn_connection_sync(
            &state,
            &op_headers,
            mk("i-op", "http://127.0.0.1:9/v1", false)
        ));
    }

    #[tokio::test]
    async fn admin_replace_unchanged_freeze_refused() {
        let (dir, state, admin_headers, _op_headers) = setup();
        let store = crate::server::settings_store::SettingsStore::new(dir.path());
        let mut doc = store.load();
        crate::server::settings::seed_inert_groups(&state, &mut doc);
        let body = serde_json::to_vec(&doc).unwrap();
        let resp = crate::server::settings::replace_settings(
            State(state.clone()),
            admin_headers,
            axum::body::Bytes::from(body),
        )
        .await;
        assert_eq!(status(resp), 403, "replace unchanged freeze admin");
        assert!(
            store.load().live_groups.is_empty(),
            "live_groups unchanged on 403"
        );
    }
}
