use conscience::ai_tools::models::*;
use conscience::analysis::energy::*;
use conscience::ethics::manifest::EnergyConfig;
use conscience::ethics::manifest::EnergyOverride;
use std::collections::BTreeMap;

fn session_with(model: &str, input: u64, output: u64, cache_create: u64, cache_read: u64) -> AiSession {
    AiSession {
        tool: AiTool::ClaudeCode,
        session_id: "test".to_string(),
        project_path: None,
        started_at: None,
        ended_at: None,
        model: Some(model.to_string()),
        work_categories: vec![],
        turns: TurnCounts::default(),
        tokens: TokenUsage { input, output, cache_creation: cache_create, cache_read },
        tools_used: Default::default(),
        files_touched: vec![],
        bash_commands: vec![],
        agent_actions: vec![],
        git_branch: None,
        interactions: vec![],
        agent_dispatches: vec![],
        skill_invocations: vec![],
        launch: Default::default(),
        events: vec![],
        subagent_usage: vec![],
    }
}

#[test]
fn large_tier_coefficients_for_known_model() {
    let c = resolve_coefficients("claude-fable-5", &BTreeMap::new());
    assert_eq!(c.tier, "large");
    assert_eq!(c.wh_per_1k_output, 1.5);
    assert_eq!(c.wh_per_1k_input, 0.3);
    assert_eq!(c.uncertainty_pct, 50.0);
}

#[test]
fn frontier_tier_for_opus() {
    let c = resolve_coefficients("claude-opus-5", &BTreeMap::new());
    assert_eq!(c.tier, "frontier");
    assert_eq!(c.wh_per_1k_output, 3.0);
}

#[test]
fn unknown_model_falls_to_unknown_tier() {
    let c = resolve_coefficients("some-future-model-99", &BTreeMap::new());
    assert_eq!(c.tier, "unknown");
    assert_eq!(c.wh_per_1k_output, 1.0);
    assert_eq!(c.uncertainty_pct, 200.0);
}

#[test]
fn override_replaces_tier_values() {
    let mut overrides = BTreeMap::new();
    overrides.insert(
        "claude-fable-5".to_string(),
        EnergyOverride {
            wh_per_1k_input: Some(0.5),
            wh_per_1k_output: Some(2.0),
        },
    );
    let c = resolve_coefficients("claude-fable-5", &overrides);
    assert_eq!(c.wh_per_1k_input, 0.5);
    assert_eq!(c.wh_per_1k_output, 2.0);
    assert!((c.wh_per_1k_cache_read - 0.05).abs() < 0.001);
}

#[test]
fn session_energy_arithmetic() {
    let s = session_with("claude-fable-5", 0, 1000, 0, 0);
    let c = resolve_coefficients("claude-fable-5", &BTreeMap::new());
    let e = estimate_session_energy(&s, &c);
    assert!((e.total_wh - 1.5).abs() < 0.001);
    assert!((e.output_wh - 1.5).abs() < 0.001);
    assert_eq!(e.input_wh, 0.0);
}

#[test]
fn session_energy_all_token_types() {
    let s = session_with("claude-fable-5", 10_000, 10_000, 10_000, 10_000);
    let c = resolve_coefficients("claude-fable-5", &BTreeMap::new());
    let e = estimate_session_energy(&s, &c);
    assert!((e.total_wh - 22.05).abs() < 0.01);
}

#[test]
fn total_energy_with_mixed_models() {
    let sessions = vec![
        session_with("claude-fable-5", 0, 1000, 0, 0),
        session_with("claude-opus-5", 0, 1000, 0, 0),
        session_with("claude-haiku-4-5", 0, 1000, 0, 0),
    ];
    let config = EnergyConfig::default();
    let est = estimate_total_energy(&sessions, &config);
    assert!((est.total_wh - 5.0).abs() < 0.01);
    assert_eq!(est.per_model.len(), 3);
    assert!(est.uncertainty_range.0 < est.total_wh);
    assert!(est.uncertainty_range.1 > est.total_wh);
}

#[test]
fn zero_tokens_yields_zero_energy() {
    let s = session_with("claude-fable-5", 0, 0, 0, 0);
    let c = resolve_coefficients("claude-fable-5", &BTreeMap::new());
    let e = estimate_session_energy(&s, &c);
    assert_eq!(e.total_wh, 0.0);
}

#[test]
fn co2_estimate_with_grid_intensity() {
    let sessions = vec![session_with("claude-fable-5", 0, 10_000, 0, 0)];
    let config = EnergyConfig {
        grid_carbon_intensity: Some(0.42),
        ..Default::default()
    };
    let est = estimate_total_energy(&sessions, &config);
    assert!((est.co2_kg.unwrap() - 0.0063).abs() < 0.001);
}

#[test]
fn no_model_uses_unknown_tier() {
    let mut s = session_with("claude-fable-5", 0, 1000, 0, 0);
    s.model = None;
    let c = resolve_coefficients("(unknown)", &BTreeMap::new());
    let e = estimate_session_energy(&s, &c);
    assert!((e.total_wh - 1.0).abs() < 0.01);
}

