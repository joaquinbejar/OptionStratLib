//! The 672-quote grid and edge cases use independent Black reference values
//! calculated with at least 85 digits of working precision. Inverse references
//! use bisection on the price or its tail probability. The 50-strike test uses
//! this crate's `black_scholes` premiums to reproduce the Criterion benchmark.

use optionstratlib_core::model::types::{OptionStyle, OptionType, Side};
use optionstratlib_core::model::{ExpirationDate, Options, Positive};
use optionstratlib_pricing::error::{PricingError, VolatilityError};
use optionstratlib_pricing::pricing::{
    OptionPricing, black_forward_implied_volatility, black_scholes,
};
use optionstratlib_pricing::volatility::{
    black_forward_implied_volatility_jaeckel, calculate_iv, implied_volatility,
    implied_volatility_jaeckel,
};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::fmt::{Debug, Display};

fn pos(value: Decimal) -> Positive {
    Positive::new_decimal(value).unwrap()
}

fn european(style: OptionStyle, spot: Decimal, strike: Decimal) -> Options {
    Options::new(
        OptionType::European,
        Side::Long,
        "IV".to_string(),
        pos(strike),
        ExpirationDate::Days(pos(dec!(365))),
        Positive::ZERO,
        Positive::ONE,
        pos(spot),
        Decimal::ZERO,
        style,
        Positive::ZERO,
        None,
    )
}

fn assert_volatility(result: Result<Positive, VolatilityError>, expected: Decimal) {
    assert_iv_within(result, expected, dec!(1e-12), "Jäckel");
}

fn assert_iv_within(
    result: Result<Positive, impl Debug>,
    expected: Decimal,
    tolerance: Decimal,
    case: impl Display,
) {
    let actual = result
        .unwrap_or_else(|e| panic!("{case} returned {e:?}"))
        .to_dec();
    assert!(
        (actual - expected).abs() <= tolerance,
        "{case}: expected {expected} within {tolerance}, recovered {actual}"
    );
}

fn compare_solvers(
    option: &Options,
    spot_price: Positive,
    forward: Positive,
    forward_price: Positive,
    expected: Decimal,
    spot_jaeckel_tolerance: Decimal,
    forward_jaeckel_tolerance: Decimal,
) {
    let maturity = option.time_to_expiration().unwrap();
    let ExpirationDate::Days(days) = &option.expiration_date else {
        panic!("comparison fixtures require an explicit day count")
    };
    let strike = option.strike_price;
    let style = option.option_style;
    let case = format!("{style:?} F={forward} K={strike} T={maturity} premium={forward_price}");
    // The 672 independent quotes gave a maximum absolute error of about 2.76e-10
    // for the bracketed Newton and forward bisection APIs.
    let legacy_tolerance = dec!(3e-10);
    assert_iv_within(
        option.calculate_implied_volatility(spot_price.to_dec()),
        expected,
        legacy_tolerance,
        format_args!("option Newton {case}"),
    );
    assert_iv_within(
        implied_volatility(spot_price, &mut option.clone(), 100),
        expected,
        legacy_tolerance,
        format_args!("spot Newton {case}"),
    );
    // calculate_iv takes zero carry; an undiscounted forward quote has those units.
    assert_iv_within(
        calculate_iv(
            forward_price,
            strike,
            style,
            forward,
            *days,
            option.underlying_symbol.clone(),
        ),
        expected,
        legacy_tolerance,
        format_args!("zero-rate Newton {case}"),
    );
    assert_iv_within(
        black_forward_implied_volatility(forward_price, forward, strike, maturity, style),
        expected,
        legacy_tolerance,
        format_args!("forward bisection {case}"),
    );
    assert_iv_within(
        implied_volatility_jaeckel(spot_price, option),
        expected,
        spot_jaeckel_tolerance,
        format_args!("spot Jäckel {case}"),
    );
    assert_iv_within(
        black_forward_implied_volatility_jaeckel(forward_price, forward, strike, maturity, style),
        expected,
        forward_jaeckel_tolerance,
        format_args!("forward Jäckel {case}"),
    );
}

