//! Bake a build identity into the shell so `--version` can name the
//! exact build (parity with the gateway's `1.2.3+<commit>`): pkgrel
//! bumps otherwise ship many shells all calling themselves "1.2.3",
//! and a GUI bug report cannot name its build. Priority: explicit
//! `OMNIROUTE_BUILD_ID` from the packaging pipeline, else the git
//! commit of the checkout, else "unknown" (tarball builds). When the
//! packaging pipeline also passes `OMNIROUTE_PKGREL`, it is appended
//! as `.pkgrel<N>` so `--version` names the Arch package revision,
//! not just the source commit (many pkgrels share one commit).

use std::process::Command;

fn main() {
    tauri_build::build();
    println!("cargo:rerun-if-env-changed=OMNIROUTE_BUILD_ID");
    println!("cargo:rerun-if-env-changed=OMNIROUTE_PKGREL");
    println!("cargo:rerun-if-changed=../.git/HEAD");
    let id = std::env::var("OMNIROUTE_BUILD_ID")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 64
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        })
        .or_else(|| {
            let out = Command::new("git")
                .args(["rev-parse", "--short=12", "HEAD"])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let sha = String::from_utf8(out.stdout).ok()?.trim().to_string();
            // A dirty tree is not the commit it claims to be.
            let dirty = Command::new("git")
                .args(["status", "--porcelain", "--untracked-files=no"])
                .output()
                .map(|o| !o.stdout.is_empty())
                .unwrap_or(false);
            Some(if dirty { format!("{sha}-dirty") } else { sha })
        })
        .unwrap_or_else(|| "unknown".to_string());
    let pkgrel = std::env::var("OMNIROUTE_PKGREL")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| {
            v.len() <= 16
                && v.split('.')
                    .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        });
    let id = match pkgrel {
        Some(pkgrel) => format!("{id}.pkgrel{pkgrel}"),
        None => id,
    };
    println!("cargo:rustc-env=OMNIROUTE_BUILD_ID={id}");
}
