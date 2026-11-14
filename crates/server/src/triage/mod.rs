//! Budgeted triage agent (P3 D3, docs/adr/0008): for a new or regressed issue, ask a model for
//! ranked root-cause hypotheses grounded only in evidence Argus holds.
//!
//! The rules this module exists to enforce:
//! * **Off by default**, per project; unavailable without a provider key on the deployment.
//! * **Evidence only.** The model sees what the read API returns for the one project of the run
//!   (`evidence`), through the same functions the HTTP handlers and the MCP bridge use.
//! * **Untrusted input.** Everything captured from applications is wrapped and labelled as data;
//!   the tool set is fixed in code and read-only, so nothing a model reads can widen it.
//! * **Checkable output.** A hypothesis is stored only if it cites at least one reference that
//!   Argus itself returned during the run (`output`).
//! * **Hard monthly cap.** Every model call first reserves its worst-case cost (`engine`,
//!   `argus_storage_postgres::triage`); a call that does not fit is not made.

pub mod anthropic;
pub mod api;
pub mod engine;
#[cfg(test)]
mod engine_tests;
pub mod eval;
pub mod evidence;
pub mod fake;
pub mod job;
pub mod output;
pub mod provider;

use argus_storage_postgres::triage as store;
use argus_storage_postgres::{StorageError, Tx};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

pub use job::run_job;

/// Default model of a project that enables triage without naming one.
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";
/// First round plus at most two research rounds (RFC §14 budget policy).
pub const MAX_ROUNDS: u8 = 3;
/// Bumped whenever the system prompt, the tool set or the evidence wrapping changes; stored
/// with every run so results can be compared across prompt generations.
pub const PROMPT_VERSION: i32 = 8;
pub const MAX_BUDGET_USD_CENTS: u32 = 1_000_000;
const LEVELS: &[&str] = &["debug", "info", "warning", "error", "fatal"];
/// Lifecycle moments that may start the ONE automatic run of an issue's fingerprint group. A
/// regression starts it only when the group never had one (for example an issue that was new
/// before triage was turned on); a group is never triaged twice automatically (docs/adr/0041 §5).
pub const TRIGGERS: &[&str] = &["new_issue", "regression"];
const FIELDS: &[&str] = &["enabled", "monthly_budget_usd_cents", "max_rounds", "min_level", "triggers", "model"];

fn default_rounds() -> u8 {
    MAX_ROUNDS
}
fn default_level() -> String {
    "error".into()
}
fn default_triggers() -> Vec<String> {
    TRIGGERS.iter().map(|t| t.to_string()).collect()
}
fn default_model() -> String {
    DEFAULT_MODEL.into()
}

/// Per-project triage settings, stored under `projects.settings.triage`. Absent = disabled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriageSettings {
    #[serde(default)]
    pub enabled: bool,
    /// Hard cap on model spend per calendar month (UTC), in USD cents.
    #[serde(default)]
    pub monthly_budget_usd_cents: u32,
    /// Model calls per run: the first answer plus up to two research rounds with tools.
    #[serde(default = "default_rounds")]
    pub max_rounds: u8,
    /// Automatic runs only for issues whose triggering event is at least this severe.
    #[serde(default = "default_level")]
    pub min_level: String,
    /// Which lifecycle events start a run on their own: `new_issue`, `regression`.
    #[serde(default = "default_triggers")]
    pub triggers: Vec<String>,
    #[serde(default = "default_model")]
    pub model: String,
}

impl Default for TriageSettings {
    fn default() -> Self {
        TriageSettings {
            enabled: false,
            monthly_budget_usd_cents: 0,
            max_rounds: default_rounds(),
            min_level: default_level(),
            triggers: default_triggers(),
            model: default_model(),
        }
    }
}

