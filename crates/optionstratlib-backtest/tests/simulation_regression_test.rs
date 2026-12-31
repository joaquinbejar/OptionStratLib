//! Seeded regression for the single-leg strategy simulations (#539).
//!
//! `single_leg_simulation_golden_test` pins the same orchestration on
//! replayed historical prices; this test drives it with stochastic walks.
//! The walks are seeded through `WalkParams::seed`, so the paths are fixed
//! and the simulation crate pins them bit for bit
//! (`optionstratlib-simulation/tests/deterministic_simulation_test.rs`).
//!
//! # Exact expectations
//!
//! * exit reason and holding period of every path;
//! * the profitable and loss counts, the win rate and the average holding
//!   period of the summary, which follow from them;
//! * the whole result of a second run in the same process, compared field
//!   by field after serialisation.
//!
//! # Tolerance-based expectations
//!
//! Compared within [`PNL_TOLERANCE`]:
//!
//! * the P&L of every path and the P&L statistics (mean, median, standard
//!   deviation, best, worst). Every mark is a Black-Scholes premium whose
//!   normal CDF is evaluated in `f64`, so the last digits follow the
//!   platform's floating-point library rather than the seeded stream.

#![cfg(feature = "clock")]

use optionstratlib_backtest::backtesting::Simulate;
use optionstratlib_backtest::backtesting::results::SimulationStatsResult;
use optionstratlib_core::model::position::Position;
use optionstratlib_core::model::types::{OptionStyle, OptionType, Side};
use optionstratlib_core::model::{ExpirationDate, Options, Positive};
use optionstratlib_core::utils::TimeFrame;
use optionstratlib_simulation::simulation::simulator::Simulator;
use optionstratlib_simulation::simulation::steps::Step;
use optionstratlib_simulation::simulation::{
    ExitPolicy, WalkParams, WalkType, WalkTypeAble, generator_positive,
};
use optionstratlib_strategies::strategies::base::Positionable;
use optionstratlib_strategies::strategies::{LongCall, ShortPut};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde_json::Value;

/// Seed of the simulated walks.
const SEED: u64 = 539;

/// Walks per simulation.
const WALKS: usize = 8;

/// Points per walk, the initial price included.
const STEPS: usize = 10;

/// Absolute tolerance on a P&L figure, in quote currency. The premia are
/// of order one to ten for one contract; an `f64` normal CDF is accurate to
/// about `1e-15` relative, so `1e-9` leaves several orders of magnitude for
/// platform differences while any change of path, exit or pricing still
/// fails.
const PNL_TOLERANCE: Decimal = dec!(0.000000001);

#[derive(Clone)]
struct Walker;

impl WalkTypeAble<Positive, Positive> for Walker {}

fn pos(value: Decimal) -> Positive {
    Positive::new_decimal(value).unwrap_or_else(|e| panic!("{value} is not positive: {e}"))
}

fn simulator() -> Simulator<Positive, Positive> {
    let params = WalkParams {
        size: STEPS,
        init_step: Step::new(
            Positive::ONE,
            TimeFrame::Day,
            ExpirationDate::Days(pos(dec!(30))),
            Positive::HUNDRED,
        ),
        walk_type: WalkType::GeometricBrownian {
            dt: pos(dec!(0.004)),
            drift: dec!(0.05),
            volatility: pos(dec!(0.4)),
        },
        walker: Box::new(Walker),
        seed: Some(SEED),
    };
    Simulator::new("regression".to_string(), WALKS, &params, generator_positive)
        .unwrap_or_else(|e| panic!("simulator failed: {e}"))
}

fn exit_policies() -> Vec<ExitPolicy> {
    vec![
        ExitPolicy::ProfitPercent(dec!(0.3)),
        ExitPolicy::LossPercent(dec!(0.3)),
        ExitPolicy::TimeSteps(4),
        ExitPolicy::Expiration,
    ]
}

