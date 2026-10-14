use crate::ai_tools::models::{AiSession, TokenUsage};
use crate::ethics::manifest::{EnergyConfig, EnergyOverride};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Cache coefficients are Anthropic's price multipliers on uncached input,
/// the only public signal of what a cache write or read costs relative to
/// prefill. No published study measures either. They stay anchored to the
/// tier's input coefficient on purpose: if the price ratio tracks the cost
/// ratio, a better input figure should move them too.
pub const CACHE_WRITE_RATIO: f64 = 1.25;
pub const CACHE_READ_RATIO: f64 = 0.1;
pub const CACHE_SOURCE_NOTE: &str = "Anthropic price ratio; no published measurement";

/// The cache-read component's band, used in place of the tier's: a third to
/// three times the price ratio. Analyst-assigned, like every band here; it
/// is wide because cache reads are most of most estimates.
pub const CACHE_READ_BAND: (f64, f64) = (1.0 / 3.0, 3.0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnergyCoefficients {
    pub wh_per_1k_input: f64,
    pub wh_per_1k_output: f64,
    pub wh_per_1k_cache_create: f64,
    pub wh_per_1k_cache_read: f64,
    pub uncertainty_pct: f64,
    pub tier: String,
    pub source_note: String,
    /// Where both cache coefficients come from.
    pub cache_source_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEnergy {
    pub session_id: String,
    pub model: String,
    pub tier: String,
    pub input_wh: f64,
    pub output_wh: f64,
    pub cache_create_wh: f64,
    pub cache_read_wh: f64,
    pub total_wh: f64,
    pub uncertainty_pct: f64,
    /// Bounds: the tier's band on input, output and cache writes, and
    /// `CACHE_READ_BAND` on cache reads.
    #[serde(default)]
    pub low_wh: f64,
    #[serde(default)]
    pub high_wh: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEnergy {
    pub model: String,
    pub tier: String,
    pub sessions: u64,
    pub total_wh: f64,
    /// The tier's band; `low_wh`/`high_wh` are the model's actual range.
    pub uncertainty_pct: f64,
    pub tokens: TokenUsage,
    #[serde(default)]
    pub low_wh: f64,
    #[serde(default)]
    pub high_wh: f64,
    #[serde(default)]
    pub cache_read_wh: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnergyEstimate {
    pub period_days: u32,
    pub per_model: Vec<ModelEnergy>,
    pub per_session: Vec<SessionEnergy>,
    pub total_wh: f64,
    pub total_kwh: f64,
    pub blended_wh_per_1k_output: f64,
    pub uncertainty_range: (f64, f64),
    /// The part of `total_wh` that rests on the cache-read coefficient.
    #[serde(default)]
    pub cache_read_wh: f64,
    pub co2_kg: Option<f64>,
    pub grid_carbon_intensity: Option<f64>,
    pub water_liters: Option<f64>,
    pub water_liters_per_kwh: Option<f64>,
    pub methodology: String,
    /// Everyday equivalents chosen for this estimate's scale.
    #[serde(default)]
    pub comparisons: crate::analysis::comparisons::Comparisons,
    /// Sessions left out because no model produced output: API errors,
    /// rate limits, empty sessions. They cost nothing and would only add
    /// zero-Wh rows.
    #[serde(default)]
    pub excluded_sessions: u64,
}

struct TierDef {
    prefix: &'static str,
    tier: &'static str,
    wh_per_1k_output: f64,
    wh_per_1k_input: f64,
    uncertainty_pct: f64,
    source_note: &'static str,
}

fn tier_table() -> Vec<TierDef> {
    vec![
        TierDef { prefix: "claude-opus", tier: "frontier", wh_per_1k_output: 3.0, wh_per_1k_input: 0.60, uncertainty_pct: 100.0, source_note: "Jegham 2025 (o3: 7.03 Wh/short)" },
        TierDef { prefix: "claude-fable", tier: "large", wh_per_1k_output: 1.5, wh_per_1k_input: 0.30, uncertainty_pct: 50.0, source_note: "mdodkins 2026, Jegham 2025 (Sonnet 3.7: 0.84 Wh/short)" },
        TierDef { prefix: "claude-sonnet", tier: "large", wh_per_1k_output: 1.5, wh_per_1k_input: 0.30, uncertainty_pct: 50.0, source_note: "mdodkins 2026, Jegham 2025" },
        TierDef { prefix: "claude-haiku", tier: "medium", wh_per_1k_output: 0.5, wh_per_1k_input: 0.10, uncertainty_pct: 50.0, source_note: "Jegham 2025 (4o-mini: 0.42 Wh/short)" },
        TierDef { prefix: "gpt-4.1-nano", tier: "small", wh_per_1k_output: 0.15, wh_per_1k_input: 0.03, uncertainty_pct: 50.0, source_note: "Jegham 2025 (nano: 0.10 Wh/short)" },
        TierDef { prefix: "gpt-4o-mini", tier: "medium", wh_per_1k_output: 0.5, wh_per_1k_input: 0.10, uncertainty_pct: 50.0, source_note: "Jegham 2025" },
        TierDef { prefix: "gpt-4.1-mini", tier: "medium", wh_per_1k_output: 0.5, wh_per_1k_input: 0.10, uncertainty_pct: 50.0, source_note: "Jegham 2025" },
        TierDef { prefix: "gemini-flash", tier: "small", wh_per_1k_output: 0.15, wh_per_1k_input: 0.03, uncertainty_pct: 50.0, source_note: "IEA 2025 (Gemini: 0.24 Wh/query)" },
        TierDef { prefix: "gpt-4", tier: "large", wh_per_1k_output: 1.5, wh_per_1k_input: 0.30, uncertainty_pct: 50.0, source_note: "Jegham 2025" },
        // No published measurement exists for these; treated as GPT-4-class
        // with doubled uncertainty. The tier name says so.
        TierDef { prefix: "gpt-5", tier: "large (assumed)", wh_per_1k_output: 1.5, wh_per_1k_input: 0.30, uncertainty_pct: 100.0, source_note: "Assumed GPT-4-class; no published measurement for GPT-5" },
        TierDef { prefix: "gpt-6", tier: "large (assumed)", wh_per_1k_output: 1.5, wh_per_1k_input: 0.30, uncertainty_pct: 100.0, source_note: "Assumed GPT-4-class; no published measurement for GPT-6" },
        TierDef { prefix: "o3", tier: "reasoning", wh_per_1k_output: 5.0, wh_per_1k_input: 0.60, uncertainty_pct: 150.0, source_note: "Jegham 2025 (o3: 7.03 Wh/short)" },
        TierDef { prefix: "o1", tier: "reasoning", wh_per_1k_output: 5.0, wh_per_1k_input: 0.60, uncertainty_pct: 150.0, source_note: "Jegham 2025 (o1: 4.45 Wh/short)" },
    ]
}

fn build_coefficients(
    wh_per_1k_input: f64,
    wh_per_1k_output: f64,
    uncertainty_pct: f64,
    tier: &str,
    source_note: &str,
) -> EnergyCoefficients {
    EnergyCoefficients {
        wh_per_1k_input,
        wh_per_1k_output,
        wh_per_1k_cache_create: wh_per_1k_input * CACHE_WRITE_RATIO,
        wh_per_1k_cache_read: wh_per_1k_input * CACHE_READ_RATIO,
        uncertainty_pct,
        tier: tier.to_string(),
        source_note: source_note.to_string(),
        cache_source_note: CACHE_SOURCE_NOTE.to_string(),
    }
}

/// The sentence that travels with any printed estimate whose cache-read
/// share is visible (1% or more).
pub fn cache_read_note(cache_read_wh: f64, total_wh: f64) -> Option<String> {
    if total_wh <= 0.0 {
        return None;
    }
    let pct = cache_read_wh / total_wh * 100.0;
    (pct >= 1.0).then(|| {
        format!(
            "{:.0}% of this estimate rests on the cache-read coefficient, which no published study has measured.",
            pct
        )
    })
}

pub fn resolve_coefficients(
    model: &str,
    overrides: &BTreeMap<String, EnergyOverride>,
) -> EnergyCoefficients {
    if let Some(ov) = overrides.get(model) {
        for def in tier_table() {
            if model.starts_with(def.prefix) {
                let input = ov.wh_per_1k_input.unwrap_or(def.wh_per_1k_input);
                let output = ov.wh_per_1k_output.unwrap_or(def.wh_per_1k_output);
                return build_coefficients(input, output, def.uncertainty_pct, def.tier, def.source_note);
            }
        }
        let input = ov.wh_per_1k_input.unwrap_or(0.20);
        let output = ov.wh_per_1k_output.unwrap_or(1.0);
        return build_coefficients(input, output, 200.0, "unknown", "User override");
    }

    for def in tier_table() {
        if model.starts_with(def.prefix) {
            return build_coefficients(
                def.wh_per_1k_input,
                def.wh_per_1k_output,
                def.uncertainty_pct,
                def.tier,
                def.source_note,
            );
        }
    }

    build_coefficients(0.20, 1.0, 200.0, "unknown", "Blended estimate (model not in coefficient table)")
}

pub fn estimate_session_energy(session: &AiSession, coefficients: &EnergyCoefficients) -> SessionEnergy {
    let t = &session.tokens;
    let input_wh = t.input as f64 * coefficients.wh_per_1k_input / 1000.0;
    let output_wh = t.output as f64 * coefficients.wh_per_1k_output / 1000.0;
    let cache_create_wh = t.cache_creation as f64 * coefficients.wh_per_1k_cache_create / 1000.0;
    let cache_read_wh = t.cache_read as f64 * coefficients.wh_per_1k_cache_read / 1000.0;

    // The tier's band covers what it was measured for; cache reads carry
    // their own, since their coefficient was never measured at all.
    let tier_band = coefficients.uncertainty_pct / 100.0;
    let banded = input_wh + output_wh + cache_create_wh;

    SessionEnergy {
        session_id: session.session_id.clone(),
        model: session.model.clone().unwrap_or_else(|| "(unknown)".to_string()),
        tier: coefficients.tier.clone(),
        input_wh,
        output_wh,
        cache_create_wh,
        cache_read_wh,
        total_wh: banded + cache_read_wh,
        uncertainty_pct: coefficients.uncertainty_pct,
        low_wh: banded * (1.0 - tier_band).max(0.0) + cache_read_wh * CACHE_READ_BAND.0,
        high_wh: banded * (1.0 + tier_band) + cache_read_wh * CACHE_READ_BAND.1,
    }
}

pub fn estimate_total_energy(sessions: &[AiSession], config: &EnergyConfig) -> EnergyEstimate {
    let mut per_session = Vec::new();
    let mut by_model: BTreeMap<String, ModelEnergy> = BTreeMap::new();
    let mut total_wh = 0.0;
    let mut low_wh = 0.0;
    let mut high_wh = 0.0;
    let mut cache_read_wh = 0.0;
    let mut total_output_tokens = 0u64;
    let mut excluded_sessions = 0u64;

    for session in sessions {
        if session.model.is_none() || session.tokens.total() == 0 {
            excluded_sessions += 1;
            continue;
        }
        let model_name = session.model.clone().unwrap_or_else(|| "(unknown)".to_string());
        let coefficients = resolve_coefficients(&model_name, &config.overrides);
        let se = estimate_session_energy(session, &coefficients);

        total_wh += se.total_wh;
        low_wh += se.low_wh;
        high_wh += se.high_wh;
        cache_read_wh += se.cache_read_wh;
        total_output_tokens += session.tokens.output;

        let entry = by_model.entry(model_name.clone()).or_insert_with(|| ModelEnergy {
            model: model_name.clone(),
            tier: coefficients.tier.clone(),
            sessions: 0,
            total_wh: 0.0,
            uncertainty_pct: coefficients.uncertainty_pct,
            tokens: TokenUsage::default(),
            low_wh: 0.0,
            high_wh: 0.0,
            cache_read_wh: 0.0,
        });
        entry.sessions += 1;
        entry.total_wh += se.total_wh;
        entry.low_wh += se.low_wh;
        entry.high_wh += se.high_wh;
        entry.cache_read_wh += se.cache_read_wh;
        entry.tokens.input += session.tokens.input;
        entry.tokens.output += session.tokens.output;
        entry.tokens.cache_creation += session.tokens.cache_creation;
        entry.tokens.cache_read += session.tokens.cache_read;

        per_session.push(se);
    }

    let per_model: Vec<ModelEnergy> = by_model.into_values().collect();

    let blended_wh_per_1k_output = if total_output_tokens > 0 {
        total_wh / (total_output_tokens as f64 / 1000.0)
    } else {
        0.0
    };

    let co2_kg = config.grid_carbon_intensity.map(|gi| total_wh / 1000.0 * gi);
    let water_liters = config.water_liters_per_kwh.map(|wl| total_wh / 1000.0 * wl);
    let uncertainty_range = (low_wh, high_wh);
    let comparisons = crate::analysis::comparisons::Comparisons::for_estimate(
        total_wh,
        uncertainty_range,
        co2_kg,
        water_liters,
        config,
    );

    EnergyEstimate {
        period_days: 0,
        per_model,
        per_session,
        total_wh,
        total_kwh: total_wh / 1000.0,
        blended_wh_per_1k_output,
        uncertainty_range,
        cache_read_wh,
        co2_kg,
        grid_carbon_intensity: config.grid_carbon_intensity,
        water_liters,
        water_liters_per_kwh: config.water_liters_per_kwh,
        methodology: format!(
            "Estimates based on Jegham et al. 2025, mdodkins 2026, Patterson et al. 2025. \
            Cache writes and reads are {}\u{00d7} and {}\u{00d7} the tier's input coefficient: {}; \
            the cache-read component carries a \u{00d7}\u{2153}\u{2013}\u{00d7}3 band in the range. \
            Water: Li et al. 2023. No provider publishes official per-model energy or water data.",
            CACHE_WRITE_RATIO, CACHE_READ_RATIO, CACHE_SOURCE_NOTE
        ),
        comparisons,
        excluded_sessions,
    }
}

impl EnergyEstimate {
    pub fn cache_read_note(&self) -> Option<String> {
        cache_read_note(self.cache_read_wh, self.total_wh)
    }
}

/// The parts of an estimate that add up across projects, read back from
/// each project's snapshot so a sum matches what each project reported.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct EnergyTotals {
    pub total_wh: f64,
    pub low_wh: f64,
    pub high_wh: f64,
    pub cache_read_wh: f64,
}

impl EnergyTotals {
    pub fn add_snapshot(&mut self, snapshot: &crate::snapshot::Snapshot) {
        if let Some(m) = snapshot.metric("energy.wh") {
            let (low, high) = m.uncertainty.unwrap_or((m.value, m.value));
            self.total_wh += m.value;
            self.low_wh += low;
            self.high_wh += high;
        }
        if let Some(m) = snapshot.metric("energy.cache_read_wh") {
            self.cache_read_wh += m.value;
        }
    }

    pub fn cache_read_note(&self) -> Option<String> {
        cache_read_note(self.cache_read_wh, self.total_wh)
    }
}
