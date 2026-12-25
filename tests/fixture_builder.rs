//! Fixture builder proof legs that run in CI (empty/corrupt/malformed
//! companions + guardrails). Realistic/gate scale legs run via
//! tools/fixture_proof.py against the built example, explicitly.

#[allow(dead_code)]
mod builder {
    include!("../examples/fixture_builder.rs");
}

use builder::{run, run_at, Tier};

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
    // Pin the epoch: run() anchors to generation time, so two calls
    // legitimately differ in epoch-derived fields (dashboard-auth
    // created_at_ms, manifest epoch_ms). Determinism is seed+epoch.
    let epoch_ms = 1_766_707_200_000;
    let ma = run_at(Tier::Empty, 99, &a.path().join("f"), false, epoch_ms).unwrap();
    let mb = run_at(Tier::Empty, 99, &b.path().join("f"), false, epoch_ms).unwrap();
    assert_eq!(ma["epoch_ms"], mb["epoch_ms"]);
    assert_eq!(ma["counts"], mb["counts"]);
    assert_eq!(ma["canaries"], mb["canaries"]);
    let auth_a = std::fs::read_to_string(a.path().join("f/dashboard-auth.json")).unwrap();
    let auth_b = std::fs::read_to_string(b.path().join("f/dashboard-auth.json")).unwrap();
    assert_eq!(auth_a, auth_b, "fixture login must be deterministic");
}

#[test]
fn live_data_dir_subdir_refused_even_with_wipe() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join(".omniroute-rust");
    let out = live.join("fixture");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("keep.txt"), "x").unwrap();
    let err = run(Tier::Empty, 42, &out, true).unwrap_err();
    assert!(err.contains("live gateway data dir"), "{err}");
    assert!(out.join("keep.txt").exists(), "wipe must not run");
    let err = run(Tier::Empty, 42, &live, true).unwrap_err();
    assert!(err.contains("live gateway data dir"), "{err}");
}

#[cfg(unix)]
#[test]
fn symlinked_paths_into_live_data_dir_refused() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join(".omniroute-rust");
    std::fs::create_dir_all(live.join("sub")).unwrap();
    std::fs::write(live.join("sub/keep.txt"), "x").unwrap();

    // Symlink whose target is the live dir: out itself is a symlink.
    let link = dir.path().join("innocent");
    std::os::unix::fs::symlink(&live, &link).unwrap();
    let err = run(Tier::Empty, 42, &link, true).unwrap_err();
    assert!(err.contains("refusing"), "{err}");
    assert!(live.join("sub/keep.txt").exists());

    // Symlinked parent into the live dir, innocent final component.
    let err = run(Tier::Empty, 42, &link.join("sub"), true).unwrap_err();
    assert!(err.contains("live gateway data dir"), "{err}");
    assert!(live.join("sub/keep.txt").exists(), "wipe must not run");

    // Not-yet-existing child under a symlinked parent into live.
    let err = run(Tier::Empty, 42, &link.join("new-fixture"), false).unwrap_err();
    assert!(err.contains("live gateway data dir"), "{err}");
    assert!(!live.join("new-fixture").exists());

    // Symlinked output dir is refused even when the target is innocent.
    let innocent = dir.path().join("real");
    std::fs::create_dir_all(&innocent).unwrap();
    let link2 = dir.path().join("link2");
    std::os::unix::fs::symlink(&innocent, &link2).unwrap();
    let err = run(Tier::Empty, 42, &link2, false).unwrap_err();
    assert!(err.contains("symlinked output"), "{err}");
}

#[cfg(unix)]
#[test]
fn wipe_unlinks_symlink_entries_without_touching_targets() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("keep.txt"), "x").unwrap();
    let out = dir.path().join("fixture");
    std::fs::create_dir_all(&out).unwrap();
    std::os::unix::fs::symlink(&target, out.join("link")).unwrap();
    run(Tier::Empty, 42, &out, true).unwrap();
    assert!(target.join("keep.txt").exists(), "wipe followed a symlink");
}

#[test]
fn parent_dir_component_refused_even_with_wipe() {
    let dir = tempfile::tempdir().unwrap();
    let innocent = dir.path().join("innocent");
    std::fs::create_dir_all(&innocent).unwrap();
    std::fs::write(dir.path().join("keep.txt"), "x").unwrap();

    // `innocent/..` is the parent dir itself: wipe would empty it.
    let err = run(Tier::Empty, 42, &innocent.join(".."), true).unwrap_err();
    assert!(err.contains(".. component"), "{err}");
    assert!(dir.path().join("keep.txt").exists(), "wipe must not run");

    // Traversal into the live dir and back out to an innocent name.
    for out in [
        innocent.join("../.omniroute-rust"),
        innocent.join("../../fixture"),
        std::path::PathBuf::from("../fixture"),
        std::path::PathBuf::from("a/b/../../fixture"),
    ] {
        let err = run(Tier::Empty, 42, &out, true).unwrap_err();
        assert!(err.contains(".. component"), "{}: {err}", out.display());
    }
    assert!(dir.path().join("keep.txt").exists());
}

#[test]
fn bare_dot_and_root_refused() {
    for out in [".", "./", "/"] {
        let err = run(Tier::Empty, 42, std::path::Path::new(out), true).unwrap_err();
        assert!(err.contains("no directory name"), "{out}: {err}");
    }
}

#[test]
fn epoch_anchors_to_generation_time_not_frozen() {
    let dir = tempfile::tempdir().unwrap();
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let manifest = run(Tier::Empty, 42, &dir.path().join("f"), false).unwrap();
    let epoch = manifest["epoch_ms"].as_u64().unwrap() as u128;
    assert!(epoch >= before, "epoch {epoch} before generation {before}");
    // Inside the 30-day retention window at boot: prune must not cut it.
    assert!(epoch + 29 * 86_400_000 > before);
}
