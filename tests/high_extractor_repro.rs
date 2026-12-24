// Adversarial extractor timing bench (ignored; manual evidence
// for the extractor bound fix, regression tests live in
// `src/server/secret_detector/extractor.rs`).
// Run: cargo test --test high_extractor_repro -- --ignored --nocapture
// CASE=<name> selects one family; prints before running each size.
use omniroute_rust::server::secret_detector::{extract_union, extract_v3, Budget};
use std::time::{Duration, Instant};

fn bench(name: &str, text: &str) {
    eprintln!("start {name} chars={}", text.chars().count());
    let t0 = Instant::now();
    let ex = extract_union(text, Budget::default());
    let dt = t0.elapsed();
    let t0 = Instant::now();
    let ex3 = extract_v3(text, Budget::default());
    let dt3 = t0.elapsed();
    let t0 = Instant::now();
    let exd = extract_union(
        text,
        Budget {
            deadline: Some(Instant::now() + Duration::from_millis(50)),
            ..Budget::default()
        },
    );
    let dtd = t0.elapsed();
    eprintln!(
        "{name} chars={} union={dt:?} cands={} inc={} | v3={dt3:?} cands={} inc={} | deadline50ms={dtd:?} inc={}",
        text.chars().count(),
        ex.candidates.len(),
        ex.incomplete,
        ex3.candidates.len(),
        ex3.incomplete,
        exd.incomplete
    );
}

#[test]
#[ignore]
fn repro() {
    let case = std::env::var("CASE").unwrap_or_default();
    let run = |name: &str| case.is_empty() || case == name;
    if run("pem") {
        for n in [600usize, 1_200, 2_400, 4_800, 32_000] {
            bench(&format!("pem-repeat-{n}"), &"BEGIN ".repeat(n / 6));
        }
    }
    if run("pemcaps") {
        for n in [2_000usize, 4_000, 8_000, 16_000, 32_000] {
            bench(
                &format!("pem-capsrun-{n}"),
                &format!("begin {} PRIVATE KEY", "A".repeat(n)),
            );
        }
    }
    if run("cookie") {
        for n in [4_000usize, 8_000, 16_000, 32_000] {
            bench(
                &format!("cookie-name-{n}"),
                &format!("{}=Value12345", "cookie:".repeat(n / 7)),
            );
        }
    }
    if run("siblings") {
        bench("label-spam", &"password: Value12345x ".repeat(1_400));
        bench("prose-spam", &"password is Value12345x ".repeat(1_300));
        bench("fallback-spam", &"password".repeat(4_000));
        bench(
            "b64-lines",
            &format!("private\n{}", format!("{}\n", "A".repeat(40)).repeat(700)),
        );
        bench(
            "b64-longline",
            &format!(
                "private\n{}\n{}\n{}",
                "A".repeat(10_000),
                "B".repeat(10_000),
                "C".repeat(10_000)
            ),
        );
        bench("quote-spam", &"\"".repeat(32_000));
        bench("still-spam", &"password still Value12345x ".repeat(1_100));
        bench("xml-spam", &"<password>Value12345x</password>".repeat(900));
        bench("query-spam", &"?api_key=Value12345x".repeat(1_500));
        bench("sql-spam", &"identified by 'Value12345x' ".repeat(1_100));
        bench("vf-spam", &"Value12345x is the password ".repeat(1_100));
        bench(
            "array-spam",
            &format!("api_key = [{}]", "\"Value12345x\", ".repeat(1_800)),
        );
        bench("concat-spam", &"\"sk-\" + \"Value12345x\" ".repeat(1_300));
        bench("decode-spam", &"YWE9YmI6".repeat(4_000));
        bench("escape-spam", &"\\x41".repeat(8_000));
        bench("joined-spam", &"a b c d e f g h ".repeat(2_000));
        bench("cli-spam", &"--password Value12345x ".repeat(1_300));
        bench("huge-input", &"a ".repeat(500_000));
        bench(
            "spaces-after-label",
            &format!("password{}", " ".repeat(32_000)),
        );
        bench(
            "cookie-session-long",
            &format!("{}session=Value12345", "cookie:".repeat(4_000)),
        );
        bench("pem-normal", "-----BEGIN RSA PRIVATE KEY-----");
        bench(
            "pem-many-normal",
            &"-----BEGIN RSA PRIVATE KEY----- ".repeat(900),
        );
    }
}
