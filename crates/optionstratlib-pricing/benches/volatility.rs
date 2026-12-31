//! Benchmarks of the `optionstratlib-pricing` IV solvers and volatility
//! utilities (#789).
//!
//! The implied-volatility solvers at the money, out of the money and deep
//! out of the money, and the historical, EWMA, GARCH and Heston estimators
//! over scaled return series.
//!
//! The IV cases use the same European calls for every solver. Spot prices,
//! forwards and undiscounted premiums are prepared before timing. Each entry
//! point must recover 25% IV on every quote before Criterion measures it.
//! Run the ATM and 50-strike cases with
//! `cargo bench -p optionstratlib-pricing --bench volatility -- 'volatility/implied/.*(/atm|_chain/50)$'`.

use criterion::measurement::WallTime;
use criterion::{BenchmarkGroup, Criterion, Throughput, criterion_group, criterion_main};
use optionstratlib_core::model::{
    ExpirationDate, OptionStyle, OptionType, Options, Positive, Side,
};
use optionstratlib_core::pos_or_panic;
use optionstratlib_core::utils::{DETERMINISTIC_RNG_DEFAULT_SEED, TimeFrame, deterministic_rng};
use optionstratlib_pricing::pricing::{
    OptionPricing, black_forward_implied_volatility, black_scholes,
};
use optionstratlib_pricing::volatility::{
    adjust_volatility, black_forward_implied_volatility_jaeckel, calculate_iv, constant_volatility,
    ewma_volatility, garch_volatility, historical_volatility, implied_volatility,
    implied_volatility_jaeckel, simulate_heston_volatility, uncertain_volatility_bounds,
};
use rust_decimal::{Decimal, MathematicalOps};
use rust_decimal_macros::dec;
use std::fmt::Debug;
use std::hint::black_box;

/// Return-series lengths: a quarter, a year and four years of daily returns.
const SERIES_LENGTHS: [usize; 3] = [63, 252, 1_008];
const FIXTURE_IV: Decimal = dec!(0.25);

/// Checks that `f` succeeds on the fixture, then measures it.
///
/// A path that fails fast would otherwise be timed as its error branch and
/// report a misleadingly cheap number.
fn bench_ok<T, E: Debug>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    name: &str,
    mut f: impl FnMut() -> Result<T, E>,
) {
    if let Err(e) = f() {
        panic!("bench `{name}`: the fixture returned an error: {e:?}");
    }
    group.bench_function(name, |bench| bench.iter(|| black_box(f())));
}

/// A call struck at `strike` on a spot of 100, 30 days, priced at 25%
/// volatility so the solvers have a non-trivial target.
fn call_at(strike: f64) -> Options {
    Options::new(
        OptionType::European,
        Side::Long,
        "BENCH".to_string(),
        pos_or_panic!(strike),
        ExpirationDate::Days(Positive::THIRTY),
        Positive::new_decimal(FIXTURE_IV).expect("positive fixture volatility"),
        Positive::ONE,
        Positive::HUNDRED,
        dec!(0.05),
        OptionStyle::Call,
        Positive::ZERO,
        None,
    )
}

/// Daily returns with a deterministic, non-trivial shape and long mantissas.
fn returns(len: usize) -> Vec<Decimal> {
    (0..len)
        .map(|i| (Decimal::from(i % 23) - dec!(11)) / dec!(997))
        .collect()
}

struct IvQuote {
    option: Options,
    premium: Positive,
    forward: Positive,
    undiscounted: Positive,
    maturity: Positive,
}

impl IvQuote {
    fn at(strike: i32) -> Self {
        let mut option = call_at(f64::from(strike));
        let price = black_scholes(&option).expect("the fixture prices");
        let maturity = option.time_to_expiration().expect("fixed 30-day expiry");
        let t = maturity.to_dec();
        let carry = option.risk_free_rate - option.dividend_yield.to_dec();
        let forward = option.underlying_price.to_dec() * (carry * t).exp();
        let undiscounted = price * (option.risk_free_rate * t).exp();
        option.implied_volatility = pos_or_panic!(0.20);
        Self {
            option,
            premium: Positive::new_decimal(price).expect("positive spot premium"),
            forward: Positive::new_decimal(forward).expect("positive forward"),
            undiscounted: Positive::new_decimal(undiscounted).expect("positive forward premium"),
            maturity,
        }
    }
}

