use omniroute_rust::compression::fidelity::{
    cf_probe_plan, corpus_manifest, parse_cf_results, render_report, results_json, run_audit,
    DEFAULT_CF_MAX_NEURONS, DEFAULT_ITEMS_PER_SHAPE, DEFAULT_SEED,
};
use std::process::ExitCode;

fn usage() -> String {
    "usage: compression_fidelity [--out <report.md>] [--seed <u64>] [--items-per-shape <n>] [--manifest <manifest.json>] [--results-json <results.json>] [--cf-probes <probes.json>] [--cf-max-neurons <n>] [--cf-presets <off,safe,balanced,strong,max>] [--cf-results <results.json>]".to_string()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out_path: Option<String> = None;
    let mut seed = DEFAULT_SEED;
    let mut items_per_shape = DEFAULT_ITEMS_PER_SHAPE;
    let mut cf_probes_path: Option<String> = None;
    let mut cf_max_neurons = DEFAULT_CF_MAX_NEURONS;
    let mut cf_presets: Vec<String> = Vec::new();
    let mut cf_results_path: Option<String> = None;
    let mut manifest_path: Option<String> = None;
    let mut results_json_path: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = args.get(index + 1).cloned();
        let take_value = |value: Option<String>| -> Result<String, String> {
            value.ok_or_else(|| format!("missing value for {flag}\n{}", usage()))
        };
        let parsed = match flag {
            "--out" => take_value(value).map(|value| out_path = Some(value)),
            "--seed" => take_value(value).and_then(|value| {
                value
                    .parse::<u64>()
                    .map(|parsed| seed = parsed)
                    .map_err(|_| format!("invalid --seed value\n{}", usage()))
            }),
            "--items-per-shape" => take_value(value).and_then(|value| {
                value
                    .parse::<usize>()
                    .ok()
                    .filter(|parsed| *parsed > 0 && *parsed <= 100)
                    .map(|parsed| items_per_shape = parsed)
                    .ok_or_else(|| format!("invalid --items-per-shape value\n{}", usage()))
            }),
            "--cf-probes" => take_value(value).map(|value| cf_probes_path = Some(value)),
            "--cf-max-neurons" => take_value(value).and_then(|value| {
                value
                    .parse::<u64>()
                    .map(|parsed| cf_max_neurons = parsed)
                    .map_err(|_| format!("invalid --cf-max-neurons value\n{}", usage()))
            }),
            "--cf-presets" => take_value(value).map(|value| {
                cf_presets = value
                    .split(',')
                    .map(|name| name.trim().to_string())
                    .filter(|name| !name.is_empty())
                    .collect()
            }),
            "--cf-results" => take_value(value).map(|value| cf_results_path = Some(value)),
            "--manifest" => take_value(value).map(|value| manifest_path = Some(value)),
            "--results-json" => take_value(value).map(|value| results_json_path = Some(value)),
            "--help" | "-h" => {
                println!("{}", usage());
                return ExitCode::SUCCESS;
            }
            _ => Err(format!("unknown argument {flag}\n{}", usage())),
        };
        if let Err(error) = parsed {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
        index += 2;
    }
    let results = run_audit(seed, items_per_shape);
    for (path, label, text) in [
        (
            &manifest_path,
            "manifest",
            serde_json::to_string_pretty(&corpus_manifest(&results)),
        ),
        (
            &results_json_path,
            "results JSON",
            serde_json::to_string_pretty(&results_json(&results)),
        ),
    ] {
        if let Some(path) = path {
            let text = match text {
                Ok(text) => text,
                Err(error) => {
                    eprintln!("failed to serialize {label}: {error}");
                    return ExitCode::FAILURE;
                }
            };
            if let Err(error) = std::fs::write(path, format!("{text}\n")) {
                eprintln!("failed to write {path}: {error}");
                return ExitCode::FAILURE;
            }
            eprintln!("wrote {label} to {path}");
        }
    }
    if let Some(path) = &cf_probes_path {
        let preset_names: Vec<&str> = cf_presets.iter().map(String::as_str).collect();
        let plan = cf_probe_plan(&results, cf_max_neurons, &preset_names);
        let text = match serde_json::to_string_pretty(&plan) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("failed to serialize CF probe plan: {error}");
                return ExitCode::FAILURE;
            }
        };
        if let Err(error) = std::fs::write(path, format!("{text}\n")) {
            eprintln!("failed to write {path}: {error}");
            return ExitCode::FAILURE;
        }
        eprintln!(
            "wrote {} CF probes to {path}; planning estimate {} of {} neurons",
            plan.probes.len(),
            plan.estimated_neurons,
            plan.max_neurons
        );
    }
    let cf_results = match &cf_results_path {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(text) => match parse_cf_results(&text) {
                Ok(parsed) => Some(parsed),
                Err(error) => {
                    eprintln!("failed to parse {path}: {error}");
                    return ExitCode::FAILURE;
                }
            },
            Err(error) => {
                eprintln!("failed to read {path}: {error}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    let report = render_report(&results, cf_results.as_ref());
    match out_path {
        Some(path) => match std::fs::write(&path, &report) {
            Ok(()) => {
                eprintln!(
                    "wrote report to {path}: {} items, {} preset rows",
                    results.corpus.len(),
                    results.rows.len()
                );
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("failed to write {path}: {error}");
                ExitCode::FAILURE
            }
        },
        None => {
            print!("{report}");
            ExitCode::SUCCESS
        }
    }
}