#[test]
fn ordinary_spot_and_forward_solvers_recover_672_independent_quotes() {
    let mut cases = 0;
    // One OTM premium supplies both styles by parity, and multiplying by D
    // supplies the spot premium. The fixture records its generation formula.
    for row in include_str!("fixtures/jaeckel_iv_grid.txt")
        .lines()
        .filter(|r| !r.starts_with('#'))
    {
        let values: Vec<_> = row
            .split_ascii_whitespace()
            .map(|v| Decimal::from_str_exact(v).unwrap())
            .collect();
        let [
            strike,
            days,
            rate,
            dividend,
            forward,
            discount,
            v15,
            v25,
            v50,
            v100,
        ]: [Decimal; 10] = values.try_into().expect("ten decimal fields per grid row");
        for (sigma, time_value) in [
            (dec!(0.15), v15),
            (dec!(0.25), v25),
            (dec!(0.5), v50),
            (dec!(1), v100),
        ] {
            for style in [OptionStyle::Call, OptionStyle::Put] {
                let intrinsic = match style {
                    OptionStyle::Call => forward - strike,
                    OptionStyle::Put => strike - forward,
                }
                .max(Decimal::ZERO);
                let forward_price = time_value + intrinsic;
                let mut option = european(style, dec!(100), strike);
                option.expiration_date = ExpirationDate::Days(pos(days));
                option.risk_free_rate = rate;
                option.dividend_yield = pos(dividend);
                compare_solvers(
                    &option,
                    pos(forward_price * discount),
                    pos(forward),
                    pos(forward_price),
                    sigma,
                    dec!(1e-14),
                    dec!(2e-15),
                );
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 672);
}

#[test]
fn the_fifty_strike_benchmark_chain_recovers_twenty_five_percent() {
    // Same calls and black_scholes premiums as benches/volatility.rs.
    // Growth = exp(0.05 * 30/365) from the independent Decimal calculation.
    let growth = dec!(1.0041180449816514194442536);
    for strike in 80..130 {
        let mut option = european(OptionStyle::Call, dec!(100), strike.into());
        option.expiration_date = ExpirationDate::Days(pos(dec!(30)));
        option.risk_free_rate = dec!(0.05);
        option.implied_volatility = pos(dec!(0.25));
        let price = black_scholes(&option).unwrap();
        // 5e-9 annual IV is half the final digit of 25.000000 percent.
        compare_solvers(
            &option,
            pos(price),
            pos(dec!(100) * growth),
            pos(price * growth),
            dec!(0.25),
            dec!(5e-9),
            dec!(5e-9),
        );
    }
}

#[test]
fn spot_iv_respects_negative_rates_dividend_yield_and_per_unit_premiums() {
    for (style, premium) in [
        (OptionStyle::Call, dec!(8.04545037726001122040)),
        (OptionStyle::Put, dec!(13.59711265776226072853)),
    ] {
        let mut option = european(style, dec!(100), dec!(103));
        option.expiration_date = ExpirationDate::Days(pos(dec!(182.5)));
        option.risk_free_rate = dec!(-0.03);
        option.dividend_yield = pos(dec!(0.02));

        assert_volatility(
            implied_volatility_jaeckel(pos(premium), &option),
            dec!(0.37),
        );

        option.side = Side::Short;
        option.quantity = pos(dec!(7));
        option.contract_size = Positive::HUNDRED;
        option.implied_volatility = pos(dec!(1.5));
        assert_volatility(
            implied_volatility_jaeckel(pos(premium), &option),
            dec!(0.37),
        );
    }
}

#[test]
fn valid_deep_itm_quotes_recover_the_reference_iv_for_calls_and_puts() {
    // Intrinsic is 120 and the upper bound is 200 for both contracts.
    // The original blackscholes-rust port swapped the call and put upper
    // bounds and returned its finite f64::MAX error sentinel for both quotes.
    for (style, forward, strike) in [
        (OptionStyle::Call, dec!(200), dec!(80)),
        (OptionStyle::Put, dec!(80), dec!(200)),
    ] {
        let premium = pos(dec!(121));
        let expected = dec!(0.519393903174924724);
        let option = european(style, forward, strike);
        compare_solvers(
            &option,
            premium,
            pos(forward),
            premium,
            expected,
            dec!(1e-12),
            dec!(1e-12),
        );
    }
}

#[test]
fn six_hundred_percent_iv_is_recoverable() {
    // For F = K = 100, sigma = 6 and T = 1/4, C = P = 100 * (2 * N(1.5) - 1).
    let premium = pos(dec!(86.63855974622838679910));
    let atm = Positive::HUNDRED;
    let maturity = pos(dec!(0.25));
    for style in [OptionStyle::Call, OptionStyle::Put] {
        let mut option = european(style, dec!(100), dec!(100));
        option.expiration_date = ExpirationDate::Days(pos(dec!(91.25)));
        assert_volatility(implied_volatility_jaeckel(premium, &option), dec!(6));
        assert_volatility(
            black_forward_implied_volatility_jaeckel(premium, atm, atm, maturity, style),
            dec!(6),
        );
        assert_iv_within(
            black_forward_implied_volatility(premium, atm, atm, maturity, style),
            dec!(6),
            dec!(1e-9),
            "forward bisection",
        );
        // The spot Newton APIs bracket sigma at 5 today. A wider bracket that
        // recovers the correct IV also meets the comparison.
        match option.calculate_implied_volatility(premium.to_dec()) {
            Err(VolatilityError::NoConvergence {
                last_volatility, ..
            }) if last_volatility == pos(dec!(5)) => {}
            result => assert_iv_within(result, dec!(6), dec!(1e-9), "option Newton"),
        }
        match implied_volatility(premium, &mut option, 100) {
            Err(VolatilityError::IvNotFound) => {}
            result => assert_iv_within(result, dec!(6), dec!(1e-9), "spot Newton"),
        }
    }
}

#[test]
fn decimal_itm_time_value_below_one_f64_ulp_is_preserved() {
    // At zero carry this call equals intrinsic plus an OTM put worth 1e-16.
    // Casting the full call premium to f64 first would round it to exactly 20.
    let premium = pos(dec!(20.0000000000000001));
    let expected = dec!(0.02257725504569196125);
    let raw = black_forward_implied_volatility_jaeckel(
        premium,
        pos(dec!(120)),
        Positive::HUNDRED,
        Positive::ONE,
        OptionStyle::Call,
    );
    assert_volatility(raw, expected);
    let option = european(OptionStyle::Call, dec!(120), dec!(100));
    assert_volatility(implied_volatility_jaeckel(premium, &option), expected);
    // The spot Newton APIs are not compared: this time value is below what they
    // resolve, and their estimate depends on the platform.
    // Forward bisection currently rounds the premium to intrinsic in f64.
    match black_forward_implied_volatility(
        premium,
        pos(dec!(120)),
        Positive::HUNDRED,
        Positive::ONE,
        OptionStyle::Call,
    ) {
        Err(PricingError::InvalidParameter {
            parameter: "price", ..
        }) => {}
        result => assert_iv_within(result, expected, dec!(3e-10), "forward bisection"),
    }
}

#[test]
fn spot_quotes_within_the_discount_rounding_of_a_bound_are_not_resolved() {
    // Against 90 digit references, the first premium is 1.4e-27 below the
    // discounted intrinsic value and the second 3.7e-28 above it (IV 2.53%).
    // `Decimal` cannot tell either side, so neither may give a volatility or
    // be called invalid. The third is 1e-22 above intrinsic: valid, but the
    // rounding of the strike leg could still move its volatility.
    for (rate, premium) in [
        (dec!(0.12), dec!(29.046365062627398757794781697)),
        (dec!(0.05), dec!(23.901646039942879272685974418)),
        (dec!(0.05), dec!(23.90164603994287927268607)),
    ] {
        let mut option = european(OptionStyle::Call, dec!(100), dec!(80));
        option.risk_free_rate = rate;
        let result = implied_volatility_jaeckel(pos(premium), &option);
        assert!(
            matches!(result, Err(VolatilityError::NumericalFailure { .. })),
            "rate={rate} premium={premium}: {result:?}"
        );
    }
    // The put at its upper bound, the discounted strike, to within rounding.
    let mut put = european(OptionStyle::Put, dec!(100), dec!(80));
    put.risk_free_rate = dec!(0.05);
    let result = implied_volatility_jaeckel(pos(dec!(76.098353960057120727314025582)), &put);
    assert!(
        matches!(result, Err(VolatilityError::NumericalFailure { .. })),
        "{result:?}"
    );
    // Clearly beyond a bound stays an invalid price.
    let mut call = european(OptionStyle::Call, dec!(100), dec!(80));
    call.risk_free_rate = dec!(0.05);
    for premium in [dec!(23.9016460399), dec!(100), dec!(100.01)] {
        let result = implied_volatility_jaeckel(pos(premium), &call);
        assert!(
            matches!(result, Err(VolatilityError::InvalidPrice { .. })),
            "premium={premium}: {result:?}"
        );
    }
}

#[test]
fn put_call_parity_preserves_time_value_below_the_intrinsic_values_decimal_precision() {
    // F - K rounds to 99 in Decimal; the exact put premium is K - (F - C).
    let strike = pos(dec!(1.0000000000000000000000000001));
    for (style, premium) in [
        (OptionStyle::Call, dec!(99)),
        (OptionStyle::Put, dec!(1e-28)),
    ] {
        let result = black_forward_implied_volatility_jaeckel(
            pos(premium),
            Positive::HUNDRED,
            strike,
            Positive::ONE,
            style,
        );
        assert_volatility(result, dec!(0.41986029654987145));
    }
}

#[test]
fn atm_iv_uses_the_exact_decimal_gap_to_the_upper_bound() {
    // At T=4 the upper gap is 6 * N(-sigma), exactly 4e-16 for this quote.
    let result = black_forward_implied_volatility_jaeckel(
        pos(dec!(2.9999999999999996)),
        pos(dec!(3)),
        pos(dec!(3)),
        pos(dec!(4)),
        OptionStyle::Call,
    );
    assert_volatility(result, dec!(8.270558141165736682));
}

#[test]
fn non_atm_iv_recovers_the_reference_from_a_tiny_gap_to_the_upper_bound() {
    // The call's exact gap is F*N(-d1) + K*N(d2), a sum of two positive tails.
    for (forward, strike, premium, expected) in [
        (
            dec!(100),
            dec!(101),
            dec!(99.99999999999999999),
            dec!(18.178982112579677847),
        ),
        (
            dec!(1),
            dec!(110),
            dec!(0.9999999999999996),
            dec!(16.828066571276004542),
        ),
    ] {
        let result = black_forward_implied_volatility_jaeckel(
            pos(premium),
            pos(forward),
            pos(strike),
            Positive::ONE,
            OptionStyle::Call,
        );
        assert_volatility(result, expected);
    }
}

#[test]
fn the_smallest_decimal_premium_can_imply_a_representable_or_an_unrepresentable_iv() {
    let solve = |strike| {
        black_forward_implied_volatility_jaeckel(
            pos(dec!(1e-28)),
            Positive::HUNDRED,
            strike,
            Positive::ONE,
            OptionStyle::Call,
        )
    };
    assert_volatility(solve(pos(dec!(400))), dec!(0.124568956214636332));
    // At the money sigma is about sqrt(2*pi) * 1e-30, below Decimal's range.
    let result = solve(Positive::HUNDRED);
    assert!(
        matches!(result, Err(VolatilityError::NumericalFailure { .. })),
        "{result:?}"
    );
}

#[test]
fn finite_positive_iv_requires_a_premium_strictly_inside_the_price_bounds() {
    for (style, forward, strike) in [
        (OptionStyle::Call, dec!(200), dec!(80)),
        (OptionStyle::Put, dec!(80), dec!(200)),
    ] {
        let option = european(style, forward, strike);
        for premium in [dec!(119), dec!(120), dec!(200), dec!(201)] {
            let raw = black_forward_implied_volatility_jaeckel(
                pos(premium),
                pos(forward),
                pos(strike),
                Positive::ONE,
                style,
            );
            assert!(raw.is_err(), "{style:?} forward quote {premium}: {raw:?}");
            let spot = implied_volatility_jaeckel(pos(premium), &option);
            assert!(spot.is_err(), "{style:?} spot quote {premium}: {spot:?}");
        }
    }
    let atm = european(OptionStyle::Call, dec!(100), dec!(100));
    assert!(implied_volatility_jaeckel(Positive::ZERO, &atm).is_err());

    let mut call = european(OptionStyle::Call, dec!(100), dec!(100));
    call.dividend_yield = pos(dec!(0.05));
    // A one-year call is bounded above by 100 * exp(-0.05), about 95.12.
    assert!(implied_volatility_jaeckel(pos(dec!(96)), &call).is_err());
}

#[test]
fn zero_model_inputs_and_early_exercise_are_rejected() {
    let one = Positive::ONE;
    let zero = Positive::ZERO;
    for (forward, strike, time) in [(zero, one, one), (one, zero, one), (one, one, zero)] {
        assert!(
            black_forward_implied_volatility_jaeckel(
                pos(dec!(0.1)),
                forward,
                strike,
                time,
                OptionStyle::Call
            )
            .is_err()
        );
    }
    for (spot, strike, days) in [(0, 100, 365), (100, 0, 365), (100, 100, 0)] {
        let mut option = european(OptionStyle::Call, spot.into(), strike.into());
        option.expiration_date = ExpirationDate::Days(pos(days.into()));
        assert!(implied_volatility_jaeckel(one, &option).is_err());
    }
    let mut american = european(OptionStyle::Put, dec!(100), dec!(100));
    american.option_type = OptionType::American;
    assert!(implied_volatility_jaeckel(one, &american).is_err());
}
