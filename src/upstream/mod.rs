//! Upstream execution layer.

/// Egress plumbing: proxy URL parsing, classification and masking. Transport
/// free — the tunnel itself is rebuilt with the proxy feature.
pub mod egress;
pub mod executor;
pub mod bun;
pub mod subscription;