impl TriageSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.monthly_budget_usd_cents > MAX_BUDGET_USD_CENTS {
            return Err(format!("monthly_budget_usd_cents must be 0..={MAX_BUDGET_USD_CENTS}"));
        }
        // An enabled agent without a budget could only ever answer "budget exhausted".
        if self.enabled && self.monthly_budget_usd_cents == 0 {
            return Err("monthly_budget_usd_cents must be greater than 0 to enable triage (it is the hard monthly cap)".into());
        }
        if !(1..=MAX_ROUNDS).contains(&self.max_rounds) {
            return Err(format!("max_rounds must be 1..={MAX_ROUNDS} (the first round plus at most {} research rounds)", MAX_ROUNDS - 1));
        }
        if !LEVELS.contains(&self.min_level.as_str()) {
            return Err(format!("min_level must be one of {}", LEVELS.join("|")));
        }
        if let Some(bad) = self.triggers.iter().find(|t| !TRIGGERS.contains(&t.as_str())) {
            return Err(format!("triggers: unknown trigger {bad:?} (allowed: {})", TRIGGERS.join(", ")));
        }
        let model_ok = !self.model.is_empty() && self.model.len() <= 100 && self.model.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._:@".contains(&b));
        if !model_ok {
            return Err("model must be a model id (1..100 characters of letters, digits and -._:@)".into());
        }
        Ok(())
    }

    /// Parses an API body. Unknown fields are refused: a typo must not read as a default.
    pub fn from_body(body: &Value) -> Result<TriageSettings, String> {
        let obj = body.as_object().ok_or("body must be a JSON object")?;
        if let Some(unknown) = obj.keys().find(|k| !FIELDS.contains(&k.as_str())) {
            return Err(format!("unknown field {unknown:?} (allowed: {})", FIELDS.join(", ")));
        }
        let mut settings: TriageSettings = serde_json::from_value(body.clone()).map_err(|e| e.to_string())?;
        settings.triggers.sort();
        settings.triggers.dedup();
        settings.validate()?;
        Ok(settings)
    }

    /// Reads the stored value. Fails closed: settings this binary cannot read mean "disabled",
    /// because the alternative would be spending money on a guess.
    pub fn from_stored(stored: Option<Value>) -> Result<TriageSettings, String> {
        let Some(v) = stored else { return Ok(TriageSettings::default()) };
        let settings: TriageSettings = serde_json::from_value(v).map_err(|e| e.to_string())?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn budget_micro_usd(&self) -> i64 {
        i64::from(self.monthly_budget_usd_cents) * 10_000
    }

    /// Whether an automatic trigger of this kind and severity starts a run.
    pub fn accepts(&self, trigger: &str, level: &str) -> bool {
        let rank = |l: &str| LEVELS.iter().position(|x| *x == l);
        self.enabled && self.triggers.iter().any(|t| t == trigger) && rank(level).unwrap_or(3) >= rank(&self.min_level).unwrap_or(3)
    }
}

// ---------------------------------------------------------------------------------------------
// Prices
// ---------------------------------------------------------------------------------------------

/// USD per million tokens, as the provider's price list states them.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
    /// Tokens written to the prompt cache with the default 5-minute lifetime. Argus does not
    /// request caching; priced if reported.
    #[serde(default)]
    pub cache_write: Option<f64>,
    /// Tokens written with the 1-hour lifetime (2 × base input on the 2026-11-14 price list).
    /// Absent: 2 × `input`.
    #[serde(default)]
    pub cache_write_1h: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct ModelPrice {
    #[serde(flatten)]
    pub base: Rates,
    /// Some models charge more once the prompt passes a size: `(prompt tokens, rates above it)`.
    #[serde(default)]
    pub long_prompt_over_tokens: Option<u64>,
    #[serde(default)]
    pub long_prompt: Option<Rates>,
    /// Fast mode `(input, output)` USD per MTok, for the models that have it. Argus never asks for
    /// fast mode; a response that reports it is priced here (cache multipliers on top, like the
    /// provider), or at 2 × every rate when the table has no fast price.
    #[serde(default)]
    pub fast: Option<(f64, f64)>,
}