#[test]
fn water_estimate_from_energy() {
    let sessions = vec![session_with("claude-fable-5", 0, 10_000, 0, 0)]; // 15 Wh
    let config = EnergyConfig {
        grid_carbon_intensity: Some(0.42),
        water_liters_per_kwh: Some(1.8),
        ..Default::default()
    };
    let est = estimate_total_energy(&sessions, &config);
    // 15 Wh = 0.015 kWh * 1.8 = 0.027 liters
    assert!(est.water_liters.is_some());
    assert!((est.water_liters.unwrap() - 0.027).abs() < 0.001);
}

#[test]
fn water_estimate_with_default_config() {
    let sessions = vec![session_with("claude-fable-5", 0, 100_000, 0, 0)]; // 150 Wh
    let config = EnergyConfig::default();
    let est = estimate_total_energy(&sessions, &config);
    // 150 Wh = 0.15 kWh * 1.8 (default) = 0.27 liters
    assert!(est.water_liters.is_some());
    assert!((est.water_liters.unwrap() - 0.27).abs() < 0.01);
}

#[test]
fn sessions_without_model_output_are_excluded_and_counted() {
    let real = session_with("claude-sonnet-4", 0, 60_000, 0, 0);
    let mut no_model = session_with("claude-sonnet-4", 0, 500, 0, 0);
    no_model.model = None;
    let empty = session_with("claude-opus-4-6", 0, 0, 0, 0);

    let est = estimate_total_energy(&[real, no_model, empty], &EnergyConfig::default());
    assert_eq!(est.excluded_sessions, 2);
    assert_eq!(est.per_model.len(), 1, "only the session that produced output has a row");
    assert_eq!(est.per_model[0].model, "claude-sonnet-4");
    assert!((est.total_wh - 90.0).abs() < 1e-9, "excluded sessions add nothing");
}

#[test]
fn cache_coefficients_are_labelled_as_price_ratios() {
    let c = resolve_coefficients("claude-fable-5", &BTreeMap::new());
    assert!((c.wh_per_1k_cache_read - c.wh_per_1k_input * CACHE_READ_RATIO).abs() < 1e-12);
    assert!((c.wh_per_1k_cache_create - c.wh_per_1k_input * CACHE_WRITE_RATIO).abs() < 1e-12);
    assert_eq!(c.cache_source_note, "Anthropic price ratio; no published measurement");

    let est = estimate_total_energy(
        &[session_with("claude-fable-5", 0, 1000, 0, 1000)],
        &EnergyConfig::default(),
    );
    assert!(est.methodology.contains("Anthropic price ratio"), "{}", est.methodology);
}

#[test]
fn cache_reads_carry_their_own_band_in_place_of_the_tiers() {
    // 30K cache reads on Sonnet-class: 30 × 0.03 = 0.9 Wh, a third to
    // three times that, regardless of the tier's ±50%.
    let s = session_with("claude-fable-5", 0, 0, 0, 30_000);
    let c = resolve_coefficients("claude-fable-5", &BTreeMap::new());
    let e = estimate_session_energy(&s, &c);
    assert!((e.total_wh - 0.9).abs() < 1e-9);
    assert!((e.low_wh - 0.3).abs() < 1e-9, "low {}", e.low_wh);
    assert!((e.high_wh - 2.7).abs() < 1e-9, "high {}", e.high_wh);
}

#[test]
fn other_components_keep_the_tier_band() {
    let s = session_with("claude-fable-5", 0, 1000, 0, 0);
    let c = resolve_coefficients("claude-fable-5", &BTreeMap::new());
    let e = estimate_session_energy(&s, &c);
    assert!((e.low_wh - 0.75).abs() < 1e-9);
    assert!((e.high_wh - 2.25).abs() < 1e-9);
}

#[test]
fn lower_bound_never_goes_negative() {
    // The unknown tier is ±200%; a symmetric band would put the floor at -1×.
    let s = session_with("some-future-model-99", 0, 1000, 0, 0);
    let c = resolve_coefficients("some-future-model-99", &BTreeMap::new());
    let e = estimate_session_energy(&s, &c);
    assert_eq!(e.low_wh, 0.0);
    assert!((e.high_wh - 3.0).abs() < 1e-9);
}

#[test]
fn total_range_and_cache_share_add_up_across_sessions_and_models() {
    let sessions = vec![
        session_with("claude-fable-5", 0, 1000, 0, 30_000), // 1.5 + 0.9
        session_with("claude-opus-5", 0, 1000, 0, 50_000),  // 3.0 + 3.0
    ];
    let est = estimate_total_energy(&sessions, &EnergyConfig::default());
    assert!((est.total_wh - 8.4).abs() < 1e-9);
    assert!((est.cache_read_wh - 3.9).abs() < 1e-9);
    // fable: 0.75 + 0.3, opus: 0 + 1.0
    assert!((est.uncertainty_range.0 - 2.05).abs() < 1e-9, "{:?}", est.uncertainty_range);
    // fable: 2.25 + 2.7, opus: 6.0 + 9.0
    assert!((est.uncertainty_range.1 - 19.95).abs() < 1e-9, "{:?}", est.uncertainty_range);

    let low: f64 = est.per_model.iter().map(|m| m.low_wh).sum();
    let high: f64 = est.per_model.iter().map(|m| m.high_wh).sum();
    let cache: f64 = est.per_model.iter().map(|m| m.cache_read_wh).sum();
    assert!((low - est.uncertainty_range.0).abs() < 1e-9);
    assert!((high - est.uncertainty_range.1).abs() < 1e-9);
    assert!((cache - est.cache_read_wh).abs() < 1e-9);
}