fn long_call() -> LongCall {
    LongCall::new_at(
        "TEST".to_string(),
        Positive::HUNDRED,
        ExpirationDate::Days(pos(dec!(30))),
        pos(dec!(0.4)),
        Positive::ONE,
        Positive::HUNDRED,
        dec!(0.05),
        Positive::ZERO,
        pos(dec!(4.5)),
        pos(dec!(0.5)),
        pos(dec!(0.5)),
        chrono::DateTime::UNIX_EPOCH,
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

fn short_put() -> ShortPut {
    let option = Options::new(
        OptionType::European,
        Side::Short,
        "TEST".to_string(),
        Positive::HUNDRED,
        ExpirationDate::Days(pos(dec!(30))),
        pos(dec!(0.4)),
        Positive::ONE,
        Positive::HUNDRED,
        dec!(0.05),
        OptionStyle::Put,
        Positive::ZERO,
        None,
    );
    let position = Position::new(
        option,
        pos(dec!(4.0)),
        chrono::Utc::now(),
        pos(dec!(0.5)),
        pos(dec!(0.5)),
        None,
        None,
    );
    let mut strategy = ShortPut::blank_at(chrono::DateTime::UNIX_EPOCH);
    strategy
        .add_position(&position)
        .unwrap_or_else(|e| panic!("{e}"));
    strategy
}

fn run<S: Simulate<Positive, Positive>>(strategy: &S) -> Vec<SimulationStatsResult> {
    let sim = simulator();
    exit_policies()
        .into_iter()
        .map(|policy| {
            strategy
                .simulate(&sim, policy)
                .unwrap_or_else(|e| panic!("simulation failed: {e}"))
        })
        .collect()
}

/// The expected result of one simulation.
struct Pinned {
    /// `(exit reason, holding period, P&L)` of every path, in walk order.
    paths: Vec<(ExitPolicy, usize, Decimal)>,
    profitable_count: usize,
    loss_count: usize,
    average_pnl: Decimal,
    median_pnl: Decimal,
    std_dev_pnl: Decimal,
    best_pnl: Decimal,
    worst_pnl: Decimal,
    win_rate: Decimal,
    average_holding_period: Decimal,
}

fn assert_close(actual: Decimal, expected: Decimal, what: &str) {
    assert!(
        (actual - expected).abs() <= PNL_TOLERANCE,
        "{what}: {actual} is not within {PNL_TOLERANCE} of {expected}"
    );
}

fn assert_matches(runs: &[SimulationStatsResult], pinned: &[Pinned]) {
    assert_eq!(runs.len(), pinned.len());
    for ((run, expected), policy) in runs.iter().zip(pinned).zip(exit_policies()) {
        let label = format!("{policy:?}");
        assert_eq!(run.total_simulations, WALKS, "{label}");
        assert_eq!(run.results.len(), expected.paths.len(), "{label}");
        for (path, (reason, holding_period, pnl)) in run.results.iter().zip(&expected.paths) {
            assert_eq!(&path.exit_reason, reason, "{label}: exit reason");
            assert_eq!(
                path.holding_period, *holding_period,
                "{label}: holding period"
            );
            let total = path
                .pnl
                .total_pnl()
                .unwrap_or_else(|| panic!("{label}: path without P&L"));
            assert_close(total, *pnl, &format!("{label}: path P&L"));
        }
        assert_eq!(run.profitable_count, expected.profitable_count, "{label}");
        assert_eq!(run.loss_count, expected.loss_count, "{label}");
        assert_eq!(run.win_rate, expected.win_rate, "{label}: win rate");
        assert_eq!(
            run.average_holding_period, expected.average_holding_period,
            "{label}: average holding period"
        );
        assert_close(
            run.average_pnl,
            expected.average_pnl,
            &format!("{label}: mean"),
        );
        assert_close(
            run.median_pnl,
            expected.median_pnl,
            &format!("{label}: median"),
        );
        assert_close(
            run.std_dev_pnl,
            expected.std_dev_pnl,
            &format!("{label}: std dev"),
        );
        assert_close(run.best_pnl, expected.best_pnl, &format!("{label}: best"));
        assert_close(
            run.worst_pnl,
            expected.worst_pnl,
            &format!("{label}: worst"),
        );
    }
}

/// Serialised runs without the `date_time` stamps the P&L path takes from
/// the clock.
fn comparable(runs: &[SimulationStatsResult]) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.remove("date_time");
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut value = serde_json::to_value(runs).unwrap_or_else(|e| panic!("{e}"));
    strip(&mut value);
    value
}

#[test]
fn test_simulation_regression_long_call_matches_pinned() {
    assert_matches(&run(&long_call()), &pinned_long_call());
}

#[test]
fn test_simulation_regression_short_put_matches_pinned() {
    assert_matches(&run(&short_put()), &pinned_short_put());
}

#[test]
fn test_simulation_regression_repeated_runs_are_identical() {
    assert_eq!(
        comparable(&run(&long_call())),
        comparable(&run(&long_call()))
    );
    assert_eq!(
        comparable(&run(&short_put())),
        comparable(&run(&short_put()))
    );
}

/// Pinned runs of the long call, one per policy of [`exit_policies`].
///
/// Re-baselined by #1013: `simulator` uses `GeometricBrownian`, which now
/// applies the `-0.5 * σ² * dt` Itô correction.
fn pinned_long_call() -> Vec<Pinned> {
    vec![
        Pinned {
            paths: vec![
                (ExitPolicy::Expiration, 9, dec!(-5.5)),
                (
                    ExitPolicy::ProfitPercent(dec!(0.3)),
                    1,
                    dec!(3.183762012770634259818879990),
                ),
                (
                    ExitPolicy::ProfitPercent(dec!(0.3)),
                    2,
                    dec!(1.779379443374655237936208514),
                ),
                (ExitPolicy::Expiration, 9, dec!(-5.5)),
                (
                    ExitPolicy::ProfitPercent(dec!(0.3)),
                    1,
                    dec!(1.683558300647410503788496997),
                ),
                (
                    ExitPolicy::ProfitPercent(dec!(0.3)),
                    3,
                    dec!(1.608241424984850252929118915),
                ),
                (ExitPolicy::Expiration, 9, dec!(-5.5)),
                (
                    ExitPolicy::ProfitPercent(dec!(0.3)),
                    3,
                    dec!(2.331324220589083245164770344),
                ),
            ],
            profitable_count: 5,
            loss_count: 3,
            average_pnl: dec!(-0.739216824704170812545315655),
            median_pnl: dec!(1.645899862816130378358807956),
            std_dev_pnl: dec!(3.973786990126336090315038936),
            best_pnl: dec!(3.183762012770634259818879990),
            worst_pnl: dec!(-5.5),
            win_rate: dec!(62.5000),
            average_holding_period: dec!(4.625),
        },
        Pinned {
            paths: vec![
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    5,
                    dec!(-1.937326748788006404319469041),
                ),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    8,
                    dec!(-2.040556313147646030447687879),
                ),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(-5.24601198645396897025049931),
                ),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    1,
                    dec!(-1.717655925229528374589672016),
                ),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    3,
                    dec!(-1.689621447616984895973946734),
                ),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    7,
                    dec!(-1.573769773391696542310975965),
                ),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    6,
                    dec!(-1.772341318844101047059582208),
                ),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(6.09143621118410530466389377),
                ),
            ],
            profitable_count: 1,
            loss_count: 7,
            average_pnl: dec!(-1.2357309127859783700359924229),
            median_pnl: dec!(-1.744998622036814710824627112),
            std_dev_pnl: dec!(3.2015666327812475833708563593),
            best_pnl: dec!(6.09143621118410530466389377),
            worst_pnl: dec!(-5.24601198645396897025049931),
            win_rate: dec!(12.5000),
            average_holding_period: dec!(6),
        },
        Pinned {
            paths: vec![
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(-0.367372380606272695642925113),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(-0.647847165725466840968797570),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(2.136292747591347087793237939),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(-1.064432450449839971798072990),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(-0.219177912416843969732793737),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(2.516962561821380473447768061),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(0.062771811512343162132417479),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(1.050268705937560094408641284),
                ),
            ],
            profitable_count: 4,
            loss_count: 4,
            average_pnl: dec!(0.4334332397080259174549344191),
            median_pnl: dec!(-0.078203050452250403800188129),
            std_dev_pnl: dec!(1.3222632504685003498340310646),
            best_pnl: dec!(2.516962561821380473447768061),
            worst_pnl: dec!(-1.064432450449839971798072990),
            win_rate: dec!(50.000),
            average_holding_period: dec!(4),
        },
        Pinned {
            paths: vec![
                (ExitPolicy::Expiration, 9, dec!(-5.5)),
                (ExitPolicy::Expiration, 9, dec!(-5.5)),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(-5.24601198645396897025049931),
                ),
                (ExitPolicy::Expiration, 9, dec!(-5.5)),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(1.95707616550356477543364989),
                ),
                (ExitPolicy::Expiration, 9, dec!(-5.5)),
                (ExitPolicy::Expiration, 9, dec!(-5.5)),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(6.09143621118410530466389377),
                ),
            ],
            profitable_count: 2,
            loss_count: 6,
            average_pnl: dec!(-3.0871874512207873612691194562),
            median_pnl: dec!(-5.50),
            std_dev_pnl: dec!(4.527070530592682944622364689),
            best_pnl: dec!(6.09143621118410530466389377),
            worst_pnl: dec!(-5.5),
            win_rate: dec!(25.000),
            average_holding_period: dec!(9),
        },
    ]
}