/// US-only inference (`inference_geo`) costs 1.1 × every rate on current models. Argus never sends
/// the parameter, but a workspace can default to it, so a reservation assumes it and a response
/// that reports `us` is priced with it.
pub const US_GEO_MULTIPLIER: f64 = 1.1;
/// Fast mode costs this many times the standard rates where the table names no fast price (every
/// model that has fast mode on the 2026-11-14 list is at exactly 2 ×).
pub const FAST_MULTIPLIER: f64 = 2.0;

/// Token counts of one model call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// All cache writes (both lifetimes), as `usage.cache_creation_input_tokens` reports them.
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    /// The part of the cache writes with the 1-hour lifetime (`usage.cache_creation.ephemeral_1h_input_tokens`).
    pub cache_creation_1h_input_tokens: u64,
    /// `usage.inference_geo` said `us`: US-only inference, 1.1 × every rate.
    pub us_only: bool,
    /// `usage.speed` said `fast`.
    pub fast: bool,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
        self.cache_read_input_tokens += other.cache_read_input_tokens;
        self.cache_creation_1h_input_tokens += other.cache_creation_1h_input_tokens;
        self.us_only |= other.us_only;
        self.fast |= other.fast;
    }
}

impl ModelPrice {
    fn rates_for(&self, prompt_tokens: u64) -> Rates {
        match (self.long_prompt_over_tokens, self.long_prompt) {
            (Some(limit), Some(long)) if prompt_tokens > limit => long,
            _ => self.base,
        }
    }

    /// Cost of a call in micro-USD, rounded up: the budget never under-counts.
    pub fn cost_micro_usd(&self, u: &Usage) -> i64 {
        let prompt = u.input_tokens + u.cache_creation_input_tokens + u.cache_read_input_tokens;
        let r = self.rates_for(prompt);
        let write_5m = r.cache_write.unwrap_or(r.input * 2.0);
        let write_1h = r.cache_write_1h.unwrap_or(r.input * 2.0);
        let read = r.cache_read.unwrap_or(r.input);
        // Fast mode replaces the input and output prices; the cache prices keep their ratio to input.
        let (input_scale, output_rate) = match (u.fast, self.fast) {
            (false, _) => (1.0, r.output),
            (true, Some((fi, fo))) if r.input > 0.0 => (fi / r.input, fo),
            (true, _) => (FAST_MULTIPLIER, r.output * FAST_MULTIPLIER),
        };
        let geo = if u.us_only { US_GEO_MULTIPLIER } else { 1.0 };
        let one_hour = u.cache_creation_1h_input_tokens.min(u.cache_creation_input_tokens);
        let five_minutes = u.cache_creation_input_tokens - one_hour;
        // USD per MTok × tokens = micro-USD.
        let cost = (u.input_tokens as f64 * r.input * input_scale
            + u.output_tokens as f64 * output_rate
            + five_minutes as f64 * write_5m * input_scale
            + one_hour as f64 * write_1h * input_scale
            + u.cache_read_input_tokens as f64 * read * input_scale)
            * geo;
        // Float noise below a thousandth of a micro-dollar (260,000 × 1.1) must not round up a whole unit.
        ((cost * 1000.0).round() / 1000.0).ceil() as i64
    }

    /// Worst case of a call that sends at most `input_tokens` and may answer `max_output_tokens`,
    /// with the US-only multiplier assumed (a workspace may default to it).
    pub fn worst_case_micro_usd(&self, input_tokens: u64, max_output_tokens: u32) -> i64 {
        self.cost_micro_usd(&Usage { input_tokens, output_tokens: u64::from(max_output_tokens), us_only: true, ..Default::default() })
    }
}

/// Model id → price. Built in for the models below; an operator overrides or extends it with
/// `ARGUS_TRIAGE_PRICES`. A model without a price cannot be enabled: without one the cap is
/// not enforceable.
#[derive(Debug, Clone, PartialEq)]
pub struct PriceTable(BTreeMap<String, ModelPrice>);

/// The provider's published list prices this table was copied from, and when.
pub const PRICES_AS_OF: &str = "2026-11-14 (platform.claude.com/docs/en/about-claude/pricing: base input, 5-minute and 1-hour cache writes, cache reads, output, fast mode, US-only inference 1.1 ×, Haiku 5.5 long-prompt prices)";

