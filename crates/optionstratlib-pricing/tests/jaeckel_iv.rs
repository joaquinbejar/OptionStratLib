//! Reference values for the Jäckel IV entry points. The premiums were calculated
//! independently using the Black formula and at least 85 digits of working precision.
//! Inverse references use bisection on that price or its tail probability.

use optionstratlib_core::model::types::{OptionStyle, OptionType, Side};
use optionstratlib_core::model::{ExpirationDate, Options, Positive};
use optionstratlib_pricing::error::VolatilityError;
use optionstratlib_pricing::volatility::{
    black_forward_implied_volatility_jaeckel, implied_volatility_jaeckel,
};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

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
    let actual = result.expect("finite positive IV").to_dec();
    assert!(
        (actual - expected).abs() <= dec!(1e-12),
        "expected {expected}, recovered {actual}"
    );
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
    for (style, forward, strike) in [
        (OptionStyle::Call, dec!(200), dec!(80)),
        (OptionStyle::Put, dec!(80), dec!(200)),
    ] {
        let premium = pos(dec!(121));
        let expected = dec!(0.519393903174924724);
        let raw = black_forward_implied_volatility_jaeckel(
            premium,
            pos(forward),
            pos(strike),
            Positive::ONE,
            style,
        );
        assert_volatility(raw, expected);
        let option = european(style, forward, strike);
        assert_volatility(implied_volatility_jaeckel(premium, &option), expected);
    }
}

#[test]
fn six_hundred_percent_iv_is_recoverable() {
    // For F = K = 100, sigma = 6 and T = 1/4, C = 100 * (2 * N(1.5) - 1).
    let premium = pos(dec!(86.63855974622838679910));
    let raw = black_forward_implied_volatility_jaeckel(
        premium,
        Positive::HUNDRED,
        Positive::HUNDRED,
        pos(dec!(0.25)),
        OptionStyle::Call,
    );
    assert_volatility(raw, dec!(6));
    let mut option = european(OptionStyle::Call, dec!(100), dec!(100));
    option.expiration_date = ExpirationDate::Days(pos(dec!(91.25)));
    assert_volatility(implied_volatility_jaeckel(premium, &option), dec!(6));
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
