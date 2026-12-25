//! Fixture builder proof legs that run in CI (empty/corrupt/malformed
//! companions + guardrails). Realistic/gate scale legs run via
//! tools/fixture_proof.py against the built example, explicitly.

#[allow(dead_code)]
mod builder {
    include!("../examples/fixture_builder.rs");
}

use builder::{run, Tier};

#[test]
fn empty_tier_seeds_zero_counts_and_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("fixture");
    let manifest = run(Tier::Empty, 42, &out, false).unwrap();
    assert_eq!(manifest["counts"]["accounts"], 0);
    assert_eq!(manifest["counts"]["history"], 0);
    assert!(out.join("fixture-manifest.json").exists());
    assert!(out.join("history.db").exists());
    assert!(out.join("dashboard-auth.json").exists());
}

#[test]
fn non_empty_dir_refused_without_wipe() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("keep.txt"), "x").unwrap();
    let err = run(Tier::Empty, 42, dir.path(), false).unwrap_err();
    assert!(err.contains("refusing non-empty"), "{err}");
    assert!(dir.path().join("keep.txt").exists());
}

#[test]
fn companion_tiers_seed_their_shapes() {
    for (tier, file) in [
        (Tier::Corrupt, "history.db"),
        (Tier::Malformed, "malformed-import.json"),
        (Tier::CorruptSettings, "settings.json"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("fixture");
        let manifest = run(tier, 7, &out, false).unwrap();
        assert!(out.join(file).exists(), "{file}");
        assert!(!manifest["rejected"].as_array().unwrap().is_empty());
    }
}

#[test]
fn double_seed_empty_is_deterministic() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let ma = run(Tier::Empty, 99, &a.path().join("f"), false).unwrap();
    let mb = run(Tier::Empty, 99, &b.path().join("f"), false).unwrap();
    assert_eq!(ma["counts"], mb["counts"]);
    assert_eq!(ma["canaries"], mb["canaries"]);
    let auth_a = std::fs::read_to_string(a.path().join("f/dashboard-auth.json")).unwrap();
    let auth_b = std::fs::read_to_string(b.path().join("f/dashboard-auth.json")).unwrap();
    assert_eq!(auth_a, auth_b, "fixture login must be deterministic");
}