/// Pinned runs of the short put, one per policy of [`exit_policies`].
///
/// Re-baselined by #1013: `simulator` uses `GeometricBrownian`, which now
/// applies the `-0.5 * σ² * dt` Itô correction.
fn pinned_short_put() -> Vec<Pinned> {
    vec![
        Pinned {
            paths: vec![
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(-1.18907311036707802740729712),
                ),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(1.25812420905710689676558866),
                ),
                (
                    ExitPolicy::ProfitPercent(dec!(0.3)),
                    3,
                    dec!(1.610894369355252123684752154),
                ),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(-4.54790887016260720532699388),
                ),
                (
                    ExitPolicy::ProfitPercent(dec!(0.3)),
                    6,
                    dec!(1.631259937705281457530013650),
                ),
                (
                    ExitPolicy::ProfitPercent(dec!(0.3)),
                    5,
                    dec!(1.357354594945044447578284570),
                ),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(-0.78247914209995812849094099),
                ),
                (
                    ExitPolicy::ProfitPercent(dec!(0.3)),
                    6,
                    dec!(1.599421763987556102929731086),
                ),
            ],
            profitable_count: 5,
            loss_count: 3,
            average_pnl: dec!(0.1171992190525747084078922662),
            median_pnl: dec!(1.307739402001075672171936615),
            std_dev_pnl: dec!(2.1986744695021763231885847658),
            best_pnl: dec!(1.631259937705281457530013650),
            worst_pnl: dec!(-4.54790887016260720532699388),
            win_rate: dec!(62.5000),
            average_holding_period: dec!(7),
        },
        Pinned {
            paths: vec![
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    1,
                    dec!(-1.799447566310131325344905465),
                ),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    3,
                    dec!(-1.314030768236040025834638089),
                ),
                (ExitPolicy::Expiration, 9, dec!(3.0)),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    1,
                    dec!(-2.736129845234824626111968268),
                ),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    3,
                    dec!(-2.342748014651364432539602272),
                ),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    7,
                    dec!(-1.465928451244124200608563760),
                ),
                (
                    ExitPolicy::LossPercent(dec!(0.3)),
                    2,
                    dec!(-1.324605865758974513943685132),
                ),
                (ExitPolicy::Expiration, 9, dec!(3.0)),
            ],
            profitable_count: 2,
            loss_count: 6,
            average_pnl: dec!(-0.6228613139294323905479203732),
            median_pnl: dec!(-1.395267158501549357276124446),
            std_dev_pnl: dec!(2.2909586386039670470011197628),
            best_pnl: dec!(3.0),
            worst_pnl: dec!(-2.736129845234824626111968268),
            win_rate: dec!(25.000),
            average_holding_period: dec!(4.375),
        },
        Pinned {
            paths: vec![
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(-0.735757706648195617068874957),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(-0.991843502468476192289845310),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(0.885860263579429146340054842),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(-1.413669589305294439657335810),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(-0.608435078744492580080424253),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(1.059717032638437104181826069),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(-0.379993375818968949293724948),
                ),
                (
                    ExitPolicy::TimeSteps(4),
                    4,
                    dec!(0.300827129853373072406424802),
                ),
            ],
            profitable_count: 3,
            loss_count: 5,
            average_pnl: dec!(-0.2354118533642735569327374456),
            median_pnl: dec!(-0.4942142272817307646870746005),
            std_dev_pnl: dec!(0.893871074675800187250234968),
            best_pnl: dec!(1.059717032638437104181826069),
            worst_pnl: dec!(-1.413669589305294439657335810),
            win_rate: dec!(37.5000),
            average_holding_period: dec!(4),
        },
        Pinned {
            paths: vec![
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(-1.18907311036707802740729712),
                ),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(1.25812420905710689676558866),
                ),
                (ExitPolicy::Expiration, 9, dec!(3.0)),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(-4.54790887016260720532699388),
                ),
                (ExitPolicy::Expiration, 9, dec!(3.0)),
                (ExitPolicy::Expiration, 9, dec!(1.1769344186100157145222728)),
                (
                    ExitPolicy::Expiration,
                    9,
                    dec!(-0.78247914209995812849094099),
                ),
                (ExitPolicy::Expiration, 9, dec!(3.0)),
            ],
            profitable_count: 5,
            loss_count: 3,
            average_pnl: dec!(0.6144496881296849062578286838),
            median_pnl: dec!(1.21752931383356130564393073),
            std_dev_pnl: dec!(2.6634378256602975874475460433),
            best_pnl: dec!(3.0),
            worst_pnl: dec!(-4.54790887016260720532699388),
            win_rate: dec!(62.5000),
            average_holding_period: dec!(9),
        },
    ]
}