impl Default for PriceTable {
    fn default() -> Self {
        // (input, output, 5-minute cache write, 1-hour cache write, cache read), USD per MTok.
        let flat = |input, output, cache_write, cache_write_1h, cache_read| ModelPrice {
            base: Rates { input, output, cache_write: Some(cache_write), cache_write_1h: Some(cache_write_1h), cache_read: Some(cache_read) },
            long_prompt_over_tokens: None,
            long_prompt: None,
            fast: None,
        };
        let with_fast = |p: ModelPrice, input, output| ModelPrice { fast: Some((input, output)), ..p };
        let mut m = BTreeMap::new();
        m.insert("claude-sonnet-5-5".to_string(), flat(2.0, 10.0, 2.5, 4.0, 0.10));
        m.insert("claude-sonnet-5".to_string(), flat(2.0, 10.0, 2.5, 4.0, 0.20));
        m.insert("claude-opus-5-5".to_string(), with_fast(flat(4.0, 20.0, 5.0, 8.0, 0.20), 8.0, 40.0));
        m.insert("claude-opus-5".to_string(), with_fast(flat(5.0, 25.0, 6.25, 10.0, 0.50), 10.0, 50.0));
        m.insert("claude-fable-5-2".to_string(), with_fast(flat(8.0, 40.0, 10.0, 16.0, 0.20), 16.0, 80.0));
        m.insert("claude-fable-5-1".to_string(), flat(10.0, 50.0, 12.5, 20.0, 0.25));
        m.insert("claude-fable-5".to_string(), flat(10.0, 50.0, 12.5, 20.0, 1.0));
        m.insert(
            "claude-haiku-5-5".to_string(),
            ModelPrice {
                base: Rates { input: 0.10, output: 0.50, cache_write: Some(0.125), cache_write_1h: Some(0.20), cache_read: Some(0.01) },
                long_prompt_over_tokens: Some(100_000),
                long_prompt: Some(Rates { input: 0.50, output: 2.50, cache_write: Some(0.625), cache_write_1h: Some(1.0), cache_read: Some(0.05) }),
                fast: None,
            },
        );
        PriceTable(m)
    }
}

impl PriceTable {
    /// Defaults merged with an operator override: a JSON object
    /// `{"<model id>": {"input": 2.0, "output": 10.0, "cache_write": 2.5, "cache_read": 0.1}}`
    /// in USD per million tokens.
    pub fn with_overrides(json: Option<&str>) -> Result<PriceTable, String> {
        let mut table = PriceTable::default();
        let Some(json) = json.map(str::trim).filter(|j| !j.is_empty()) else { return Ok(table) };
        let overrides: BTreeMap<String, ModelPrice> = serde_json::from_str(json).map_err(|e| format!("not a model → price object: {e}"))?;
        for (model, price) in overrides {
            let rates = [Some(price.base), price.long_prompt];
            let ok = |v: f64| v.is_finite() && (0.0..=10_000.0).contains(&v);
            let all_ok = rates
                .iter()
                .flatten()
                .all(|r| ok(r.input) && ok(r.output) && r.cache_write.is_none_or(ok) && r.cache_write_1h.is_none_or(ok) && r.cache_read.is_none_or(ok))
                && price.fast.is_none_or(|(i, o)| ok(i) && ok(o));
            if !all_ok || price.long_prompt_over_tokens.is_some() != price.long_prompt.is_some() {
                return Err(format!("price of {model:?} is not valid (USD per million tokens, 0..=10000; long_prompt needs long_prompt_over_tokens)"));
            }
            table.0.insert(model, price);
        }
        Ok(table)
    }

    pub fn get(&self, model: &str) -> Option<&ModelPrice> {
        self.0.get(model)
    }

