//! `argus triage-eval`: runs the triage agent over the evaluation set (scripts/triage-eval,
//! docs/adr/0036) with the deterministic stub or the real provider, and prints the scorecard.

use anyhow::{Context, bail};
use argus_server::triage::eval::{self, EvalBudget, EvalSettings};
use argus_server::triage::provider::Provider;
use argus_server::triage::{EnvConfig, EnvParts, PriceTable};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Options {
    pub cases: PathBuf,
    pub only: Vec<String>,
    pub provider: String,
    pub model: String,
    pub max_total_usd: f64,
    pub max_rounds: u8,
    pub out: Option<PathBuf>,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub workspace_id: Option<String>,
    pub prices: Option<String>,
}

fn load(dir: &Path, only: &[String]) -> anyhow::Result<Vec<Value>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("cannot read {}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    let mut cases = Vec::new();
    for f in files {
        let case: Value = serde_json::from_slice(&std::fs::read(&f)?).with_context(|| format!("{} is not JSON", f.display()))?;
        eval::check_case(&case).map_err(|e| anyhow::anyhow!("{}: {e}", f.display()))?;
        if only.is_empty() || only.iter().any(|o| case["id"] == o.as_str()) {
            cases.push(case);
        }
    }
    if cases.is_empty() {
        bail!("no case selected in {}", dir.display());
    }
    Ok(cases)
}

pub async fn run(o: Options) -> anyhow::Result<()> {
    let cases = load(&o.cases, &o.only)?;
    let prices = PriceTable::with_overrides(o.prices.as_deref()).map_err(|e| anyhow::anyhow!("ARGUS_TRIAGE_PRICES: {e}"))?;
    let price = *prices.get(&o.model).with_context(|| format!("no price for model {:?}; add one with ARGUS_TRIAGE_PRICES", o.model))?;
    if !(o.max_total_usd.is_finite() && o.max_total_usd > 0.0 && o.max_total_usd <= 100.0) {
        bail!("--max-total-usd must be more than 0 and at most 100");
    }
    let cap = (o.max_total_usd * 1e6) as i64;
    let budget = EvalBudget::new(cap);
    let real = match o.provider.as_str() {
        "stub" => None,
        "anthropic" => {
            let config = EnvConfig::from_parts(EnvParts {
                api_key: o.api_key.as_deref(),
                base_url: o.base_url.as_deref(),
                workspace_id: o.workspace_id.as_deref(),
                prices: o.prices.as_deref(),
                timeout_secs: None,
            })
            .map_err(|e| anyhow::anyhow!("invalid triage configuration: {e}"))?;
            Some(config.runtime.context("--provider anthropic needs ARGUS_TRIAGE_ANTHROPIC_API_KEY")?.provider)
        }
        other => bail!("--provider must be stub or anthropic (got {other:?})"),
    };
    let mut results = Vec::new();
    for case in &cases {
        let stub = eval::stub_provider(case);
        let provider: &dyn Provider = match &real {
            Some(p) => p.as_ref(),
            None => stub.as_ref(),
        };
        let settings = EvalSettings {
            provider,
            provider_name: if real.is_some() { "anthropic" } else { "stub" },
            model: &o.model,
            price: &price,
            budget: &budget,
            max_rounds: o.max_rounds,
            max_output_tokens: argus_server::triage::DEFAULT_MAX_OUTPUT_TOKENS,
        };
        let result = eval::run_case(case, &settings).await;
        eprintln!(
            "{:<42} {:<16} {:<15} {} · ${:.4}",
            case["id"].as_str().unwrap_or(""),
            result["verdict"].as_str().unwrap_or(""),
            result["run"]["outcome"].as_str().unwrap_or(""),
            result["detail"].as_str().unwrap_or(""),
            result["run"]["cost_micro_usd"].as_i64().unwrap_or(0) as f64 / 1e6
        );
        let stop = result["run"]["outcome"] == "budget_exhausted";
        results.push(result);
        if stop {
            eprintln!("the evaluation's spending cap of ${:.2} is reached; the remaining cases were not run", o.max_total_usd);
            break;
        }
    }
    let card = eval::scorecard(&results, budget.ledger(), cap);
    print!("{}", eval::markdown(&card, &results));
    if let Some(out) = &o.out {
        let report = json!({ "scorecard": card, "model": o.model, "provider": o.provider, "prompt_version": argus_server::triage::PROMPT_VERSION,
                             "ran_at": chrono::Utc::now().to_rfc3339(), "results": results });
        std::fs::write(out, serde_json::to_string_pretty(&report)? + "\n").with_context(|| format!("cannot write {}", out.display()))?;
    }
    Ok(())
}
