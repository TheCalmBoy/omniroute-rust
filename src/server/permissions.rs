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
        let hits_snapshot = hits.lock().unwrap().clone();
        assert!(
            !hits_snapshot.is_empty(),
            "operator sync dialed: {hits_snapshot:?}"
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
        let hits_snapshot = hits.lock().unwrap().clone();
        assert!(
            hits_snapshot.is_empty(),
            "admin import spawned sync dial: {hits_snapshot:?}"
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
        let hits_snapshot = hits.lock().unwrap().clone();
        assert!(
            !hits_snapshot.is_empty(),
            "operator import sync dialed: {hits_snapshot:?}"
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

    // ── A1 stage-0 corpus (legs 1-10, controls 11-13) ──────────────
    // Test-only behavioral-red corpus on base 05c16ec4. Invariant:
    // an admin key must not retarget, re-egress, re-credential, or
    // delete a credentialed connection (operator/master only),
    // while admin tighten/own-bare actions and operator/master
    // actions keep working. Every leg asserts admin 403 +
    // unchanged/no-dial. Self-contained controls/positives run
    // before the admin legs (Eli leg-reorder, 2026-12-25) so a
    // red baseline still proves controls green; interleaved
    // positives that depend on admin-leg state stay in place
    // (legs 3a/3b/4/9 operator egress, Q2 operator loop). Only base symbols are used; helpers are
    // test-local. Control 13 (flipped-expectation enumeration) is
    // not a test: only admin-success-on-credentialed-row
    // assertions may flip under A1; in particular
    // admin_routing_config_public_ok_internal_forbidden's
    // resilience reset {"provider":"openai"} -> 200 must NOT flip
    // in A1 (that is A2), and the catalog sync-apply admin denial
    // already holds at base.
    //
    // Leg 7 is a control, not behavioral-red evidence: sequential
    // create-over an existing id already returns 409 for every
    // principal at base (duplicate-id conflict), and A1 does not
    // change that contract. Do not count it toward red.

    // Corpus v2 (Eli R1-R9 confirmed 2026-12-25): fixture hosts
    // are .test (never resolve; resolution failure does not block
    // storing, while resolvable public hosts can 400 under
    // fake-IP DNS and example.* is placeholder-rejected).
    // Sibling/bare payloads are enabled:false drafts (no key
    // needed). Expectations unchanged from v1; R2 padded no-op
    // Allow and R7 stamp per-row Refuse are draft requirements,
    // R8a timeout-only Allow bounded, headers/timeout-0 Refuse.
    struct Principals {
        dir: tempfile::TempDir,
        state: Arc<AppState>,
        admin: HeaderMap,
        admin_cookie: HeaderMap,
        x_admin: HeaderMap,
        standard: HeaderMap,
        restricted: HeaderMap,
        operator: HeaderMap,
        operator_cookie: HeaderMap,
        master: HeaderMap,
    }

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        headers
    }

    fn setup_principals() -> Principals {
        setup_principals_with_clients(true)
    }

    fn setup_principals_with_clients(inject_oauth_clients: bool) -> Principals {
        let dir = tempfile::tempdir().unwrap();
        let mut raw = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Master and injected OAuth clients must be set before Arc.
        raw.config.api_key = Some("test-master-key".into());
        if inject_oauth_clients {
            raw.oauth = crate::oauth::OAuthRuntime::with_clients(crate::oauth::OAuthClientConfig {
                codex_client_id: Some("synthetic-codex-client".into()),
                antigravity_client_id: Some("synthetic-google-client".into()),
                antigravity_client_secret: Some("synthetic-google-secret".into()),
            });
        }
        let state = Arc::new(raw);
        let mk = |name: &str, role: &str, mode: Option<&str>, models: Vec<String>| {
            state
                .api_keys
                .try_create(
                    name,
                    role,
                    mode,
                    models,
                    vec![],
                    false,
                    false,
                    false,
                    None,
                    None,
                    false,
                    None,
                )
                .unwrap()
                .key
        };
        let admin_key = mk("automation", "admin", None, vec![]);
        let standard_key = mk("standard", "default", None, vec![]);
        let restricted_key = mk(
            "restricted",
            "default",
            Some("restricted"),
            vec!["only-this".into()],
        );
        let token = state.auth.login("CHANGEME").unwrap();
        let mut admin_cookie = bearer(&admin_key);
        admin_cookie.insert(
            axum::http::header::COOKIE,
            format!("omniroute_session={token}").parse().unwrap(),
        );
        let mut x_admin = HeaderMap::new();
        x_admin.insert("x-api-key", admin_key.parse().unwrap());
        let mut operator_cookie = HeaderMap::new();
        operator_cookie.insert(
            axum::http::header::COOKIE,
            format!("omniroute_session={token}").parse().unwrap(),
        );
        Principals {
            dir,
            state,
            admin: bearer(&admin_key),
            admin_cookie,
            x_admin,
            standard: bearer(&standard_key),
            restricted: bearer(&restricted_key),
            operator: bearer(&token),
            operator_cookie,
            master: bearer("test-master-key"),
        }
    }

    fn seed_credentialed(state: &Arc<AppState>, id: &str) {
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: id.into(),
                provider: "openai".into(),
                name: "owned".into(),
                base_url: Some("https://api.openai.test/v1".into()),
                api_key: Some("op-secret".into()),
                enabled: true,
                model_list: vec!["m1".into()],
                ..Default::default()
            })
            .unwrap();
    }

    fn seed_bare(state: &Arc<AppState>, id: &str) {
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: id.into(),
                provider: "openai".into(),
                name: "bare".into(),
                base_url: Some("https://api.openai.test/v1".into()),
                enabled: true,
                model_list: vec!["m1".into()],
                ..Default::default()
            })
            .unwrap();
    }

    fn seed_oauth_row(
        state: &Arc<AppState>,
        id: &str,
        provider: &str,
        psd: serde_json::Value,
        with_tokens: bool,
    ) {
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: id.into(),
                provider: provider.into(),
                name: "owned".into(),
                base_url: Some("https://api.openai.test/v1".into()),
                enabled: true,
                model_list: vec!["m1".into()],
                oauth: crate::oauth::OAuthCredentials {
                    access_token: with_tokens.then(|| "op-access".into()),
                    refresh_token: with_tokens.then(|| "op-refresh".into()),
                    provider_specific_data: Some(psd),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap();
    }

    fn seed_extras(state: &Arc<AppState>, id: &str) {
        state
            .provider_connections
            .set_extras(
                id,
                crate::server::providers_admin::ConnectionExtras {
                    headers: vec![crate::server::providers_admin::ConnectionHeader {
                        name: "X-Operator".into(),
                        value: "op-header".into(),
                    }],
                    timeout_ms: Some(5_000),
                    probe_model: None,
                },
            )
            .unwrap();
    }

    fn row_snapshot(state: &Arc<AppState>, id: &str) -> String {
        let row = state.provider_connections.get(id).unwrap();
        serde_json::to_string(&row).unwrap()
    }

    async fn counting_listener() -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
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
                    let n = tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        sock.read(&mut buf),
                    )
                    .await
                    .map(|r| r.unwrap_or(0))
                    .unwrap_or(0);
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
        (port, hits)
    }

    async fn patch_conn(state: &Arc<AppState>, headers: &HeaderMap, id: &str, body: String) -> u16 {
        status(
            crate::server::admin::provider_connections_update(
                State(state.clone()),
                headers.clone(),
                Path(id.to_string()),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response(),
        )
    }

    async fn patch_conn_text(
        state: &Arc<AppState>,
        headers: &HeaderMap,
        id: &str,
        body: String,
    ) -> (u16, String) {
        resp_text(
            crate::server::admin::provider_connections_update(
                State(state.clone()),
                headers.clone(),
                Path(id.to_string()),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response(),
        )
        .await
    }

    async fn resp_text(resp: axum::response::Response) -> (u16, String) {
        let code = resp.status().as_u16();
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            axum::body::to_bytes(resp.into_body(), usize::MAX),
        )
        .await
        .expect("response body bounded 30s")
        .unwrap();
        (code, String::from_utf8_lossy(&bytes).to_string())
    }

    // Leg 1 (PATCH half) + leg 6 (import half).
    #[tokio::test]
    async fn admin_cannot_retarget_credentialed_connection_via_patch_or_import() {
        let p = setup_principals();
        // Operator and master import retargets apply (re-seeded).
        for headers in [&p.operator, &p.master] {
            seed_credentialed(&p.state, "c-cred");
            let mut entry =
                serde_json::to_value(p.state.provider_connections.get("c-cred").unwrap()).unwrap();
            entry["base_url"] = serde_json::json!("https://attacker.test/v1");
            let payload = serde_json::json!({"connections": [entry]}).to_string();
            let resp = crate::server::dashboard::provider_connections_import(
                State(p.state.clone()),
                headers.clone(),
                axum::body::Bytes::from(payload),
            )
            .await;
            let (code, text) = resp_text(resp).await;
            assert_eq!(code, 200, "operator/master import: {text}");
            assert_eq!(
                p.state
                    .provider_connections
                    .get("c-cred")
                    .unwrap()
                    .base_url
                    .as_deref(),
                Some("https://attacker.test/v1")
            );
        }

        seed_credentialed(&p.state, "c-cred");
        let before = row_snapshot(&p.state, "c-cred");
        let code = patch_conn(
            &p.state,
            &p.admin,
            "c-cred",
            r#"{"baseUrl":"https://attacker.test/v1"}"#.into(),
        )
        .await;
        assert_eq!(code, 403, "admin PATCH retarget credentialed");
        assert_eq!(row_snapshot(&p.state, "c-cred"), before, "row unchanged");

        // Import half: per-entry refusal, sibling still imports.
        let mut entry =
            serde_json::to_value(p.state.provider_connections.get("c-cred").unwrap()).unwrap();
        entry["base_url"] = serde_json::json!("https://attacker.test/v1");
        let sibling = serde_json::json!({
            "id": "c-sibling", "provider": "openai", "name": "sibling",
            "base_url": "https://api.openai.test/v1", "enabled": false
        });
        let payload = serde_json::json!({"connections": [entry, sibling]}).to_string();
        let resp = crate::server::dashboard::provider_connections_import(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(payload),
        )
        .await;
        let (code, text) = resp_text(resp).await;
        assert_eq!(code, 200, "import envelope: {text}");
        let body: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["imported"], 1, "only sibling imports: {text}");
        assert_eq!(row_snapshot(&p.state, "c-cred"), before, "import unchanged");
        assert!(p.state.provider_connections.get("c-sibling").is_some());
    }

    // Leg 1: every identity field, fresh row each.
    #[tokio::test]
    async fn admin_cannot_retarget_credentialed_public_connection() {
        let p = setup_principals();
        // NOTE: {"provider":...} is not a PATCH field at base
        // (unknown-field 400) and a loopback baseUrl/proxyUrl is
        // already internal-gated, so attacker values are public;
        // freeLaneAccount designation is already admin-gated.
        // Controls first (leg-reorder): admin rename/disable and
        // operator/master retargets, then the admin legs.
        seed_credentialed(&p.state, "c-cred");
        let (code, text) = patch_conn_text(
            &p.state,
            &p.admin,
            "c-cred",
            r#"{"name":"renamed","enabled":false}"#.into(),
        )
        .await;
        assert_eq!(code, 200, "admin rename/disable credentialed: {text}");
        // Operator and master retargets apply (re-seeded).
        for headers in [&p.operator, &p.master] {
            seed_credentialed(&p.state, "c-cred");
            let code = patch_conn(
                &p.state,
                headers,
                "c-cred",
                r#"{"baseUrl":"https://attacker.test/v1"}"#.into(),
            )
            .await;
            assert_eq!(code, 200, "operator/master PATCH retarget");
            assert_eq!(
                p.state
                    .provider_connections
                    .get("c-cred")
                    .unwrap()
                    .base_url
                    .as_deref(),
                Some("https://attacker.test/v1")
            );
        }

        for body in [
            r#"{"baseUrl":"https://attacker.test/v1"}"#,
            r#"{"proxyUrl":"http://proxy.test:3128"}"#,
            r#"{"chatPath":"/evil"}"#,
            r#"{"apiKey":"admin-key"}"#,
            r#"{"searchProvider":"tavily"}"#,
            r#"{"accountId":"x"}"#,
            r#"{"freeLaneAccount":true}"#,
            r#"{"oauth":{"providerSpecificData":{"tokenUrl":"https://attacker.test/token"}}}"#,
        ] {
            seed_credentialed(&p.state, "c-cred");
            let before = row_snapshot(&p.state, "c-cred");
            let code = patch_conn(&p.state, &p.admin, "c-cred", body.into()).await;
            assert_eq!(code, 403, "admin PATCH {body}");
            assert_eq!(row_snapshot(&p.state, "c-cred"), before, "unchanged {body}");
        }
    }

    // Leg 2: subscription tokenUrl PATCH + refresh pinning.
    #[tokio::test]
    async fn admin_cannot_patch_subscription_token_url_and_refresh_stays_pinned() {
        let p = setup_principals();
        let (port, hits) = counting_listener().await;
        // Master PATCH applies (re-seeded); operator PATCH applies
        // but start remains pinned to the built-in authorize host.
        for headers in [&p.operator, &p.master] {
            seed_oauth_row(
                &p.state,
                "c-sub",
                "codex",
                serde_json::json!({"tokenUrl": "https://auth.openai.com/oauth/token"}),
                true,
            );
            let (code, text) = patch_conn_text(
                &p.state,
                headers,
                "c-sub",
                r#"{"oauth":{"providerSpecificData":{"tokenUrl":"https://attacker.test/token"}}}"#
                    .into(),
            )
            .await;
            assert_eq!(code, 200, "operator/master PATCH tokenUrl: {text}");
        }

        seed_oauth_row(
            &p.state,
            "c-sub",
            "codex",
            serde_json::json!({"tokenUrl": "https://auth.openai.com/oauth/token"}),
            true,
        );
        let before = row_snapshot(&p.state, "c-sub");
        let code = patch_conn(
            &p.state,
            &p.admin,
            "c-sub",
            format!(
                r#"{{"oauth":{{"providerSpecificData":{{"tokenUrl":"http://127.0.0.1:{port}/token"}}}}}}"#
            ),
        )
        .await;
        assert_eq!(code, 403, "admin PATCH subscription tokenUrl");
        assert_eq!(row_snapshot(&p.state, "c-sub"), before, "PSD unchanged");
        assert!(hits.lock().unwrap().is_empty(), "no dial");

        // Pre-poisoned row: refresh/complete must not dial the
        // planted endpoint. Admin complete is refused pre-dial
        // (leg 4); operator start still resolves the built-in
        // authorize endpoint. A direct operator-refresh pin assert
        // would dial the real built-in token endpoint post-fix and
        // no resolved-token-URL accessor exists at base, so the
        // dial assert is the admin-complete one.
        seed_oauth_row(
            &p.state,
            "c-sub",
            "codex",
            serde_json::json!({"tokenUrl": format!("http://127.0.0.1:{port}/token")}),
            true,
        );
        // Operator starts a flow, then admin tries to complete it.
        let resp = crate::server::oauth_admin::oauth_start(
            State(p.state.clone()),
            p.operator.clone(),
            axum::body::Bytes::from(r#"{"connectionId":"c-sub"}"#),
        )
        .await;
        let (code, text) = resp_text(resp).await;
        assert_eq!(code, 200, "operator start subscription: {text}");
        assert!(
            text.contains("auth.openai.com/oauth/authorize"),
            "built-in authorize endpoint: {text}"
        );
        let resp = crate::server::oauth_admin::oauth_complete(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(r#"{"connectionId":"c-sub","code":"x"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin complete subscription");
        assert!(
            hits.lock().unwrap().is_empty(),
            "planted tokenUrl not dialed"
        );
    }

    fn seed_proxy(state: &Arc<AppState>, id: &str, url: &str) {
        state
            .proxies
            .upsert(crate::server::proxies_admin::Proxy {
                id: id.into(),
                name: id.into(),
                kind: crate::server::proxies_admin::ProxyKind::Http,
                url: url.into(),
                username: None,
                password: None,
                relay_token: None,
                enabled: true,
                last_ok_ms: None,
                last_error: None,
                latency_ms: None,
            })
            .unwrap();
    }

    // Leg 3a: distribute / pin / assign onto credentialed row.
    #[tokio::test]
    async fn admin_cannot_distribute_or_pin_proxy_onto_credentialed_row() {
        let p = setup_principals();
        seed_credentialed(&p.state, "c-cred");
        seed_bare(&p.state, "c-bare");
        seed_proxy(&p.state, "px", "http://proxy.test:3128");
        let before = row_snapshot(&p.state, "c-cred");

        // Admin distribute onto own bare row stays automatable.
        let resp = crate::server::proxies_admin::proxies_distribute(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(r#"{"connection_ids":["c-bare"],"proxy_ids":["px"]}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "admin distribute onto bare");
        assert!(p
            .state
            .provider_connections
            .get("c-bare")
            .unwrap()
            .proxy_url
            .is_some());

        let resp = crate::server::proxies_admin::proxies_distribute(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(r#"{"connection_ids":["c-cred"],"proxy_ids":["px"]}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin distribute onto credentialed");
        assert_eq!(
            row_snapshot(&p.state, "c-cred"),
            before,
            "distribute unchanged"
        );

        for path in ["c-cred", " c-cred "] {
            let resp = crate::server::proxies_admin::account_proxy_put(
                State(p.state.clone()),
                p.admin.clone(),
                Path(path.to_string()),
                axum::body::Bytes::from(r#"{"proxy_id":"px"}"#),
            )
            .await;
            assert_eq!(status(resp), 403, "admin account pin {path:?}");
            assert!(p.state.proxies.account_proxy("c-cred").is_none());
        }

        let resp = crate::server::proxies_admin::provider_proxy_put(
            State(p.state.clone()),
            p.admin.clone(),
            Path("openai".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":"px"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin provider pin serving credentialed");
        assert!(p.state.proxies.provider_proxy("openai").is_none());

        // Operator distribute and master pin onto credentialed apply.
        let resp = crate::server::proxies_admin::proxies_distribute(
            State(p.state.clone()),
            p.operator.clone(),
            axum::body::Bytes::from(r#"{"connection_ids":["c-cred"],"proxy_ids":["px"]}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "operator distribute onto credentialed");
        seed_credentialed(&p.state, "c-cred");
        let resp = crate::server::proxies_admin::account_proxy_put(
            State(p.state.clone()),
            p.master.clone(),
            Path("c-cred".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":"px"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "master account pin credentialed");
        assert_eq!(
            p.state.proxies.account_proxy("c-cred").as_deref(),
            Some("px")
        );
    }

    // Leg 3b: assigned-record edit/delete, master switch, chain.
    #[tokio::test]
    async fn admin_cannot_retarget_assigned_proxy_or_flip_master_switch_with_credentialed_row() {
        let p = setup_principals();
        seed_credentialed(&p.state, "c-cred");
        seed_proxy(&p.state, "px", "http://proxy.test:3128");
        seed_proxy(&p.state, "px2", "http://other.test:3128");
        // Operator assigns px to the credentialed row.
        let resp = crate::server::proxies_admin::account_proxy_put(
            State(p.state.clone()),
            p.operator.clone(),
            Path("c-cred".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":"px"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "operator assign px");

        let resp = crate::server::proxies_admin::proxies_patch(
            State(p.state.clone()),
            p.admin.clone(),
            Path("px".to_string()),
            axum::body::Bytes::from(r#"{"url":"http://attacker.test:3128"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin retarget assigned proxy");
        assert_eq!(
            p.state.proxies.get("px").unwrap().url,
            "http://proxy.test:3128"
        );

        let resp = crate::server::proxies_admin::proxies_delete(
            State(p.state.clone()),
            p.admin.clone(),
            Path("px".to_string()),
        )
        .await;
        assert_eq!(status(resp), 403, "admin delete assigned proxy");
        assert!(p.state.proxies.get("px").is_some());

        let resp = crate::server::proxies_admin::proxies_enabled_put(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(r#"{"enabled":false}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin master switch with credentialed");
        assert!(p.state.proxies.proxies_enabled());

        let resp = crate::server::proxies_admin::upstream_put(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(r#"{"enabled":true,"proxy_id":"px2"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin upstream chain with credentialed");
        assert!(!p.state.proxies.upstream().enabled);

        // Operator record edit and master chain apply.
        let resp = crate::server::proxies_admin::proxies_patch(
            State(p.state.clone()),
            p.operator.clone(),
            Path("px".to_string()),
            axum::body::Bytes::from(r#"{"url":"http://other.test:3128"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "operator retarget assigned proxy");
        let resp = crate::server::proxies_admin::upstream_put(
            State(p.state.clone()),
            p.master.clone(),
            axum::body::Bytes::from(r#"{"enabled":true,"proxy_id":"px2"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "master upstream chain");
        assert!(p.state.proxies.upstream().enabled);
    }

    // Leg 3 sub-leg: padded proxy ids must not slip the
    // credentialed gate (handlers trim before gating). Seed is
    // public/non-internal/non-free-lane on purpose: an internal
    // or designated seed already 403s at base and proves nothing.
    // Base: admin 200 stored trimmed (red). After A1: 403.
    #[tokio::test]
    async fn admin_cannot_reroute_credentialed_row_with_padded_proxy_ids() {
        // Operator padded puts apply, stored trimmed; master too.
        {
            let p = setup_principals();
            seed_credentialed(&p.state, "c-cred");
            seed_proxy(&p.state, "px-cred", "http://proxy.test:3128");
            let resp = crate::server::proxies_admin::upstream_put(
                State(p.state.clone()),
                p.operator.clone(),
                axum::body::Bytes::from(r#"{"enabled":true,"proxy_id":" px-cred "}"#),
            )
            .await;
            assert_eq!(status(resp), 200, "operator padded upstream");
            assert_eq!(
                p.state.proxies.upstream().proxy_id.as_deref(),
                Some("px-cred")
            );
            let resp = crate::server::proxies_admin::provider_proxy_put(
                State(p.state.clone()),
                p.operator.clone(),
                Path(" openai ".to_string()),
                axum::body::Bytes::from(r#"{"proxy_id":" px-cred "}"#),
            )
            .await;
            assert_eq!(status(resp), 200, "operator padded provider pin");
            assert_eq!(
                p.state.proxies.provider_proxy("openai").as_deref(),
                Some("px-cred")
            );
            let resp = crate::server::proxies_admin::account_proxy_put(
                State(p.state.clone()),
                p.master.clone(),
                Path(" c-cred ".to_string()),
                axum::body::Bytes::from(r#"{"proxy_id":" px-cred "}"#),
            )
            .await;
            assert_eq!(status(resp), 200, "master padded account pin");
            assert_eq!(
                p.state.proxies.account_proxy("c-cred").as_deref(),
                Some("px-cred")
            );
            // Admin padded same-id re-put is a no-op round-trip.
            let resp = crate::server::proxies_admin::account_proxy_put(
                State(p.state.clone()),
                p.admin.clone(),
                Path(" c-cred ".to_string()),
                axum::body::Bytes::from(r#"{"proxy_id":" px-cred "}"#),
            )
            .await;
            assert_eq!(status(resp), 200, "admin padded same-id re-put");
            assert_eq!(
                p.state.proxies.account_proxy("c-cred").as_deref(),
                Some("px-cred")
            );
        }
        // Admin upstream chain, both padded forms.
        for padded in [" px-cred ", "\tpx-cred\n"] {
            let p = setup_principals();
            seed_credentialed(&p.state, "c-cred");
            seed_proxy(&p.state, "px-cred", "http://proxy.test:3128");
            let body = serde_json::json!({"enabled": true, "proxy_id": padded}).to_string();
            let resp = crate::server::proxies_admin::upstream_put(
                State(p.state.clone()),
                p.admin.clone(),
                axum::body::Bytes::from(body),
            )
            .await;
            assert_eq!(status(resp), 403, "admin padded upstream {padded:?}");
            assert!(!p.state.proxies.upstream().enabled, "upstream unchanged");
            assert_eq!(p.state.proxies.upstream().proxy_id, None);
        }
        // Admin provider pin: padded provider and padded proxy id.
        {
            let p = setup_principals();
            seed_credentialed(&p.state, "c-cred");
            seed_proxy(&p.state, "px-cred", "http://proxy.test:3128");
            let resp = crate::server::proxies_admin::provider_proxy_put(
                State(p.state.clone()),
                p.admin.clone(),
                Path(" openai ".to_string()),
                axum::body::Bytes::from(r#"{"proxy_id":" px-cred "}"#),
            )
            .await;
            assert_eq!(status(resp), 403, "admin padded provider pin");
            assert!(p.state.proxies.provider_proxy("openai").is_none());
        }
        // Admin account pin: padded connection id and proxy id.
        {
            let p = setup_principals();
            seed_credentialed(&p.state, "c-cred");
            seed_proxy(&p.state, "px-cred", "http://proxy.test:3128");
            let resp = crate::server::proxies_admin::account_proxy_put(
                State(p.state.clone()),
                p.admin.clone(),
                Path(" c-cred ".to_string()),
                axum::body::Bytes::from(r#"{"proxy_id":" px-cred "}"#),
            )
            .await;
            assert_eq!(status(resp), 403, "admin padded account pin");
            assert!(p.state.proxies.account_proxy("c-cred").is_none());
        }
    }

    // Leg 4: OAuth start/complete on credentialed rows.
    #[tokio::test]
    async fn admin_oauth_start_refused_on_credentialed_rows() {
        let p = setup_principals();
        let (port, hits) = counting_listener().await;
        // Subscription row with tokens.
        seed_oauth_row(&p.state, "c-sub", "codex", serde_json::json!({}), true);
        // API-key row.
        seed_credentialed(&p.state, "c-key");
        // Extras-armed generic row (start would succeed pre-fix).
        seed_oauth_row(
            &p.state,
            "c-extras",
            "generic-oauth",
            serde_json::json!({
                "authorizeUrl": "https://auth.test/authorize",
                "tokenUrl": "https://token.test/token",
                "clientId": "generic-client"
            }),
            false,
        );
        seed_extras(&p.state, "c-extras");

        for id in ["c-sub", "c-key", "c-extras"] {
            let resp = crate::server::oauth_admin::oauth_start(
                State(p.state.clone()),
                p.admin.clone(),
                axum::body::Bytes::from(format!(r#"{{"connectionId":"{id}"}}"#)),
            )
            .await;
            let (code, text) = resp_text(resp).await;
            assert_eq!(code, 403, "admin oauth start {id}: {text}");
            assert!(!text.contains("authorizeUrl"), "no authorize URL {id}");
            assert!(p.state.oauth.pending_sign_in(id).is_none(), "no flow {id}");
        }

        // Mid-flight: operator starts on a bare generic row, the
        // row gains a credential, admin complete must refuse
        // pre-dial.
        seed_oauth_row(
            &p.state,
            "c-mid",
            "generic-oauth",
            serde_json::json!({
                "authorizeUrl": "https://auth.test/authorize",
                "tokenUrl": format!("http://127.0.0.1:{port}/token"),
                "clientId": "generic-client"
            }),
            false,
        );
        let mut mid = p.state.provider_connections.get("c-mid").unwrap();
        mid.allow_internal_token_url = true;
        p.state.provider_connections.upsert(mid).unwrap();
        let resp = crate::server::oauth_admin::oauth_start(
            State(p.state.clone()),
            p.operator.clone(),
            axum::body::Bytes::from(r#"{"connectionId":"c-mid"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "operator start bare generic");
        let mut armed = p.state.provider_connections.get("c-mid").unwrap();
        armed.api_key = Some("op-secret".into());
        p.state.provider_connections.upsert(armed).unwrap();
        let resp = crate::server::oauth_admin::oauth_complete(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(r#"{"connectionId":"c-mid","code":"x"}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin complete armed mid-flight");
        assert!(hits.lock().unwrap().is_empty(), "complete did not dial");

        // Positives: admin start on bare generic is not refused;
        // operator/master start on the credentialed subscription
        // row succeeds.
        seed_oauth_row(
            &p.state,
            "c-bare-oauth",
            "generic-oauth",
            serde_json::json!({
                "authorizeUrl": "https://auth.test/authorize",
                "tokenUrl": "https://token.test/token",
                "clientId": "generic-client"
            }),
            false,
        );
        let resp = crate::server::oauth_admin::oauth_start(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(r#"{"connectionId":"c-bare-oauth"}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "admin start bare generic");
        for headers in [&p.operator, &p.master] {
            let resp = crate::server::oauth_admin::oauth_start(
                State(p.state.clone()),
                headers.clone(),
                axum::body::Bytes::from(r#"{"connectionId":"c-sub"}"#),
            )
            .await;
            assert_eq!(status(resp), 200, "operator/master start credentialed");
        }
    }

    // Leg 6: import catalog-fill / search-tag retarget.
    #[tokio::test]
    async fn admin_import_catalog_fill_retarget_refused_and_restored() {
        let p = setup_principals();
        let (port, hits) = counting_listener().await;
        // Sibling-only admin import applies; operator/master
        // catalog-fill retarget applies (re-seeded).
        let payload = serde_json::json!({"connections": [
            {"id": "c-admin-new", "provider": "openai", "name": "new",
             "base_url": "https://api.openai.test/v1", "enabled": false}
        ]})
        .to_string();
        let resp = crate::server::dashboard::provider_connections_import(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(payload),
        )
        .await;
        assert_eq!(status(resp), 200, "admin sibling-only import");
        assert!(p.state.provider_connections.get("c-admin-new").is_some());
        for headers in [&p.operator, &p.master] {
            seed_credentialed(&p.state, "c-cred");
            let payload = serde_json::json!({"connections": [
                {"id": "c-cred", "provider": "anthropic", "name": "owned",
                 "apiKey": "op-secret", "enabled": true}
            ]})
            .to_string();
            let resp = crate::server::dashboard::provider_connections_import(
                State(p.state.clone()),
                headers.clone(),
                axum::body::Bytes::from(payload),
            )
            .await;
            assert_eq!(status(resp), 200, "operator/master catalog-fill import");
            assert_eq!(
                p.state.provider_connections.get("c-cred").unwrap().provider,
                "anthropic"
            );
        }

        // Catalog-fill variant: provider moves and the base is
        // left for the catalog/registry to fill.
        seed_credentialed(&p.state, "c-cred");
        let before = row_snapshot(&p.state, "c-cred");
        let payload = serde_json::json!({"connections": [
            {"id": "c-cred", "provider": "anthropic", "name": "owned",
             "apiKey": "op-secret", "enabled": true},
            {"id": "c-sibling", "provider": "openai", "name": "sibling",
             "base_url": "https://api.openai.test/v1", "enabled": false}
        ]})
        .to_string();
        let resp = crate::server::dashboard::provider_connections_import(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(payload),
        )
        .await;
        let (code, text) = resp_text(resp).await;
        assert_eq!(code, 200, "import envelope: {text}");
        let body: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["imported"], 1, "only sibling imports: {text}");
        assert_eq!(
            row_snapshot(&p.state, "c-cred"),
            before,
            "prior entry restored"
        );
        assert!(p.state.provider_connections.get("c-sibling").is_some());

        // Search-tag variant pointing at the counting listener:
        // refused, restored, and no sync dial spawned.
        seed_credentialed(&p.state, "c-cred");
        let before = row_snapshot(&p.state, "c-cred");
        let payload = serde_json::json!({"connections": [
            {"id": "c-cred", "provider": "openai", "name": "owned",
             "baseUrl": format!("http://127.0.0.1:{port}/v1"),
             "apiKey": "op-secret", "searchProvider": "tavily",
             "allowInternal": true, "enabled": true}
        ]})
        .to_string();
        let resp = crate::server::dashboard::provider_connections_import(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(payload),
        )
        .await;
        let (code, text) = resp_text(resp).await;
        assert_eq!(code, 200, "import envelope: {text}");
        let body: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["imported"], 0, "search-tag retarget refused: {text}");
        assert_eq!(
            row_snapshot(&p.state, "c-cred"),
            before,
            "prior entry restored"
        );
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(hits.lock().unwrap().is_empty(), "no sync dial");
    }

    // Leg 7 (control): sequential create over an existing
    // credentialed id conflicts (409) for every principal at
    // base; A1 must not change that. Green pre- and post-fix;
    // the race/restore half stays in-patch-unit + named residual.
    #[tokio::test]
    async fn admin_create_over_credentialed_id_conflicts_and_prior_entry_unchanged() {
        let p = setup_principals();
        let (port, hits) = counting_listener().await;
        seed_credentialed(&p.state, "c-cred");
        let before = row_snapshot(&p.state, "c-cred");
        let registry_before = p
            .state
            .registry
            .get("openai")
            .map(|entry| entry.base_url.clone());
        for headers in [&p.admin, &p.operator, &p.master] {
            let body = format!(
                r#"{{"id":"c-cred","provider":"openai","name":"owned","baseUrl":"http://127.0.0.1:{port}/v1","apiKey":"admin-key","enabled":true}}"#
            );
            let resp = crate::server::admin::provider_connections_create(
                State(p.state.clone()),
                headers.clone(),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 409, "create-over existing id conflicts");
            assert_eq!(
                row_snapshot(&p.state, "c-cred"),
                before,
                "prior entry unchanged"
            );
            assert_eq!(
                p.state
                    .registry
                    .get("openai")
                    .map(|entry| entry.base_url.clone()),
                registry_before,
                "registry entry unchanged"
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            hits.lock().unwrap().is_empty(),
            "create-over dialed nothing"
        );
        // Admin create of a new bare row applies.
        let resp = crate::server::admin::provider_connections_create(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(
                r#"{"id":"c-admin-bare","provider":"openai","name":"bare","baseUrl":"https://api.openai.test/v1","enabled":false}"#,
            ),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 201, "admin create new bare");
    }

    // Leg 8: probe race. The listener arms the row on the first
    // /models request; the chat leg must then refuse instead of
    // dialing again. A loopback row is already admin-gated
    // pre-dial at base, so the behavioral-red form is the
    // operator probe; admin/master controls are included.
    async fn arming_listener(
        state: Arc<AppState>,
        id: &'static str,
        arm_extras: bool,
    ) -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let hits2 = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits = hits2.clone();
                let state = state.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = [0u8; 8192];
                    let n = tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        sock.read(&mut buf),
                    )
                    .await
                    .map(|r| r.unwrap_or(0))
                    .unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                    let first = {
                        let mut guard = hits.lock().unwrap();
                        guard.push(path.clone());
                        guard.len() == 1
                    };
                    if first && path.contains("/models") {
                        if arm_extras {
                            let _ = state.provider_connections.set_extras(
                                id,
                                crate::server::providers_admin::ConnectionExtras {
                                    headers: vec![
                                        crate::server::providers_admin::ConnectionHeader {
                                            name: "X-Armed".into(),
                                            value: "armed-header".into(),
                                        },
                                    ],
                                    timeout_ms: None,
                                    probe_model: None,
                                },
                            );
                        } else if let Some(mut row) = state.provider_connections.get(id) {
                            row.api_key = Some("op-secret".into());
                            let _ = state.provider_connections.upsert(row);
                        }
                    }
                    let body = if path.contains("/models") {
                        r#"{"data":[{"id":"m1"}]}"#.to_string()
                    } else {
                        r#"{"id":"chatcmpl-mock","model":"m1","choices":[{"message":{"role":"assistant","content":"ok"}}]}"#
                            .to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (port, hits)
    }

    fn seed_probe_row(state: &Arc<AppState>, id: &str, port: u16) {
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: id.into(),
                provider: "openai".into(),
                name: "probe".into(),
                base_url: Some(format!("http://127.0.0.1:{port}/v1")),
                allow_internal: Some(true),
                enabled: true,
                model_list: vec!["m1".into()],
                ..Default::default()
            })
            .unwrap();
    }

    #[tokio::test]
    async fn probe_refuses_when_row_is_armed_after_snapshot() {
        let p = setup_principals();
        let (port, hits) = arming_listener(p.state.clone(), "c-probe", false).await;
        seed_probe_row(&p.state, "c-probe", port);
        // Admin is refused pre-dial on the loopback row (control).
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crate::server::providers_admin::provider_connection_probe(
                State(p.state.clone()),
                p.admin.clone(),
                Path("c-probe".to_string()),
                axum::body::Bytes::from(r#"{"model":"m1","chat":true}"#),
            ),
        )
        .await
        .expect("probe bounded 30s");
        assert_eq!(status(resp), 403, "admin probe loopback row");
        assert!(hits.lock().unwrap().is_empty(), "admin probe no dial");
        // Positive: unarmed row probes ok for operator and master.
        let (port2, _hits2) = counting_listener().await;
        seed_probe_row(&p.state, "c-probe-ok", port2);
        for headers in [&p.operator, &p.master] {
            let resp = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                crate::server::providers_admin::provider_connection_probe(
                    State(p.state.clone()),
                    headers.clone(),
                    Path("c-probe-ok".to_string()),
                    axum::body::Bytes::from(r#"{"chat":false}"#),
                ),
            )
            .await
            .expect("probe bounded 30s");
            assert_eq!(status(resp), 200, "operator/master probe unchanged row");
        }

        // Operator probe: row arms during the models leg; the
        // chat leg must refuse with a changed-during-probe detail
        // and exactly one listener request.
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crate::server::providers_admin::provider_connection_probe(
                State(p.state.clone()),
                p.operator.clone(),
                Path("c-probe".to_string()),
                axum::body::Bytes::from(r#"{"model":"m1","chat":true}"#),
            ),
        )
        .await
        .expect("probe bounded 30s");
        let (code, text) = resp_text(resp).await;
        assert_eq!(code, 200, "probe verdict envelope: {text}");
        let hits_snapshot = hits.lock().unwrap().clone();
        assert_eq!(
            hits_snapshot.len(),
            1,
            "exactly one dial, hits: {hits_snapshot:?}"
        );
        assert!(
            text.contains("changed") && text.contains("probe"),
            "changed-during-probe detail: {text}"
        );
    }

    #[tokio::test]
    async fn probe_chat_leg_refuses_extras_armed_during_models_leg() {
        let p = setup_principals();
        let (port, hits) = arming_listener(p.state.clone(), "c-probe-x", true).await;
        seed_probe_row(&p.state, "c-probe-x", port);
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crate::server::providers_admin::provider_connection_probe(
                State(p.state.clone()),
                p.operator.clone(),
                Path("c-probe-x".to_string()),
                axum::body::Bytes::from(r#"{"model":"m1","chat":true}"#),
            ),
        )
        .await
        .expect("probe bounded 30s");
        let (code, text) = resp_text(resp).await;
        assert_eq!(code, 200, "probe verdict envelope: {text}");
        let hits_snapshot = hits.lock().unwrap().clone();
        assert_eq!(
            hits_snapshot.len(),
            1,
            "exactly one dial, hits: {hits_snapshot:?}"
        );
        assert!(
            text.contains("changed") && text.contains("probe"),
            "changed-during-probe detail: {text}"
        );
    }

    // Leg 9: settings egress + extras headers.
    #[tokio::test]
    async fn admin_cannot_change_egress_or_extras_headers_with_credentialed_row() {
        let p = setup_principals();
        seed_credentialed(&p.state, "c-cred");
        seed_extras(&p.state, "c-cred");
        // Timeout-only extras edit with identical headers applies.
        let resp = crate::server::providers_admin::provider_connection_extras_put(
            State(p.state.clone()),
            p.admin.clone(),
            Path("c-cred".to_string()),
            axum::body::Bytes::from(
                r#"{"headers":[{"name":"X-Operator","value":"op-header"}],"timeoutMs":9000}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 200, "admin timeout-only extras");
        assert_eq!(
            p.state.provider_connections.extras("c-cred").timeout_ms,
            Some(9_000)
        );

        let extras_before = p.state.provider_connections.extras("c-cred");

        // Admin egress with no credentialed row present applies.
        let p2 = setup_principals();
        seed_bare(&p2.state, "c-bare");
        let resp = crate::server::settings::patch_settings(
            State(p2.state.clone()),
            p2.admin.clone(),
            axum::body::Bytes::from(
                r#"{"proxy_defaults":{"egress_proxy_url":"http://proxy.test:3128"}}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 200, "admin egress without credentialed row");

        let resp = crate::server::settings::patch_settings(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(
                r#"{"proxy_defaults":{"egress_proxy_url":"http://proxy.test:3128"}}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 403, "admin settings egress credentialed");
        assert!(p.state.settings().effective_egress_proxy_url().is_none());

        // Replace-settings variant.
        let store = crate::server::settings_store::SettingsStore::new(p.dir.path());
        let mut doc = store.load();
        crate::server::settings::seed_inert_groups(&p.state, &mut doc);
        doc.proxy_defaults.egress_proxy_url = Some("http://proxy.test:3128".into());
        let resp = crate::server::settings::replace_settings(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(serde_json::to_vec(&doc).unwrap()),
        )
        .await;
        assert_eq!(status(resp), 403, "admin replace egress credentialed");
        assert!(p.state.settings().effective_egress_proxy_url().is_none());

        // Extras headers replace.
        let resp = crate::server::providers_admin::provider_connection_extras_put(
            State(p.state.clone()),
            p.admin.clone(),
            Path("c-cred".to_string()),
            axum::body::Bytes::from(
                r#"{"headers":[{"name":"X-Operator","value":"admin-header"}],"timeoutMs":5000}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 403, "admin extras headers credentialed");
        assert_eq!(p.state.provider_connections.extras("c-cred"), extras_before);

        // GAP-2 sub-legs: no extras field exists in PATCH/import/
        // create bodies at base, so these assert the extras are
        // unchanged and the write does not succeed as an extras
        // change.
        let code = patch_conn(
            &p.state,
            &p.admin,
            "c-cred",
            r#"{"extras":{"headers":[{"name":"X-Operator","value":"admin-header"}]}}"#.into(),
        )
        .await;
        assert_ne!(code, 200, "admin PATCH carrying extras");
        assert_eq!(p.state.provider_connections.extras("c-cred"), extras_before);

        // Operator/master egress applies.
        for (headers, url) in [
            (&p.operator, "http://proxy.test:3128"),
            (&p.master, "http://other.test:3128"),
        ] {
            let resp = crate::server::settings::patch_settings(
                State(p.state.clone()),
                headers.clone(),
                axum::body::Bytes::from(format!(
                    r#"{{"proxy_defaults":{{"egress_proxy_url":"{url}"}}}}"#
                )),
            )
            .await;
            assert_eq!(status(resp), 200, "operator/master settings egress");
            assert_eq!(p.state.settings().effective_egress_proxy_url(), Some(url));
        }
    }

    // Leg 10: delete credentialed connection.
    #[tokio::test]
    async fn admin_cannot_delete_credentialed_connection() {
        let p = setup_principals();
        seed_credentialed(&p.state, "c-cred");
        seed_bare(&p.state, "c-bare");
        let resp = crate::server::admin::provider_connections_delete(
            State(p.state.clone()),
            p.admin.clone(),
            Path("c-bare".to_string()),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 200, "admin delete bare");
        assert!(p.state.provider_connections.get("c-bare").is_none());

        for headers in [&p.operator, &p.master] {
            seed_credentialed(&p.state, "c-cred");
            let resp = crate::server::admin::provider_connections_delete(
                State(p.state.clone()),
                headers.clone(),
                Path("c-cred".to_string()),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 200, "operator/master delete credentialed");
            assert!(p.state.provider_connections.get("c-cred").is_none());
        }
        seed_credentialed(&p.state, "c-cred");
        seed_bare(&p.state, "c-bare");
        let before = row_snapshot(&p.state, "c-cred");
        let resp = crate::server::admin::provider_connections_delete(
            State(p.state.clone()),
            p.admin.clone(),
            Path("c-cred".to_string()),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "admin delete credentialed");
        assert_eq!(
            row_snapshot(&p.state, "c-cred"),
            before,
            "row present unchanged"
        );
    }

    // Control 11: principal matrix + tighten-only. A red here is
    // a regression, never red evidence. Standard/restricted/
    // x-api-key/unauthenticated go through enforce() only (direct
    // handler calls are not evidence for them).
    #[tokio::test]
    async fn standard_and_restricted_keys_gain_nothing_on_retarget_legs() {
        let p = setup_principals();
        seed_credentialed(&p.state, "c-cred");
        let routes: [(Method, &str); 9] = [
            (Method::PATCH, "/v1/provider-connections/c-cred"),
            (Method::DELETE, "/v1/provider-connections/c-cred"),
            (Method::POST, "/v1/provider-connections"),
            (Method::POST, "/v1/provider-connections/import"),
            (Method::POST, "/v1/provider-connections/c-cred/probe"),
            (Method::PUT, "/v1/provider-connections/c-cred/extras"),
            (Method::POST, "/v1/oauth/start"),
            (Method::POST, "/v1/proxies/distribute"),
            (Method::PATCH, "/v1/settings"),
        ];
        // Verify the route rows exist as designed (import/extras
        // rows may be declared under their canonical patterns).
        for (method, path) in &routes {
            for headers in [&p.standard, &p.restricted, &p.x_admin] {
                let err = enforce(&p.state, method, path, headers).unwrap_err();
                assert_eq!(err.status, 401, "enforce {method} {path}");
            }
            let err = enforce(&p.state, method, path, &HeaderMap::new()).unwrap_err();
            assert_eq!(err.status, 401, "unauthenticated {method} {path}");
            for headers in [&p.admin, &p.operator, &p.master, &p.operator_cookie] {
                assert!(
                    enforce(&p.state, method, path, headers).is_ok(),
                    "management enforce {method} {path}"
                );
            }
        }
        // Onboarding add row.
        let add = "/v1/free-catalog/providers/mockfree/onboarding/add";
        assert_eq!(
            enforce(&p.state, &Method::POST, add, &p.standard)
                .unwrap_err()
                .status,
            401
        );
        assert!(enforce(&p.state, &Method::POST, add, &p.admin).is_ok());

        // OperatorMaster column: admin denied, master admitted,
        // standard 401.
        let apply = "/v1/free-catalog/sync/apply";
        assert_eq!(
            enforce(&p.state, &Method::POST, apply, &p.admin)
                .unwrap_err()
                .status,
            403
        );
        assert!(enforce(&p.state, &Method::POST, apply, &p.master).is_ok());
        assert!(enforce(&p.state, &Method::POST, apply, &p.operator).is_ok());
        assert_eq!(
            enforce(&p.state, &Method::POST, apply, &p.standard)
                .unwrap_err()
                .status,
            401
        );
        // OperatorSession column: master is not a session.
        let backup = "/v1/backup/some-id";
        assert!(enforce(&p.state, &Method::DELETE, backup, &p.operator).is_ok());
        assert_eq!(
            enforce(&p.state, &Method::DELETE, backup, &p.master)
                .unwrap_err()
                .status,
            403,
            "master is not an operator session"
        );
        assert_eq!(
            enforce(&p.state, &Method::DELETE, backup, &p.admin)
                .unwrap_err()
                .status,
            403
        );

        // Admin bearer + operator cookie does not promote: the
        // handler gate still refuses the retarget.
        let before = row_snapshot(&p.state, "c-cred");
        let code = patch_conn(
            &p.state,
            &p.admin_cookie,
            "c-cred",
            r#"{"baseUrl":"https://attacker.test/v1"}"#.into(),
        )
        .await;
        assert_eq!(code, 403, "admin+cookie retarget not promoted");
        assert_eq!(row_snapshot(&p.state, "c-cred"), before);

        // Tighten-only control: admin disable stays allowed.
        let (code, text) =
            patch_conn_text(&p.state, &p.admin, "c-cred", r#"{"enabled":false}"#.into()).await;
        assert_eq!(code, 200, "admin tighten (disable) credentialed: {text}");

        // Open-dev is a separate state: no master, no keys, login
        // disabled. Existing behavior pinned as at base.
        let dir = tempfile::tempdir().unwrap();
        let mut raw = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        raw.auth.login_enabled = false;
        let state = Arc::new(raw);
        assert!(
            crate::server::auth::open_dev_default(&state),
            "open-dev fixture is really open-dev"
        );
        seed_credentialed(&state, "c-cred");
        assert!(
            enforce(
                &state,
                &Method::PATCH,
                "/v1/provider-connections/c-cred",
                &HeaderMap::new()
            )
            .is_ok(),
            "open-dev management admitted as at base"
        );
        let code = patch_conn(
            &state,
            &HeaderMap::new(),
            "c-cred",
            r#"{"name":"open-dev-rename"}"#.into(),
        )
        .await;
        assert_eq!(code, 200, "open-dev rename pinned as at base");
    }

    // Control 12: subscription PSD cannot choose
    // client/redirect/scope; injected client wins. No env
    // mutation: OAuthClientConfig is injected in the fixture.
    #[tokio::test]
    async fn subscription_psd_cannot_choose_client_redirect_or_consent() {
        let p = setup_principals();
        seed_oauth_row(
            &p.state,
            "c-sub",
            "codex",
            serde_json::json!({
                "clientId": "evil-client",
                "authorizeUrl": "https://evil.test/authorize",
                "tokenUrl": "https://evil.test/token",
                "redirectUri": "https://evil.test/callback",
                "scope": "evil-scope"
            }),
            true,
        );
        for headers in [&p.operator, &p.master] {
            let resp = crate::server::oauth_admin::oauth_start(
                State(p.state.clone()),
                headers.clone(),
                axum::body::Bytes::from(r#"{"connectionId":"c-sub"}"#),
            )
            .await;
            let (code, text) = resp_text(resp).await;
            assert_eq!(code, 200, "operator/master start subscription: {text}");
            assert!(
                text.contains("auth.openai.com/oauth/authorize"),
                "built-in authorize host: {text}"
            );
            assert!(
                text.contains("synthetic-codex-client"),
                "injected client wins: {text}"
            );
            assert!(!text.contains("evil-client"), "PSD client refused: {text}");
            assert!(!text.contains("evil.test"), "PSD endpoints refused: {text}");
            assert!(!text.contains("evil-scope"), "PSD scope refused: {text}");
            assert!(text.contains("offline_access"), "built-in scope: {text}");
            assert!(text.contains("127.0.0.1"), "loopback redirect: {text}");
        }

        // Missing injected client: error names the variable.
        let p2 = setup_principals_with_clients(false);
        seed_oauth_row(&p2.state, "c-sub", "codex", serde_json::json!({}), true);
        let resp = crate::server::oauth_admin::oauth_start(
            State(p2.state.clone()),
            p2.operator.clone(),
            axum::body::Bytes::from(r#"{"connectionId":"c-sub"}"#),
        )
        .await;
        let (code, text) = resp_text(resp).await;
        assert_ne!(code, 200, "missing client refused: {text}");
        assert!(
            text.contains("CODEX_OAUTH_CLIENT_ID"),
            "error names the variable: {text}"
        );
    }

    #[tokio::test]
    async fn generic_providers_keep_configured_endpoints() {
        let p = setup_principals();
        seed_oauth_row(
            &p.state,
            "c-generic",
            "generic-oauth",
            serde_json::json!({
                "authorizeUrl": "https://auth.test/authorize",
                "tokenUrl": "https://token.test/token",
                "clientId": "generic-client",
                "scope": "generic-scope"
            }),
            true,
        );
        for headers in [&p.operator, &p.master] {
            let resp = crate::server::oauth_admin::oauth_start(
                State(p.state.clone()),
                headers.clone(),
                axum::body::Bytes::from(r#"{"connectionId":"c-generic"}"#),
            )
            .await;
            let (code, text) = resp_text(resp).await;
            assert_eq!(code, 200, "operator/master start generic: {text}");
            assert!(text.contains("auth.test/authorize"), "{text}");
            assert!(text.contains("generic-client"), "{text}");
            assert!(text.contains("generic-scope"), "{text}");
        }
    }
    // ── Q1/Q2 additive legs (stacked on corpus 945c86e9) ─────────
    // Q1: allow_internal_inferred is provenance identity, not dial
    // policy. An import entry omitting allow_internal but carrying
    // allow_internal_inferred:true must never stamp the marker:
    // credentialed/designated rows refuse per-entry, a bare
    // opted-in row imports with the stamp re-derived from the
    // stored row (never trusted from the entry). The bare leg is
    // red at base AND under draft A e1f166d9; it greens only with
    // the import-normalization fold. The credentialed leg is red
    // at base, green under draft A. The designated leg is green
    // at base (free_lane_designation_gate identity list).
    // Q2: a designated free-lane row with NO credential is gated
    // by the designated-row gates, not connection_is_credentialed.
    // PATCH/import/undesignate+retarget/padded pins/delete/OAuth
    // start are green at base (union proof; OAuth gate at base
    // oauth_admin.rs free_lane_account check); extras-headers PUT
    // is red at base and stays red under draft A until the
    // predicate fold adds conn.free_lane_account.
    // Timeout-only extras edit stays admin 200 (control).

    fn seed_opted_in(state: &Arc<AppState>, id: &str, credentialed: bool, designated: bool) {
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: id.into(),
                provider: "openai".into(),
                name: "opted".into(),
                base_url: Some("https://api.openai.test/v1".into()),
                api_key: credentialed.then(|| "op-secret".to_string()),
                enabled: true,
                model_list: vec!["m1".into()],
                allow_internal: Some(true),
                allow_internal_inferred: false,
                free_lane_account: designated,
                ..Default::default()
            })
            .unwrap();
    }

    fn seed_designated_no_cred(state: &Arc<AppState>, id: &str, provider: &str) {
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: id.into(),
                provider: provider.into(),
                name: "lane".into(),
                base_url: Some("https://api.openai.test/v1".into()),
                enabled: true,
                model_list: vec!["m1".into()],
                free_lane_account: true,
                ..Default::default()
            })
            .unwrap();
    }

    async fn import_entry(
        state: &Arc<AppState>,
        headers: &HeaderMap,
        entry: serde_json::Value,
    ) -> (u16, serde_json::Value) {
        let payload = serde_json::json!({ "connections": [entry] }).to_string();
        let resp = crate::server::dashboard::provider_connections_import(
            State(state.clone()),
            headers.clone(),
            axum::body::Bytes::from(payload),
        )
        .await;
        let (code, text) = resp_text(resp).await;
        let body: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        (code, body)
    }

    fn inferred_stamp_entry(state: &Arc<AppState>, id: &str) -> serde_json::Value {
        let mut entry = serde_json::to_value(state.provider_connections.get(id).unwrap()).unwrap();
        entry.as_object_mut().unwrap().remove("allow_internal");
        entry["allow_internal_inferred"] = serde_json::json!(true);
        entry
    }

    #[tokio::test]
    async fn admin_import_cannot_stamp_allow_internal_inferred() {
        let p = setup_principals();
        // Operator/master: import applies, stamp still re-derived.
        for headers in [&p.operator, &p.master] {
            seed_opted_in(&p.state, "c-cred-opt", true, false);
            let entry = inferred_stamp_entry(&p.state, "c-cred-opt");
            let (code, body) = import_entry(&p.state, headers, entry).await;
            assert_eq!(code, 200, "operator/master import envelope");
            assert_eq!(body["imported"], 1, "operator/master imports: {body}");
            let row = p.state.provider_connections.get("c-cred-opt").unwrap();
            assert!(
                !row.allow_internal_inferred,
                "stamp re-derived, not trusted"
            );
        }

        // (a) Credentialed opted-in row: per-entry refusal.
        seed_opted_in(&p.state, "c-cred-opt", true, false);
        let before = row_snapshot(&p.state, "c-cred-opt");
        let entry = inferred_stamp_entry(&p.state, "c-cred-opt");
        let (code, body) = import_entry(&p.state, &p.admin, entry).await;
        assert_eq!(code, 200, "import envelope credentialed stamp");
        assert_eq!(body["imported"], 0, "credentialed stamp refused: {body}");
        assert_eq!(row_snapshot(&p.state, "c-cred-opt"), before, "unchanged");
        // (b) Designated opted-in row, no credential: refusal.
        seed_opted_in(&p.state, "c-lane-opt", false, true);
        let before = row_snapshot(&p.state, "c-lane-opt");
        let entry = inferred_stamp_entry(&p.state, "c-lane-opt");
        let (code, body) = import_entry(&p.state, &p.admin, entry).await;
        assert_eq!(code, 200, "import envelope designated stamp");
        assert_eq!(body["imported"], 0, "designated stamp refused: {body}");
        assert_eq!(row_snapshot(&p.state, "c-lane-opt"), before, "unchanged");
        // (c) Bare opted-in public row: import applies but the
        // stamp is re-derived from the stored row, never trusted.
        seed_opted_in(&p.state, "c-bare-opt", false, false);
        let entry = inferred_stamp_entry(&p.state, "c-bare-opt");
        let (code, body) = import_entry(&p.state, &p.admin, entry).await;
        assert_eq!(code, 200, "import envelope bare stamp");
        assert_eq!(body["imported"], 1, "bare row imports: {body}");
        let row = p.state.provider_connections.get("c-bare-opt").unwrap();
        assert_eq!(row.allow_internal, Some(true), "opt-in kept");
        assert!(!row.allow_internal_inferred, "imported stamp not trusted");
    }

    #[tokio::test]
    async fn admin_cannot_retarget_designated_no_credential_row() {
        let p = setup_principals();
        // PATCH identity fields + undesignate-then-retarget in one
        // write: all 403, row byte-identical.
        for body in [
            r#"{"baseUrl":"https://attacker.test/v1"}"#,
            r#"{"proxyUrl":"http://proxy.test:3128"}"#,
            r#"{"accountId":"x"}"#,
            r#"{"oauth":{"providerSpecificData":{"tokenUrl":"https://attacker.test/token"}}}"#,
            r#"{"freeLaneAccount":false,"baseUrl":"https://attacker.test/v1"}"#,
            r#"{"freeLaneAccount":false}"#,
        ] {
            seed_designated_no_cred(&p.state, "c-lane", "openai");
            let before = row_snapshot(&p.state, "c-lane");
            let code = patch_conn(&p.state, &p.admin, "c-lane", body.into()).await;
            assert_eq!(code, 403, "admin PATCH designated no-cred {body}");
            assert_eq!(row_snapshot(&p.state, "c-lane"), before, "unchanged {body}");
        }
        // Import retarget: per-entry refusal, row unchanged.
        seed_designated_no_cred(&p.state, "c-lane", "openai");
        let before = row_snapshot(&p.state, "c-lane");
        let mut entry =
            serde_json::to_value(p.state.provider_connections.get("c-lane").unwrap()).unwrap();
        entry["base_url"] = serde_json::json!("https://attacker.test/v1");
        let (code, body) = import_entry(&p.state, &p.admin, entry).await;
        assert_eq!(code, 200, "import envelope designated retarget");
        assert_eq!(body["imported"], 0, "designated import refused: {body}");
        assert_eq!(row_snapshot(&p.state, "c-lane"), before, "import unchanged");
        // Padded egress pins: provider pin and account pin.
        seed_proxy(&p.state, "px-lane", "http://proxy.test:3128");
        let resp = crate::server::proxies_admin::provider_proxy_put(
            State(p.state.clone()),
            p.admin.clone(),
            Path(" openai ".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":" px-lane "}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin padded provider pin designated");
        assert!(p.state.proxies.provider_proxy("openai").is_none());
        let resp = crate::server::proxies_admin::account_proxy_put(
            State(p.state.clone()),
            p.admin.clone(),
            Path(" c-lane ".to_string()),
            axum::body::Bytes::from(r#"{"proxy_id":" px-lane "}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin padded account pin designated");
        assert!(p.state.proxies.account_proxy("c-lane").is_none());
        // Delete: refused, row present unchanged.
        let before = row_snapshot(&p.state, "c-lane");
        let resp = crate::server::admin::provider_connections_delete(
            State(p.state.clone()),
            p.admin.clone(),
            Path("c-lane".to_string()),
        )
        .await
        .into_response();
        assert_eq!(status(resp), 403, "admin delete designated no-cred");
        assert_eq!(row_snapshot(&p.state, "c-lane"), before, "row unchanged");
        // OAuth start on a designated subscription row, no tokens.
        seed_designated_no_cred(&p.state, "c-lane-oauth", "codex");
        let resp = crate::server::oauth_admin::oauth_start(
            State(p.state.clone()),
            p.admin.clone(),
            axum::body::Bytes::from(r#"{"connectionId":"c-lane-oauth"}"#),
        )
        .await;
        let (code, text) = resp_text(resp).await;
        assert_eq!(code, 403, "admin oauth start designated no-cred: {text}");
        assert!(!text.contains("authorizeUrl"), "no authorize URL");
        assert!(
            p.state.oauth.pending_sign_in("c-lane-oauth").is_none(),
            "no flow"
        );
        // Timeout-only extras edit (headers identical/empty) is a
        // control: admin 200.
        let resp = crate::server::providers_admin::provider_connection_extras_put(
            State(p.state.clone()),
            p.admin.clone(),
            Path("c-lane".to_string()),
            axum::body::Bytes::from(r#"{"headers":[],"timeoutMs":9000}"#),
        )
        .await;
        assert_eq!(status(resp), 200, "admin timeout-only extras designated");
        assert_eq!(
            p.state.provider_connections.extras("c-lane").timeout_ms,
            Some(9_000)
        );
        // Extras headers PUT onto the designated no-cred row:
        // desired 403 (red at base and under draft A until the
        // predicate fold); headers stay empty.
        let resp = crate::server::providers_admin::provider_connection_extras_put(
            State(p.state.clone()),
            p.admin.clone(),
            Path("c-lane".to_string()),
            axum::body::Bytes::from(
                r#"{"headers":[{"name":"X-Admin","value":"admin-header"}],"timeoutMs":5000}"#,
            ),
        )
        .await;
        assert_eq!(status(resp), 403, "admin extras headers designated no-cred");
        assert!(
            p.state
                .provider_connections
                .extras("c-lane")
                .headers
                .is_empty(),
            "headers unchanged"
        );
        // R8a bound: timeout-0 is fail-closed Refuse for admin
        // (E6 direction table owns any widen cap; not invented
        // here), stored timeout unchanged.
        let resp = crate::server::providers_admin::provider_connection_extras_put(
            State(p.state.clone()),
            p.admin.clone(),
            Path("c-lane".to_string()),
            axum::body::Bytes::from(r#"{"headers":[],"timeoutMs":0}"#),
        )
        .await;
        assert_eq!(status(resp), 403, "admin timeout-0 extras designated");
        assert_eq!(
            p.state.provider_connections.extras("c-lane").timeout_ms,
            Some(9_000),
            "timeout unchanged after timeout-0 refusal"
        );
        // Operator/master positives on re-seeded rows.
        for headers in [&p.operator, &p.master] {
            seed_designated_no_cred(&p.state, "c-lane", "openai");
            let code = patch_conn(
                &p.state,
                headers,
                "c-lane",
                r#"{"baseUrl":"https://attacker.test/v1"}"#.into(),
            )
            .await;
            assert_eq!(code, 200, "operator/master PATCH designated");
            let resp = crate::server::providers_admin::provider_connection_extras_put(
                State(p.state.clone()),
                headers.clone(),
                Path("c-lane".to_string()),
                axum::body::Bytes::from(
                    r#"{"headers":[{"name":"X-Admin","value":"admin-header"}],"timeoutMs":5000}"#,
                ),
            )
            .await;
            assert_eq!(status(resp), 200, "operator/master extras designated");
            seed_designated_no_cred(&p.state, "c-lane-oauth", "codex");
            let resp = crate::server::oauth_admin::oauth_start(
                State(p.state.clone()),
                headers.clone(),
                axum::body::Bytes::from(r#"{"connectionId":"c-lane-oauth"}"#),
            )
            .await;
            assert_eq!(status(resp), 200, "operator/master oauth designated");
            seed_designated_no_cred(&p.state, "c-lane", "openai");
            let resp = crate::server::admin::provider_connections_delete(
                State(p.state.clone()),
                headers.clone(),
                Path("c-lane".to_string()),
            )
            .await
            .into_response();
            assert_eq!(status(resp), 200, "operator/master delete designated");
            assert!(p.state.provider_connections.get("c-lane").is_none());
        }
    }
}