    pub fn models(&self) -> Vec<&str> {
        self.0.keys().map(String::as_str).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Deployment configuration
// ---------------------------------------------------------------------------------------------

/// What the server needs to know to accept triage settings: whether a provider key exists on
/// the deployment and which models have a price.
#[derive(Debug, Clone, Default)]
pub struct Availability {
    pub provider_configured: bool,
    pub prices: PriceTable,
}

/// What the worker needs to run triage: the provider client and the price table.
#[derive(Clone)]
pub struct TriageRuntime {
    pub provider: Arc<dyn provider::Provider>,
    pub prices: PriceTable,
    /// `max_tokens` of every model call; with the request size it bounds what a call can cost.
    pub max_output_tokens: u32,
    /// How long a reservation counts if its call never settles (worker killed mid-call).
    pub reservation_ttl_secs: f64,
}

impl std::fmt::Debug for TriageRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TriageRuntime").field("provider", &self.provider.name()).field("max_output_tokens", &self.max_output_tokens).finish_non_exhaustive()
    }
}

pub const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 16_000;

impl TriageRuntime {
    pub fn new(provider: Arc<dyn provider::Provider>, prices: PriceTable) -> Self {
        TriageRuntime { provider, prices, max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS, reservation_ttl_secs: 1200.0 }
    }
}

/// Deployment settings as read from the environment by `argus server` / `argus worker`.
#[derive(Debug, Clone)]
pub struct EnvConfig {
    pub availability: Availability,
    pub runtime: Option<TriageRuntime>,
}

/// The deployment's triage variables as read from the environment. Empty strings mean unset
/// (what a compose file passes for a missing variable).
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvParts<'a> {
    /// `ARGUS_TRIAGE_ANTHROPIC_API_KEY`
    pub api_key: Option<&'a str>,
    /// `ARGUS_TRIAGE_ANTHROPIC_BASE_URL`
    pub base_url: Option<&'a str>,
    /// `ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID`: sent as `anthropic-workspace-id`; required by the
    /// provider for an API key that is not scoped to a workspace.
    pub workspace_id: Option<&'a str>,
    /// `ARGUS_TRIAGE_PRICES`
    pub prices: Option<&'a str>,
    /// `ARGUS_TRIAGE_TIMEOUT_SECS`
    pub timeout_secs: Option<u64>,
}

impl EnvConfig {
    pub fn from_parts(parts: EnvParts<'_>) -> Result<EnvConfig, String> {
        let prices = PriceTable::with_overrides(parts.prices).map_err(|e| format!("ARGUS_TRIAGE_PRICES: {e}"))?;
        let key = parts.api_key.map(str::trim).filter(|k| !k.is_empty());
        let Some(key) = key else {
            return Ok(EnvConfig { availability: Availability { provider_configured: false, prices }, runtime: None });
        };
        let timeout = parts.timeout_secs.unwrap_or(anthropic::DEFAULT_TIMEOUT_SECS).clamp(10, 900);
        let client = anthropic::AnthropicProvider::new(
            key,
            parts.base_url.map(str::trim).filter(|u| !u.is_empty()),
            parts.workspace_id,
            std::time::Duration::from_secs(timeout),
        )?;
        let mut runtime = TriageRuntime::new(Arc::new(client), prices.clone());
        // A reservation must outlive the slowest possible call (every retry timing out) with room to settle.
        runtime.reservation_ttl_secs = (timeout * u64::from(anthropic::MAX_RETRIES + 1) + 180) as f64;
        Ok(EnvConfig { availability: Availability { provider_configured: true, prices }, runtime: Some(runtime) })
    }
}