#[test]
fn cache_read_note_states_the_share() {
    let est = estimate_total_energy(
        &[session_with("claude-fable-5", 0, 1000, 0, 30_000)], // 0.9 of 2.4 Wh
        &EnergyConfig::default(),
    );
    assert_eq!(
        est.cache_read_note().as_deref(),
        Some("38% of this estimate rests on the cache-read coefficient, which no published study has measured.")
    );
}

#[test]
fn cache_read_note_is_silent_when_the_share_is_negligible() {
    assert_eq!(cache_read_note(0.0, 100.0), None);
    assert_eq!(cache_read_note(0.5, 100.0), None);
    assert_eq!(cache_read_note(0.0, 0.0), None);
    assert!(cache_read_note(1.0, 100.0).is_some());
}

#[test]
fn gpt5_and_gpt6_use_an_explicitly_assumed_tier() {
    let overrides = BTreeMap::new();
    for model in ["gpt-5.5", "gpt-5-codex", "gpt-6-astra"] {
        let c = resolve_coefficients(model, &overrides);
        assert_eq!(c.tier, "large (assumed)", "{}", model);
        assert_eq!(c.uncertainty_pct, 100.0, "{}", model);
        assert!(c.source_note.contains("no published measurement"), "{}", model);
        assert_eq!(c.wh_per_1k_output, 1.5);
    }
    // Existing GPT-4 handling is untouched.
    assert_eq!(resolve_coefficients("gpt-4o", &overrides).tier, "large");
}

#[test]
fn subagents_are_priced_at_their_own_model_and_counted_as_runs() {
    let mut s = session_with("claude-opus-5-5", 1_000, 10_000, 0, 100_000);
    let sub_tokens = TokenUsage { input: 500, output: 4_000, cache_creation: 0, cache_read: 50_000 };
    s.subagent_usage = vec![SubagentUsage {
        model: "claude-sonnet-5-5".into(),
        runs: 3,
        tokens: sub_tokens.clone(),
    }];

    let none = BTreeMap::new();
    let opus = resolve_coefficients("claude-opus-5-5", &none);
    let sonnet = resolve_coefficients("claude-sonnet-5-5", &none);
    assert_ne!(
        opus.wh_per_1k_output, sonnet.wh_per_1k_output,
        "the test needs distinct tiers"
    );
    let main_wh = estimate_session_energy(&s, &opus).total_wh;
    let sub_wh = estimate_session_energy(
        &session_with("claude-sonnet-5-5", 500, 4_000, 0, 50_000),
        &sonnet,
    )
    .total_wh;

    let est = estimate_total_energy(&[s.clone()], &EnergyConfig::default());
    assert!((est.total_wh - (main_wh + sub_wh)).abs() < 1e-9);
    assert!((est.subagent_wh - sub_wh).abs() < 1e-9);
    assert_eq!(est.subagent_runs, 3);
    assert!(
        (est.blended_wh_per_1k_output - est.total_wh / 14.0).abs() < 1e-9,
        "14K output tokens in all"
    );

    let row = |m: &str| est.per_model.iter().find(|r| r.model == m).unwrap();
    let runs = |m: &str| (row(m).sessions, row(m).subagent_runs);
    assert_eq!(runs("claude-opus-5-5"), (1, 0));
    assert_eq!(runs("claude-sonnet-5-5"), (0, 3));
    assert_eq!(row("claude-sonnet-5-5").tokens, sub_tokens);

    // Per-session figures include subagents, so they add up to the total.
    assert!((est.per_session[0].total_wh - est.total_wh).abs() < 1e-9);
    assert!((est.per_session[0].subagent_wh - sub_wh).abs() < 1e-9);
    assert!((session_energy(&s, &none).total_wh - est.total_wh).abs() < 1e-9);
    let (low, high) = est.uncertainty_range;
    assert!(low < est.total_wh && est.total_wh < high);
}

#[test]
fn energy_reads_in_kwh_once_it_is_large() {
    assert_eq!(format_energy(640.4), "640 Wh");
    assert_eq!(format_energy(1_500.0), "1.5 kWh");
    assert_eq!(format_energy(133_928.4), "134 kWh");
    assert_eq!(format_energy_range(200.0, 900.0), "200\u{2013}900 Wh");
    assert_eq!(format_energy_range(200.0, 1_500.0), "0.2\u{2013}1.5 kWh");
    assert_eq!(format_energy_range(25_450.0, 341_725.0), "25\u{2013}342 kWh");
}
