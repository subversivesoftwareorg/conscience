//! The Markdown digest must print the same energy figure examine computes
//! for each project, summed, and say how much of it rests on the unmeasured
//! cache-read coefficient.

use conscience::analysis::energy::EnergyTotals;
use conscience::ethics::models::MultiProjectAnalysis;
use conscience::ethics::report::render_multi_project_markdown;

fn analysis(energy: EnergyTotals) -> MultiProjectAnalysis {
    MultiProjectAnalysis {
        projects: vec![],
        outlier_signals: vec![],
        total_projects: 0,
        total_sessions: 3,
        total_output_tokens: 10_000,
        energy,
    }
}

#[test]
fn headline_uses_the_summed_estimate_and_names_the_cache_share() {
    let md = render_multi_project_markdown(
        &analysis(EnergyTotals {
            total_wh: 600.0,
            low_wh: 200.0,
            high_wh: 1500.0,
            cache_read_wh: 400.0,
        }),
        7,
    );
    // The range takes the unit its upper end needs.
    assert!(md.contains("**Estimated energy:** ~600 Wh (range 0.2\u{2013}1.5 kWh)"), "{}", md);
    assert!(md.contains("67% of this estimate rests on the cache-read coefficient"), "{}", md);
    assert!(md.contains("~600 Wh estimated energy"), "reflection uses the same figure: {}", md);
    // The old headline was output tokens × 1.5 Wh/1K, ignoring cache: 15 Wh here.
    assert!(!md.contains("~15 Wh"), "{}", md);
}

#[test]
fn no_cache_note_when_nothing_rests_on_it() {
    let md = render_multi_project_markdown(
        &analysis(EnergyTotals {
            total_wh: 15.0,
            low_wh: 7.5,
            high_wh: 22.5,
            cache_read_wh: 0.0,
        }),
        7,
    );
    assert!(!md.contains("cache-read coefficient"), "{}", md);
}