fn bench_iv<E: Debug>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    name: &str,
    quotes: &mut [IvQuote],
    solve: impl Fn(&mut IvQuote) -> Result<Positive, E>,
) {
    for q in &mut *quotes {
        let iv = solve(q).expect("the benchmark quote has a finite IV");
        assert!(
            (iv.to_dec() - FIXTURE_IV).abs() <= dec!(1e-8),
            "{name} recovered {iv} for strike {}, expected {FIXTURE_IV}",
            q.option.strike_price
        );
    }
    group.bench_function(name, |b| {
        b.iter(|| {
            for q in &mut *quotes {
                black_box(solve(black_box(q)).expect("validated IV quote"));
            }
        });
    });
}

fn bench_implied_volatility(c: &mut Criterion) {
    let mut group = c.benchmark_group("volatility/implied");
    for (suffix, strikes) in [
        ("/atm", 100..101),
        ("/otm", 110..111),
        ("/deep_otm", 130..131),
        ("_chain/50", 80..130),
    ] {
        let mut quotes: Vec<_> = strikes.map(IvQuote::at).collect();
        group.throughput(Throughput::Elements(quotes.len() as u64));
        bench_iv(
            &mut group,
            &format!("calculate_implied_volatility{suffix}"),
            &mut quotes,
            |q| q.option.calculate_implied_volatility(q.premium.to_dec()),
        );
        bench_iv(
            &mut group,
            &format!("implied_volatility{suffix}"),
            &mut quotes,
            |q| implied_volatility(q.premium, &mut q.option, 100),
        );
        // The convenience API fixes both rates at zero. The undiscounted premium
        // and forward as underlying describe the same option in that convention.
        bench_iv(
            &mut group,
            &format!("calculate_iv{suffix}"),
            &mut quotes,
            |q| {
                calculate_iv(
                    q.undiscounted,
                    q.option.strike_price,
                    q.option.option_style,
                    q.forward,
                    Positive::THIRTY,
                    q.option.underlying_symbol.clone(),
                )
            },
        );
        bench_iv(
            &mut group,
            &format!("implied_volatility_jaeckel{suffix}"),
            &mut quotes,
            |q| implied_volatility_jaeckel(q.premium, &q.option),
        );
        bench_iv(
            &mut group,
            &format!("black_forward_implied_volatility{suffix}"),
            &mut quotes,
            |q| {
                black_forward_implied_volatility(
                    q.undiscounted,
                    q.forward,
                    q.option.strike_price,
                    q.maturity,
                    q.option.option_style,
                )
            },
        );
        bench_iv(
            &mut group,
            &format!("black_forward_implied_volatility_jaeckel{suffix}"),
            &mut quotes,
            |q| {
                black_forward_implied_volatility_jaeckel(
                    q.undiscounted,
                    q.forward,
                    q.option.strike_price,
                    q.maturity,
                    q.option.option_style,
                )
            },
        );
    }
    group.finish();
}

fn bench_estimators(c: &mut Criterion) {
    let mut group = c.benchmark_group("volatility/estimators");
    for len in SERIES_LENGTHS {
        let series = returns(len);
        group.throughput(Throughput::Elements(len as u64));
        bench_ok(&mut group, &format!("constant/{len}"), || {
            constant_volatility(black_box(&series))
        });
        bench_ok(&mut group, &format!("historical_window_21/{len}"), || {
            historical_volatility(black_box(&series), 21)
        });
        bench_ok(&mut group, &format!("ewma/{len}"), || {
            ewma_volatility(black_box(&series), dec!(0.94))
        });
        bench_ok(&mut group, &format!("garch/{len}"), || {
            garch_volatility(black_box(&series), dec!(0.000002), dec!(0.1), dec!(0.85))
        });
        let mut rng = deterministic_rng(DETERMINISTIC_RNG_DEFAULT_SEED);
        bench_ok(&mut group, &format!("heston_simulation/{len}"), || {
            simulate_heston_volatility(
                dec!(2.0),
                dec!(0.04),
                dec!(0.3),
                dec!(0.04),
                dec!(0.004),
                len,
                &mut rng,
            )
        });
    }
    group.finish();
}

fn bench_utilities(c: &mut Criterion) {
    let mut group = c.benchmark_group("volatility/utilities");
    let option = call_at(105.0);
    bench_ok(&mut group, "uncertain_volatility_bounds", || {
        uncertain_volatility_bounds(black_box(&option), pos_or_panic!(0.15), pos_or_panic!(0.35))
    });
    bench_ok(&mut group, "adjust_volatility_day_to_year", || {
        adjust_volatility(
            black_box(pos_or_panic!(0.0126)),
            TimeFrame::Day,
            TimeFrame::Year,
        )
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_implied_volatility,
    bench_estimators,
    bench_utilities
);
criterion_main!(benches);
