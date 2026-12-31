//! European Black implied volatility using Peter Jäckel's *Let's Be Rational*.

mod black;
mod rational_cubic;
mod solver;
mod special;

use crate::error::VolatilityError;
use crate::pricing::black_scholes_model::discounted_european_legs;
use optionstratlib_core::model::decimal::{d_sub, decimal_to_f64, finite_decimal};
use optionstratlib_core::model::{OptionStyle, OptionType, Options, Positive};
use rust_decimal::Decimal;
use solver::total_volatility;
use special::{inverse_norm_cdf, norm_cdf};

/// Relative error of the upper gap up to which Jäckel's estimate is kept: the
/// rounding of the two normal tails and their sum stays below it.
const GAP_TOLERANCE: f64 = 32.0 * f64::EPSILON;

/// Annualized Black-Scholes IV of a European call or put, as a fraction.
///
/// `market_price` is the observed premium of one long unit. The rate and
/// continuous dividend yield come from `option`. Its side, quantity, contract
/// size and current volatility do not enter the inversion. The expiry is read
/// once using the contract's usual year fraction.
///
/// Uses [Jäckel's *Let's Be Rational*](https://doi.org/10.1002/wilm.10395).
/// See [`black_forward_implied_volatility_jaeckel`] for forward quotes and
/// [`super::implied_volatility`] for the bracketed Newton solver.
///
/// # Errors
///
/// - [`VolatilityError::OptionError`] when the option is not European, or when
///   the underlying or the strike is zero, or discounts to zero.
/// - [`VolatilityError::InvalidTime`] when the option has expired.
/// - [`VolatilityError::InvalidPrice`] when the premium is not strictly between
///   the discounted intrinsic value and the discounted upper bound.
/// - [`VolatilityError::NumericalFailure`] when the volatility cannot be
///   resolved at the available precision.
/// - Errors of the expiry conversion and of the discounting propagate.
///
/// # Examples
///
/// ```rust
/// use optionstratlib_core::model::{
///     ExpirationDate, OptionStyle, OptionType, Options, Positive, Side,
/// };
/// use optionstratlib_core::pos_or_panic;
/// use optionstratlib_pricing::volatility::implied_volatility_jaeckel;
/// use rust_decimal_macros::dec;
///
/// // One year at the money, 5% rate and no dividends.
/// let option = Options::new(
///     OptionType::European, Side::Long, "XYZ".to_string(), pos_or_panic!(100.0),
///     ExpirationDate::Days(pos_or_panic!(365.0)),
///     pos_or_panic!(0.5), // current volatility: not used by the inversion
///     Positive::ONE, pos_or_panic!(100.0), dec!(0.05), OptionStyle::Call,
///     Positive::ZERO, None,
/// );
/// let iv = implied_volatility_jaeckel(pos_or_panic!(10.450583572185565), &option)?;
/// assert!((iv.to_dec() - dec!(0.2)).abs() < dec!(1e-12));
/// # Ok::<(), optionstratlib_pricing::error::VolatilityError>(())
/// ```
pub fn implied_volatility_jaeckel(
    market_price: Positive,
    option: &Options,
) -> Result<Positive, VolatilityError> {
    if !matches!(option.option_type, OptionType::European) {
        return Err(VolatilityError::OptionError {
            reason: "Let's Be Rational requires a European vanilla option".into(),
        });
    }
    let maturity = option.time_to_expiration()?;
    // Black is homogeneous in price, forward and strike. Using D*F and D*K
    // lets us invert the quoted premium directly in present-value units.
    let (spot_pv, strike_pv) = discounted_european_legs(option, maturity.to_dec())?;
    black_iv(
        market_price,
        spot_pv,
        strike_pv,
        maturity,
        option.option_style,
    )
}

/// Annualized Black IV from an **undiscounted** forward premium and maturity
/// in years. For a discounted premium, divide it by the discount factor first.
/// A return of `0.25` means 25% per year. There is no 500% volatility ceiling.
/// Near the upper bound, the inversion checks the remaining premium directly
/// and refines Jäckel's estimate in that gap if normalization lost precision.
///
/// # Errors
///
/// - [`VolatilityError::InvalidTime`] when `maturity` is zero.
/// - [`VolatilityError::OptionError`] when `forward` or `strike` is zero.
/// - [`VolatilityError::InvalidPrice`] when `price` is not strictly between
///   `max(F-K, 0)` and `F` for a call, or `max(K-F, 0)` and `K` for a put. At
///   either end there is no strictly positive finite volatility.
/// - [`VolatilityError::NumericalFailure`] when the volatility cannot be
///   resolved at the available precision.
///
/// # Examples
///
/// ```rust
/// use optionstratlib_core::model::{OptionStyle, Positive};
/// use optionstratlib_core::pos_or_panic;
/// use optionstratlib_pricing::volatility::black_forward_implied_volatility_jaeckel;
///
/// let iv = black_forward_implied_volatility_jaeckel(
///     pos_or_panic!(121.0), pos_or_panic!(200.0), pos_or_panic!(80.0),
///     Positive::ONE, OptionStyle::Call,
/// )?;
/// assert!((iv.to_dec() - rust_decimal_macros::dec!(0.519393903175)).abs()
///     < rust_decimal_macros::dec!(1e-12));
/// # Ok::<(), optionstratlib_pricing::error::VolatilityError>(())
/// ```
pub fn black_forward_implied_volatility_jaeckel(
    price: Positive,
    forward: Positive,
    strike: Positive,
    maturity: Positive,
    style: OptionStyle,
) -> Result<Positive, VolatilityError> {
    black_iv(price, forward.to_dec(), strike.to_dec(), maturity, style)
}