/// Starts a run for an issue that was just created or just regressed, if the project asked for
/// it. Runs in the worker's transaction that made the issue transition, so the run request and
/// the transition commit together. Returns whether a run was queued.
pub async fn request_automatic(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    trigger: &str,
    level: &str,
    delay_secs: f64,
) -> Result<bool, StorageError> {
    let settings = match TriageSettings::from_stored(store::get_settings(tx, project_id).await?) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(%project_id, error = %e, "stored triage settings are unreadable; triage stays off for the project");
            return Ok(false);
        }
    };
    if !settings.accepts(trigger, level) {
        return Ok(false);
    }
    // A short delay lets the rest of the batch (timeline, trace, session rollup) be processed
    // before the evidence is read.
    let run_at = (delay_secs > 0.0).then(|| chrono::Utc::now() + chrono::Duration::milliseconds((delay_secs * 1000.0) as i64));
    // At most one automatic run per fingerprint group, ever (docs/adr/0041 §5): a regression of an
    // issue that was triaged when it was new, or of the v1 issue a v2 issue was split from, costs
    // nothing more. A manual run stays possible.
    let requested = store::request_automatic_run(tx, tenant_id, project_id, issue_id, trigger, &format!("system:{trigger}"), run_at).await?;
    if let store::Requested::GroupHadRun(run) = requested {
        tracing::debug!(%issue_id, %run, trigger, "triage: the issue's fingerprint group already had its automatic run");
    }
    Ok(matches!(requested, store::Requested::Queued(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_are_off_by_default_and_validated() {
        let d = TriageSettings::from_stored(None).unwrap();
        assert!(!d.enabled);
        assert_eq!((d.max_rounds, d.model.as_str(), d.min_level.as_str()), (3, DEFAULT_MODEL, "error"));
        assert!(!d.accepts("new_issue", "fatal"), "a project that never configured triage triggers nothing");

        let s = TriageSettings::from_body(&json!({ "enabled": true, "monthly_budget_usd_cents": 2000, "triggers": ["regression", "regression"] })).unwrap();
        assert_eq!(s.triggers, ["regression"]);
        assert_eq!(s.budget_micro_usd(), 20_000_000);
        assert!(s.accepts("regression", "error") && s.accepts("regression", "fatal"));
        assert!(!s.accepts("new_issue", "fatal"), "trigger not selected");
        assert!(!s.accepts("regression", "warning"), "below min_level");

        for (body, needle) in [
            (json!({ "enabled": true }), "greater than 0"),
            (json!({ "enabled": true, "monthly_budget_usd_cents": 100, "max_rounds": 4 }), "max_rounds"),
            (json!({ "max_rounds": 0 }), "max_rounds"),
            (json!({ "min_level": "loud" }), "min_level"),
            (json!({ "triggers": ["spike"] }), "unknown trigger"),
            (json!({ "model": "claude sonnet" }), "model"),
            (json!({ "budget": 5 }), "unknown field"),
            (json!({ "monthly_budget_usd_cents": 1_000_001 }), "monthly_budget_usd_cents"),
        ] {
            let err = TriageSettings::from_body(&body).unwrap_err();
            assert!(err.contains(needle), "{body}: {err}");
        }
        // Unreadable stored settings never enable anything.
        assert!(TriageSettings::from_stored(Some(json!({ "enabled": true, "max_rounds": 9, "monthly_budget_usd_cents": 5 }))).is_err());
    }

    #[test]
    fn cost_is_priced_from_reported_usage_and_rounded_up() {
        let prices = PriceTable::default();
        let sonnet = prices.get("claude-sonnet-5-5").unwrap();
        // 12,000 input at $2/MTok + 1,500 output at $10/MTok = $0.024 + $0.015.
        assert_eq!(sonnet.cost_micro_usd(&Usage { input_tokens: 12_000, output_tokens: 1_500, ..Default::default() }), 39_000);
        // Cache tokens are priced at their own rates when a provider reports them.
        let cached = Usage { cache_creation_input_tokens: 1_000_000, cache_read_input_tokens: 1_000_000, ..Default::default() };
        assert_eq!(sonnet.cost_micro_usd(&cached), 2_600_000);
        // 1-hour cache writes cost 2 × base input, not the 5-minute rate (price check 2026-11-14).
        let one_hour = Usage { cache_creation_input_tokens: 1_000_000, cache_creation_1h_input_tokens: 1_000_000, ..Default::default() };
        assert_eq!(sonnet.cost_micro_usd(&one_hour), 4_000_000);
        // US-only inference: 1.1 × every rate; fast mode: the model's fast price (Opus 5.5: 8 / 40).
        let plain = Usage { input_tokens: 1_000_000, output_tokens: 100_000, ..Default::default() };
        let opus = prices.get("claude-opus-5-5").unwrap();
        assert_eq!(opus.cost_micro_usd(&plain), 6_000_000);
        assert_eq!(opus.cost_micro_usd(&Usage { us_only: true, ..plain }), 6_600_000);
        assert_eq!(opus.cost_micro_usd(&Usage { fast: true, ..plain }), 12_000_000);
        // A fast answer from a model without a fast price is charged 2 × rather than the standard rate.
        assert_eq!(sonnet.cost_micro_usd(&Usage { fast: true, ..plain }), 6_000_000);
        // A fraction of a micro-dollar rounds up, never down.
        assert_eq!(prices.get("claude-haiku-5-5").unwrap().cost_micro_usd(&Usage { input_tokens: 1, ..Default::default() }), 1);
        // The reservation assumes US-only inference (a workspace may default to it): 1.1 × 260,000.
        assert_eq!(sonnet.worst_case_micro_usd(50_000, 16_000), 286_000);

        // Tiered model: the whole call is priced at the long-prompt rates once the prompt passes the limit.
        let haiku = prices.get("claude-haiku-5-5").unwrap();
        assert_eq!(haiku.cost_micro_usd(&Usage { input_tokens: 100_000, output_tokens: 1_000, ..Default::default() }), 10_500);
        assert_eq!(haiku.cost_micro_usd(&Usage { input_tokens: 100_001, output_tokens: 1_000, ..Default::default() }), 52_501);
    }

    #[test]
    fn operators_can_override_and_extend_prices() {
        let t = PriceTable::with_overrides(Some(r#"{"claude-sonnet-5-5": {"input": 3, "output": 15}, "my-proxy-model": {"input": 1, "output": 2}}"#)).unwrap();
        assert_eq!(t.get("claude-sonnet-5-5").unwrap().cost_micro_usd(&Usage { input_tokens: 1_000_000, output_tokens: 0, ..Default::default() }), 3_000_000);
        assert!(t.get("my-proxy-model").is_some() && t.get("claude-opus-5-5").is_some());
        assert!(t.get("unknown-model").is_none());
        assert!(PriceTable::with_overrides(Some("  ")).unwrap() == PriceTable::default());
        for bad in [r#"{"m": {"input": -1, "output": 1}}"#, r#"{"m": {"input": 1}}"#, "[]", r#"{"m": {"input": 1, "output": 1, "long_prompt_over_tokens": 5}}"#]
        {
            assert!(PriceTable::with_overrides(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn without_a_key_there_is_no_runtime() {
        let key = |k: &'static str| EnvParts { api_key: Some(k), ..Default::default() };
        let none = EnvConfig::from_parts(key("  ")).unwrap();
        assert!(!none.availability.provider_configured && none.runtime.is_none());
        let some = EnvConfig::from_parts(EnvParts { timeout_secs: Some(60), ..key("sk-ant-test") }).unwrap();
        assert!(some.availability.provider_configured);
        let rt = some.runtime.unwrap();
        assert_eq!(rt.provider.name(), "anthropic");
        assert!(rt.reservation_ttl_secs >= 60.0 * 3.0);
        assert!(!format!("{rt:?}").contains("sk-ant-test"), "the key never reaches Debug output");
        assert!(
            EnvConfig::from_parts(EnvParts { base_url: Some("http://example.com"), ..key("k") }).is_err(),
            "plain http to a remote host would leak the key"
        );
        assert!(EnvConfig::from_parts(EnvParts { prices: Some("nope"), ..Default::default() }).unwrap_err().contains("ARGUS_TRIAGE_PRICES"));
        // The workspace id is checked when the deployment starts, and an empty one means unset.
        assert!(
            EnvConfig::from_parts(EnvParts { workspace_id: Some("not-a-workspace"), ..key("k") }).unwrap_err().contains("ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID")
        );
        assert!(EnvConfig::from_parts(EnvParts { workspace_id: Some(""), ..key("k") }).is_ok());
        assert!(EnvConfig::from_parts(EnvParts { workspace_id: Some("wrkspc_01JwQvzr7rXLA5AGx3HKfFUJ"), ..key("k") }).is_ok());
    }
}