fn black_iv(
    price: Positive,
    forward: Decimal,
    strike: Decimal,
    maturity: Positive,
    style: OptionStyle,
) -> Result<Positive, VolatilityError> {
    if maturity.is_zero() {
        return Err(VolatilityError::InvalidTime {
            time: maturity,
            reason: "implied volatility requires positive time to expiry".into(),
        });
    }
    if forward.is_zero() || strike.is_zero() {
        return Err(VolatilityError::OptionError {
            reason: "both Black price legs must be strictly positive".into(),
        });
    }
    let op = "volatility::jaeckel";
    let (upper, other) = match style {
        OptionStyle::Call => (forward, strike),
        OptionStyle::Put => (strike, forward),
    };
    let invalid_price = || VolatilityError::InvalidPrice {
        price,
        reason: "premium must be strictly between intrinsic value and the upper price bound".into(),
    };
    let premium = price.to_dec();
    if premium >= upper || premium.is_zero() {
        return Err(invalid_price());
    }
    let spread = d_sub(upper, other, op)?;
    let gap = d_sub(upper, premium, op)?;
    // Put-call parity, subtracting the closer pair first. Deep ITM,
    // even Decimal may round the intrinsic before it is subtracted from
    // the premium. In that case the OTM price is other - (upper - premium).
    let time_value = if upper <= other {
        premium
    } else if gap <= premium {
        d_sub(other, gap, op)?
    } else {
        d_sub(premium, spread, op)?
    };
    if time_value <= Decimal::ZERO {
        return Err(invalid_price());
    }
    let smaller_leg = decimal_to_f64(upper.min(other))?;
    let relative_gap = decimal_to_f64(gap)? / smaller_leg;
    let total_vol = if spread.is_zero() && gap < time_value {
        // At the money, gap/F = 2*Phi(-total_vol/2). Taking the quantile
        // of the gap preserves Decimal quotes even when price/F rounds to 1.
        -2.0 * inverse_norm_cdf(0.5 * relative_gap)
    } else {
        // ln(large/small) retains close strikes even when their f64 values coincide.
        let log_moneyness = (decimal_to_f64(spread.abs())? / smaller_leg).ln_1p();
        let larger_leg = decimal_to_f64(upper.max(other))?;
        let product = smaller_leg * larger_leg;
        let scale = product.sqrt(); // scan-banned: allow -- positive Decimal legs have an f64 product between 1e-56 and 1e58
        let estimate = total_volatility(decimal_to_f64(time_value)? / scale, -log_moneyness);
        if gap < time_value {
            upper_tail_volatility(
                log_moneyness,
                larger_leg / smaller_leg,
                relative_gap,
                estimate,
            )
        } else {
            estimate.ok_or_else(precision_error)?
        }
    };
    let sqrt_t = decimal_to_f64(maturity.to_dec())?.sqrt(); // scan-banned: allow -- a strictly positive Decimal maturity has a finite positive f64 square root
    let sigma = finite_decimal(total_vol / sqrt_t)
        .filter(|vol| *vol > Decimal::ZERO)
        .ok_or_else(precision_error)?;
    Ok(Positive::new_decimal(sigma)?)
}

/// Check the distance to the Black price cap in units of the smaller leg.
/// Subtracting the normalized premium from its cap can lose this entire gap.
fn upper_tail_volatility(x: f64, leg_ratio: f64, gap: f64, estimate: Option<f64>) -> f64 {
    let gap_at = |vol: f64| {
        let h = x / vol;
        norm_cdf(h - 0.5 * vol) + leg_ratio * norm_cdf(-h - 0.5 * vol)
    };
    if let Some(vol) = estimate
        && (gap_at(vol) - gap).abs() <= GAP_TOLERANCE * gap
    {
        return vol;
    }
    // With z = x/v - v/2 and x >= 0, the second tail is at most Phi(z):
    // the two densities have ratio exp(x) and Phi(z)/phi(z) increases.
    // Hence Phi(z) <= gap <= 2*Phi(z), giving a finite bracket even when
    // the normalized premium rounded all the way to the cap.
    let vol_at = |p| {
        let z = inverse_norm_cdf(p);
        (z * z + 2.0 * x).sqrt() - z // scan-banned: allow -- the radicand is nonnegative and finite for Decimal price legs
    };
    let (mut low, mut high) = (vol_at(gap), vol_at(0.5 * gap));
    for _ in 0..f64::MANTISSA_DIGITS {
        let mid = low + (high - low) * 0.5;
        if mid == low || mid == high {
            break;
        }
        if gap_at(mid) > gap {
            low = mid;
        } else {
            high = mid;
        }
    }
    low + (high - low) * 0.5
}

#[cold]
fn precision_error() -> VolatilityError {
    VolatilityError::NumericalFailure {
        reason: "the Black quote or its positive implied volatility cannot be resolved at the available precision".into(),
    }
}
