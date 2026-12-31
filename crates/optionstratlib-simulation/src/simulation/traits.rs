use crate::error::SimulationError;
use crate::simulation::model::WalkPath;
use crate::simulation::ou::ou_path;
use crate::simulation::{WalkParams, WalkType, path_buffer};
use num_traits::ToPrimitive;
use optionstratlib_core::model::Positive;
use optionstratlib_core::model::decimal::{
    d_add, d_exp, d_exp_f64, d_mul, d_sqrt, d_sqrt_f64, d_sub, decimal_normal_sample_with,
    decimal_to_f64, decimal_uniform_sample_with, finite_decimal, p_sqrt,
};
use optionstratlib_core::utils::deterministic_rng;
use rand::Rng;
use rand_distr::{Distribution, Poisson};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::convert::TryInto;
use std::fmt::{Debug, Display};
use std::ops::AddAssign;

/// Factor `1/2` used by the Itô correction `-0.5 * σ² * dt`.
const HALF: Decimal = dec!(0.5);

/// Upper bound on the per-step Poisson rate `λ * dt` accepted by
/// `jump_diffusion_path`, keeping the Poisson sampler within a finite range.
const MAX_POISSON_RATE: f64 = 1_000_000.0;

/// Log-return chunk used by [`scale_positive_by_exp`] when `exp(log_return)`
/// underflows `Decimal` to zero while `price * exp(log_return)` may still be
/// representable. `exp(-30) ≈ 9.36e-14` keeps ~15 digits of precision in
/// `Decimal` per step.
const EXP_UNDERFLOW_CHUNK: Decimal = dec!(-30);

/// Multiplies a `Positive` price by `exp(log_return)` without silently
/// collapsing a representable positive price to zero when `exp(log_return)`
/// alone underflows `Decimal`.
///
/// If `price` is already zero, returns `Positive::ZERO`. Otherwise, if the
/// final product itself underflows `Decimal` to zero, returns a typed error.
fn scale_positive_by_exp(
    price: Positive,
    log_return: Decimal,
    context: &'static str,
) -> Result<Positive, SimulationError> {
    if price.is_zero() {
        return Ok(Positive::ZERO);
    }
    if log_return >= EXP_UNDERFLOW_CHUNK {
        let mult = d_exp_f64(log_return, context)?;
        let next = price.checked_mul_dec(mult)?;
        if !next.is_zero() {
            return Ok(next);
        }
        return Err(SimulationError::walk_error(&format!(
            "{context}: positive price underflowed Decimal representation"
        )));
    }
    // `exp(log_return)` loses significant digits in `Decimal` well before it
    // hits zero (`exp(-30) ≈ 9.36e-14` still has ~15 digits, whereas
    // `exp(-64.4) ≈ 1e-28` has only 1). Apply the exponent in `-30` chunks so
    // each factor stays well inside `Decimal` precision.
    let mut scaled = price;
    let mut remaining = log_return;
    while remaining < Decimal::ZERO {
        let step = if remaining < EXP_UNDERFLOW_CHUNK {
            EXP_UNDERFLOW_CHUNK
        } else {
            remaining
        };
        let factor = d_exp_f64(step, context)?;
        scaled = scaled.checked_mul_dec(factor)?;
        if scaled.is_zero() {
            return Err(SimulationError::walk_error(&format!(
                "{context}: positive price underflowed Decimal representation"
            )));
        }
        remaining = d_sub(remaining, step, context)?;
    }
    Ok(scaled)
}

/// Runs a built-in walk kernel on the random stream `params.seed` selects.
///
/// `Some(seed)` draws from a fresh [`deterministic_rng`]`(seed)`, one per
/// generated path, so a seeded path is reproducible bit for bit. `None`
/// draws from the thread RNG, exactly the stream the unseeded
/// `decimal_normal_sample()` reads: the same generator, advanced by the same
/// draws in the same order. Each kernel is monomorphised for both
/// generators, so the inner loop makes no dynamic call.
macro_rules! with_walk_rng {
    ($params:expr, $kernel:ident) => {
        match $params.seed {
            Some(seed) => $kernel($params, &mut deterministic_rng(seed)),
            None => $kernel($params, &mut rand::rng()),
        }
    };
}

/// Built-in GARCH(1,1) walk kernel: simulates the price path together with
/// the volatility path that drove it.
///
/// This is the shared implementation behind the default
/// [`WalkTypeAble::garch`] and [`WalkTypeAble::garch_with_vol`] methods, exposed
/// publicly so custom walkers overriding one of them can compose or wrap
/// the built-in dynamics instead of reimplementing them.
///
/// # Errors
///
/// Same as [`WalkTypeAble::garch`].
pub fn garch_walk<X, Y>(params: &WalkParams<X, Y>) -> Result<WalkPath, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
{
    with_walk_rng!(params, garch_path)
}

/// Body of [`garch_walk`], drawing its normal samples from `rng`.
fn garch_path<X, Y, R>(params: &WalkParams<X, Y>, rng: &mut R) -> Result<WalkPath, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
    R: Rng + ?Sized,
{
    match params.walk_type {
        WalkType::Garch {
            dt,
            drift,
            volatility,
            alpha,
            beta,
        } => {
            // `alpha + beta` is the stationarity test itself, so it has to be
            // formed before it can be compared; at `alpha = beta = MAX` the
            // raw operator aborts instead of reporting the violation.
            let persistence = alpha.checked_add(&beta)?;
            if persistence >= Decimal::ONE {
                return Err(SimulationError::GarchStationarity { alpha, beta });
            }

            let mut path = path_buffer(params.size, 1)?;
            let mut vols = path_buffer(params.size, 1)?;
            let mut price = params.ystep_as_positive()?.to_dec();
            path.push(Positive::new_decimal(price).unwrap_or(Positive::ZERO));
            vols.push(volatility);

            // --- initial conditional variance (annualised) ---
            let mut var = volatility.checked_mul(&volatility)?; // σ₀²
            // Annualised squared shock of the previous step, `σ²·Z²`. It starts
            // at its expected value, so the first step has variance σ₀².
            let mut prev_shock2 = var.to_dec();
            // `1 - alpha - beta` is strictly positive by the stationarity
            // check above; the subtraction order is preserved so the
            // long-run variance is bit-identical to the previous form.
            let stationary_weight = d_sub(
                d_sub(Decimal::ONE, alpha.to_dec(), "simulation::garch::omega")?,
                beta.to_dec(),
                "simulation::garch::omega",
            )?;
            let omega = volatility
                .checked_powu(2)?
                .checked_mul_dec(stationary_weight)?; // 0.002

            // pre-compute √dt
            let sqrt_dt = decimal_to_f64(dt.to_dec())?.sqrt(); // scan-banned: allow -- f64 `sqrt`: returns NaN for negative input, it does not abort; the non-finite value is rejected at the `Decimal` boundary
            let sqrt_dt_dec = finite_decimal(sqrt_dt).ok_or_else(|| {
                SimulationError::non_finite("simulation::garch::sqrt_dt", sqrt_dt)
            })?;

            for _ in 1..params.size {
                // 1) update variance
                var = omega
                    .checked_add(&alpha.checked_mul_dec(prev_shock2)?)?
                    .checked_add(&beta.checked_mul(&var)?)?;

                // 2) shock with the right scale σ√dt·Z
                let z = decimal_normal_sample_with(rng);
                // `var` is kept in annualized-squared units, so sqrt is
                // the annualized conditional volatility at this step; it
                // feeds both the shock and the reported vol path.
                // `f64` square root (#860): correctly rounded on every platform.
                let var_sqrt = Positive::new_decimal(d_sqrt_f64(
                    var.to_dec(),
                    "simulation::traits::garch_walk",
                )?)?;
                let shock = d_mul(z, var_sqrt.to_dec(), "simulation::garch::eps")?; // σₜ·Z
                let eps = d_mul(shock, sqrt_dt_dec, "simulation::garch::eps")?; // εₜ

                // 3) Itô-adjusted drift `(μ - ½σ_t²) * dt` plus shock `ε_t`
                let half_var = d_mul(HALF, var.to_dec(), "simulation::garch::ito")?;
                let ret = d_add(
                    d_mul(
                        d_sub(drift, half_var, "simulation::garch::ito")?,
                        dt.to_dec(),
                        "simulation::garch::ret",
                    )?,
                    eps,
                    "simulation::garch::ret",
                )?;

                // 4) price update
                price = d_mul(
                    price,
                    d_exp_f64(ret, "simulation::garch::price")?,
                    "simulation::garch::price",
                )?;
                path.push(Positive::new_decimal(price).unwrap_or(Positive::ZERO));
                vols.push(var_sqrt);

                // 5) store the annualised squared shock, `εₜ²/dt`: `var` is
                // annualised, and `εₜ²` is the variance of one step.
                prev_shock2 = d_mul(shock, shock, "simulation::garch::shock_squared")?;
            }
            Ok(WalkPath {
                prices: path,
                vols: Some(vols),
            })
        }
        _ => Err(SimulationError::InvalidWalkType { expected: "GARCH" }),
    }
}

/// Built-in Heston walk kernel: simulates the price path together with
/// the volatility path that drove it.
///
/// This is the shared implementation behind the default
/// [`WalkTypeAble::heston`] and [`WalkTypeAble::heston_with_vol`] methods, exposed
/// publicly so custom walkers overriding one of them can compose or wrap
/// the built-in dynamics instead of reimplementing them.
///
/// # Errors
///
/// Same as [`WalkTypeAble::heston`].
pub fn heston_walk<X, Y>(params: &WalkParams<X, Y>) -> Result<WalkPath, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
{
    with_walk_rng!(params, heston_path)
}

/// Body of [`heston_walk`], drawing its normal samples from `rng`.
fn heston_path<X, Y, R>(params: &WalkParams<X, Y>, rng: &mut R) -> Result<WalkPath, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
    R: Rng + ?Sized,
{
    match params.walk_type {
        WalkType::Heston {
            dt,
            drift,
            volatility,
            kappa,
            theta,
            xi,
            rho,
        } => {
            // Validate parameters
            if rho < -Decimal::ONE || rho > Decimal::ONE {
                return Err(SimulationError::InvalidCorrelation { rho });
            }

            let mut values = path_buffer(params.size, 0)?;
            let mut vols = path_buffer(params.size, 0)?;
            let mut price: Positive = params.ystep_as_positive()?;

            // Initial variance is the square of initial volatility
            let mut variance = d_mul(
                volatility.to_dec(),
                volatility.to_dec(),
                "simulation::heston::variance0",
            )?;

            values.push(price); // Add initial value
            vols.push(volatility);

            let dt_sqrt = d_sqrt(dt.to_dec(), "simulation::heston::sqrt_dt")
                .map_err(|_| SimulationError::walk_error("Heston: sqrt(dt) failed (overflow)"))?;
            // sqrt(1 - rho^2) depends only on `rho`, hoist out of the
            // hot loop so we don't recompute it per step.
            let one_minus_rho_sq = d_sub(
                Decimal::ONE,
                d_mul(rho, rho, "simulation::heston::one_minus_rho_sq")?,
                "simulation::heston::one_minus_rho_sq",
            )?;
            let one_minus_rho_sq_sqrt = d_sqrt(
                one_minus_rho_sq,
                "simulation::heston::one_minus_rho_sq_sqrt",
            )
            .map_err(|_| {
                SimulationError::walk_error(
                    "Heston: sqrt(1 - rho^2) failed (rho out of range or overflow)",
                )
            })?;
            // A zero-step walk has nothing to simulate past the seeded
            // initial value; `size - 1` underflows there and, in release,
            // turns the loop bound into `usize::MAX`. `size` is a step count,
            // not a financial value, so the range below is the loop bound
            // rather than a hidden clamp on a price.
            // `1..size` is empty for a zero size and has `size - 1` items otherwise.
            for _ in 1..params.size {
                // Generate correlated random numbers
                let z1 = decimal_normal_sample_with(rng);
                let z2 = d_add(
                    d_mul(rho, z1, "simulation::heston::z2")?,
                    d_mul(
                        one_minus_rho_sq_sqrt,
                        decimal_normal_sample_with(rng),
                        "simulation::heston::z2",
                    )?,
                    "simulation::heston::z2",
                )?;

                // Ensure variance stays positive (modified Euler scheme with truncation)
                let variance_sqrt = d_sqrt_f64(variance, "simulation::heston::variance_sqrt")
                    .map_err(|_| {
                        SimulationError::walk_error("Heston: sqrt(variance) failed (overflow)")
                    })?;
                let variance_drift = d_mul(
                    d_mul(
                        kappa.to_dec(),
                        d_sub(theta.to_dec(), variance, "simulation::heston::variance_gap")?,
                        "simulation::heston::variance_drift",
                    )?,
                    dt.to_dec(),
                    "simulation::heston::variance_drift",
                )?;
                let variance_diffusion = d_mul(
                    d_mul(
                        d_mul(
                            xi.to_dec(),
                            variance_sqrt,
                            "simulation::heston::variance_diffusion",
                        )?,
                        z2,
                        "simulation::heston::variance_diffusion",
                    )?,
                    dt_sqrt,
                    "simulation::heston::variance_diffusion",
                )?;
                let variance_new = d_add(
                    d_add(variance, variance_drift, "simulation::heston::variance_new")?,
                    variance_diffusion,
                    "simulation::heston::variance_new",
                )?
                .max(Decimal::ZERO);

                // Adapted Euler-Maruyama price step with Itô correction:
                // (μ - ½v_t) * dt + √v_t * z1 * √dt
                let half_variance = d_mul(HALF, variance, "simulation::heston::ito")?;
                let price_change = d_add(
                    d_mul(
                        d_sub(drift, half_variance, "simulation::heston::ito")?,
                        dt.to_dec(),
                        "simulation::heston::price_change",
                    )?,
                    d_mul(
                        d_mul(variance_sqrt, z1, "simulation::heston::price_change")?,
                        dt_sqrt,
                        "simulation::heston::price_change",
                    )?,
                    "simulation::heston::price_change",
                )?;

                price =
                    price.checked_mul_dec(d_exp_f64(price_change, "simulation::heston::price")?)?;
                variance = variance_new;

                values.push(price);
                // Instantaneous annualized volatility after the step;
                // CIR variance is truncated at zero so sqrt always exists.
                let vol_step =
                    d_sqrt_f64(variance, "simulation::heston::vol_step").map_err(|_| {
                        SimulationError::walk_error("Heston: sqrt(variance) failed (overflow)")
                    })?;
                vols.push(Positive::new_decimal(vol_step).unwrap_or(Positive::ZERO));
            }

            Ok(WalkPath {
                prices: values,
                vols: Some(vols),
            })
        }
        _ => Err(SimulationError::InvalidWalkType { expected: "Heston" }),
    }
}

/// Built-in Custom (mean-reverting volatility) walk kernel: simulates the price path together with
/// the volatility path that drove it.
///
/// This is the shared implementation behind the default
/// [`WalkTypeAble::custom`] and [`WalkTypeAble::custom_with_vol`] methods, exposed
/// publicly so custom walkers overriding one of them can compose or wrap
/// the built-in dynamics instead of reimplementing them.
///
/// # Errors
///
/// Same as [`WalkTypeAble::custom`].
pub fn custom_walk<X, Y>(params: &WalkParams<X, Y>) -> Result<WalkPath, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
{
    with_walk_rng!(params, custom_path)
}

/// Body of [`custom_walk`], drawing its normal samples from `rng`.
fn custom_path<X, Y, R>(params: &WalkParams<X, Y>, rng: &mut R) -> Result<WalkPath, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
    R: Rng + ?Sized,
{
    match params.walk_type {
        WalkType::Custom {
            dt,
            drift,
            volatility,
            vov,
            vol_speed,
            vol_mean,
        } => {
            let vols = ou_path(volatility, vol_mean, vol_speed, vov, dt, params.size, rng)?;

            let sqrt_dt = p_sqrt(&dt, "simulation::traits::custom_walk")?;
            let mut price = params.ystep_as_positive()?.to_dec();
            let mut path = path_buffer(params.size, 1)?;
            let mut vols_out = path_buffer(params.size, 1)?;
            path.push(Positive::new_decimal(price).unwrap_or(Positive::ZERO));
            vols_out.push(volatility);

            // A zero-step walk has nothing to simulate past the seeded
            // initial value; `size - 1` underflows there. `size` is a step
            // count, not a financial value.
            for (&vol, _) in vols.iter().zip(1..params.size) {
                let z = decimal_normal_sample_with(rng);
                let sigma_abs = d_mul(vol.to_dec(), price, "simulation::custom::sigma_abs")?;
                let random_step = d_mul(
                    d_mul(z, sigma_abs, "simulation::custom::random_step")?,
                    sqrt_dt.to_dec(),
                    "simulation::custom::random_step",
                )?;

                price = d_add(
                    price,
                    d_add(
                        d_mul(drift, dt.to_dec(), "simulation::custom::price")?,
                        random_step,
                        "simulation::custom::price",
                    )?,
                    "simulation::custom::price",
                )?;
                path.push(
                    Positive::new_decimal(price.max(Decimal::ZERO)).unwrap_or(Positive::ZERO),
                );
                // The OU volatility that generated this step.
                vols_out.push(vol);
            }

            Ok(WalkPath {
                prices: path,
                vols: Some(vols_out),
            })
        }
        _ => Err(SimulationError::InvalidWalkType { expected: "Custom" }),
    }
}

/// Built-in Telegraph (two-state regime switching) walk kernel: simulates the price path together with
/// the volatility path that drove it.
///
/// This is the shared implementation behind the default
/// [`WalkTypeAble::telegraph`] and [`WalkTypeAble::telegraph_with_vol`] methods, exposed
/// publicly so custom walkers overriding one of them can compose or wrap
/// the built-in dynamics instead of reimplementing them.
///
/// # Errors
///
/// Same as [`WalkTypeAble::telegraph`].
pub fn telegraph_walk<X, Y>(params: &WalkParams<X, Y>) -> Result<WalkPath, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
{
    with_walk_rng!(params, telegraph_path)
}

/// Body of [`telegraph_walk`], drawing its normal and uniform samples from
/// `rng`.
///
/// The initial regime takes the sign of one normal draw; each step then
/// draws the uniform of the regime-switch trial, then the price normal.
fn telegraph_path<X, Y, R>(
    params: &WalkParams<X, Y>,
    rng: &mut R,
) -> Result<WalkPath, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
    R: Rng + ?Sized,
{
    match params.walk_type {
        WalkType::Telegraph {
            dt,
            drift,
            volatility,
            lambda_up,
            lambda_down,
            vol_multiplier_up,
            vol_multiplier_down,
        } => {
            let mut values = path_buffer(params.size, 0)?;
            let mut vols = path_buffer(params.size, 0)?;
            let mut price = params.ystep_as_positive()?.to_dec();
            values.push(Positive::new_decimal(price).unwrap_or(Positive::ZERO));
            vols.push(volatility);

            // Initialize telegraph state randomly
            // The sign of the draw, read on the `Decimal` itself (#828): no
            // conversion, so no failed conversion to read as zero.
            let mut state: i8 = if decimal_normal_sample_with(rng) < Decimal::ZERO {
                1
            } else {
                -1
            };

            let sqrt_dt = p_sqrt(&dt, "simulation::traits::telegraph_walk")?;
            let vol_mult_up = vol_multiplier_up.unwrap_or(Positive::ONE);
            let vol_mult_down = vol_multiplier_down.unwrap_or(Positive::ONE);

            // `lambda` is non-negative, so the exponent is non-positive; an
            // arbitrarily fast transition rate flushes `e^x` to zero, which
            // is the limit `transition_prob -> 1`. It depends on the state
            // only, so both are computed once per path instead of every step
            // (#860), with the same operations.
            let transition_probability = |lambda: Decimal| {
                d_sub(
                    Decimal::ONE,
                    d_exp(
                        d_mul(-lambda, dt.to_dec(), "simulation::telegraph::transition")?,
                        "simulation::telegraph::transition",
                    )?,
                    "simulation::telegraph::transition",
                )
            };
            let leave_up = transition_probability(lambda_down.to_dec())?;
            let leave_down = transition_probability(lambda_up.to_dec())?;

            for _ in 1..params.size {
                let transition_prob = if state == 1 { leave_up } else { leave_down };

                // Bernoulli trial on a genuine U(0,1) draw (#683):
                // `P(switch) = 1 - e^(-λ·dt)`.
                if decimal_uniform_sample_with(rng) < transition_prob {
                    state *= -1;
                }

                // Apply volatility multiplier based on current state
                let current_vol = if state == 1 {
                    volatility.checked_mul(&vol_mult_up)?
                } else {
                    volatility.checked_mul(&vol_mult_down)?
                };

                // Generate price change
                let z = decimal_normal_sample_with(rng);
                let diffusion = d_mul(
                    d_mul(
                        current_vol.to_dec(),
                        sqrt_dt.to_dec(),
                        "simulation::telegraph::diffusion",
                    )?,
                    z,
                    "simulation::telegraph::diffusion",
                )?;
                let current_var = d_mul(
                    current_vol.to_dec(),
                    current_vol.to_dec(),
                    "simulation::telegraph::ito",
                )?;
                let half_var = d_mul(HALF, current_var, "simulation::telegraph::ito")?;
                let drift_term = d_mul(
                    d_sub(drift, half_var, "simulation::telegraph::ito")?,
                    dt.to_dec(),
                    "simulation::telegraph::drift",
                )?;

                // Update price using geometric Brownian motion with regime-dependent volatility
                let price_change = d_add(drift_term, diffusion, "simulation::telegraph::price")?;
                price = d_mul(
                    price,
                    d_exp_f64(price_change, "simulation::telegraph::price")?,
                    "simulation::telegraph::price",
                )?;

                values.push(Positive::new_decimal(price).unwrap_or(Positive::ZERO));
                // Regime volatility that generated this step.
                vols.push(current_vol);
            }

            Ok(WalkPath {
                prices: values,
                vols: Some(vols),
            })
        }
        _ => Err(SimulationError::InvalidWalkType {
            expected: "Telegraph",
        }),
    }
}

/// Built-in Brownian kernel, drawing its normal samples from `rng`.
fn brownian_path<X, Y, R>(
    params: &WalkParams<X, Y>,
    rng: &mut R,
) -> Result<Vec<Positive>, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
    R: Rng + ?Sized,
{
    match params.walk_type {
        WalkType::Brownian {
            dt,
            drift,
            volatility,
        } => {
            let mut values = path_buffer(params.size, 1)?;
            let start: Positive = params.ystep_as_positive()?;
            values.push(start);
            let mut x: Decimal = start.to_dec();
            let sigma_abs = volatility.checked_mul(&start)?.to_dec();
            let sqrt_dt = decimal_to_f64(dt.to_dec())?.sqrt(); // scan-banned: allow -- f64 `sqrt`: returns NaN for negative input, it does not abort; the non-finite value is rejected at the `Decimal` boundary
            let sqrt_dt_dec = finite_decimal(sqrt_dt).ok_or_else(|| {
                SimulationError::non_finite("simulation::brownian::sqrt_dt", sqrt_dt)
            })?;

            for _ in 1..params.size {
                let z = decimal_normal_sample_with(rng);
                let diffusion = d_mul(
                    d_mul(sigma_abs, sqrt_dt_dec, "simulation::brownian::diffusion")?,
                    z,
                    "simulation::brownian::diffusion",
                )?;
                let drift_term = d_mul(drift, dt.to_dec(), "simulation::brownian::drift")?;
                x = d_add(
                    x,
                    d_add(drift_term, diffusion, "simulation::brownian::step")?,
                    "simulation::brownian::step",
                )?;
                values.push(Positive::new_decimal(x.max(Decimal::ZERO)).unwrap_or(Positive::ZERO));
            }

            Ok(values)
        }
        _ => Err(SimulationError::InvalidWalkType {
            expected: "Brownian",
        }),
    }
}

/// Built-in geometric Brownian kernel, drawing its normal samples from `rng`.
fn geometric_brownian_path<X, Y, R>(
    params: &WalkParams<X, Y>,
    rng: &mut R,
) -> Result<Vec<Positive>, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
    R: Rng + ?Sized,
{
    match params.walk_type {
        WalkType::GeometricBrownian {
            dt,
            drift,
            volatility,
        } => {
            let mut values = path_buffer(params.size, 0)?;
            let mut current_value: Positive = params.ystep_as_positive()?;
            values.push(current_value);
            let sqrt_dt = p_sqrt(&dt, "simulation::traits::geometric_brownian")?;
            if params.size <= 1 {
                return Ok(values);
            }
            // (μ - ½σ²) * dt: Itô correction so `drift` is the annualized
            // arithmetic expected return (`E[S_T] = S_0 * exp(μ * T)`).
            let sigma_sq = d_mul(
                volatility.to_dec(),
                volatility.to_dec(),
                "simulation::gbm::ito",
            )?;
            let half_sigma_sq = d_mul(HALF, sigma_sq, "simulation::gbm::ito")?;
            let drift_dt = d_mul(
                d_sub(drift, half_sigma_sq, "simulation::gbm::ito")?,
                dt.to_dec(),
                "simulation::gbm::drift",
            )?;

            for _ in 1..params.size {
                // σ * √dt * Z
                let diffusion = d_mul(
                    d_mul(
                        decimal_normal_sample_with(rng),
                        volatility.to_dec(),
                        "simulation::gbm::diffusion",
                    )?,
                    sqrt_dt.to_dec(),
                    "simulation::gbm::diffusion",
                )?;
                // (μ - ½σ²) * dt + σ * √dt * Z
                let log_return = d_add(drift_dt, diffusion, "simulation::gbm::log_return")?;
                // `f64` exponential (#860), about 1e-16 relative.
                current_value = current_value
                    .checked_mul_dec(d_exp_f64(log_return, "simulation::gbm::price")?)?;
                values.push(current_value);
            }
            Ok(values)
        }
        _ => Err(SimulationError::InvalidWalkType {
            expected: "GeometricBrownian",
        }),
    }
}

/// Built-in log-returns kernel, drawing its normal samples from `rng`.
fn log_returns_path<X, Y, R>(
    params: &WalkParams<X, Y>,
    rng: &mut R,
) -> Result<Vec<Positive>, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
    R: Rng + ?Sized,
{
    match params.walk_type {
        WalkType::LogReturns {
            dt,
            expected_return,
            volatility,
            autocorrelation,
        } => {
            let mut values = path_buffer(params.size, 1)?;
            let mut price: Positive = params.ystep_as_positive()?;
            values.push(price);

            let sqrt_dt = decimal_to_f64(dt.to_dec())?.sqrt(); // scan-banned: allow -- f64 `sqrt`: returns NaN for negative input, it does not abort; the non-finite value is rejected at the `Decimal` boundary
            let sqrt_dt_dec = finite_decimal(sqrt_dt).ok_or_else(|| {
                SimulationError::non_finite("simulation::log_returns::sqrt_dt", sqrt_dt)
            })?;
            let mut prev_log_ret = Decimal::ZERO;

            for _ in 1..params.size {
                let z = decimal_normal_sample_with(rng);
                let diffusion = d_mul(
                    d_mul(z, volatility.to_dec(), "simulation::log_returns::diffusion")?,
                    sqrt_dt_dec,
                    "simulation::log_returns::diffusion",
                )?;
                let mut log_ret = d_add(
                    d_mul(
                        expected_return,
                        dt.to_dec(),
                        "simulation::log_returns::log_ret",
                    )?,
                    diffusion,
                    "simulation::log_returns::log_ret",
                )?;

                if let Some(ac) = autocorrelation {
                    if !(-Decimal::ONE..=Decimal::ONE).contains(&ac) {
                        return Err(SimulationError::InvalidAutocorrelation { value: ac });
                    }
                    log_ret = d_add(
                        log_ret,
                        d_mul(ac, prev_log_ret, "simulation::log_returns::autocorrelation")?,
                        "simulation::log_returns::autocorrelation",
                    )?;
                }

                // actualizar precio
                price =
                    price.checked_mul_dec(d_exp_f64(log_ret, "simulation::log_returns::price")?)?;
                values.push(price);

                prev_log_ret = log_ret;
            }
            Ok(values)
        }
        _ => Err(SimulationError::InvalidWalkType {
            expected: "LogReturns",
        }),
    }
}

/// Built-in mean-reverting kernel, drawing its normal samples from `rng`.
fn mean_reverting_path<X, Y, R>(
    params: &WalkParams<X, Y>,
    rng: &mut R,
) -> Result<Vec<Positive>, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
    R: Rng + ?Sized,
{
    match params.walk_type {
        WalkType::MeanReverting {
            dt,
            volatility,
            speed,
            mean, // mean level or initial value
        } => {
            let sigma_abs = volatility.checked_mul(&mean)?;
            ou_path(
                params.ystep_as_positive()?,
                mean,
                speed,
                sigma_abs,
                dt,
                params.size,
                rng,
            )
        }

        _ => Err(SimulationError::InvalidWalkType {
            expected: "MeanReverting",
        }),
    }
}

/// Built-in Merton (1976) log-return jump-diffusion kernel, drawing its
/// normal and Poisson samples from `rng`.
///
/// Each step draws the diffusion standard normal `Z`, then (when
/// `intensity * dt > 0`) samples the jump count `N ~ Poisson(intensity * dt)`
/// from `rng`. When `N > 0`, it draws a single standard normal `Z_J` to form
/// the aggregate log-jump `N * jump_mean + sqrt(N) * jump_volatility * Z_J`,
/// which has the exact distribution of the sum of `N` i.i.d.
/// `N(jump_mean, jump_volatility^2)` jumps at `O(1)` cost. When
/// `intensity == 0` or `dt == 0`, no Poisson or jump-size draws are made and
/// the random stream matches [`geometric_brownian_path`].
fn jump_diffusion_path<X, Y, R>(
    params: &WalkParams<X, Y>,
    rng: &mut R,
) -> Result<Vec<Positive>, SimulationError>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
    R: Rng + ?Sized,
{
    match params.walk_type {
        WalkType::JumpDiffusion {
            dt,
            drift,
            volatility,
            intensity,
            jump_mean,
            jump_volatility,
        } => {
            let mut values = path_buffer(params.size, 1)?;
            let mut price: Positive = params.ystep_as_positive()?;
            values.push(price);

            let sqrt_dt = p_sqrt(&dt, "simulation::traits::jump_diffusion")?;
            let lambda_dt = intensity.checked_mul(&dt)?;
            let poisson = if lambda_dt.is_zero() {
                None
            } else {
                let rate = decimal_to_f64(lambda_dt.to_dec())?;
                if !rate.is_finite() || rate > MAX_POISSON_RATE {
                    return Err(SimulationError::invalid_parameters(&format!(
                        "JumpDiffusion: Poisson rate lambda * dt = {lambda_dt} exceeds sampler limit {MAX_POISSON_RATE}"
                    )));
                }
                let dist = Poisson::<f64>::new(rate).map_err(|e| {
                    SimulationError::invalid_parameters(&format!(
                        "JumpDiffusion: invalid Poisson rate lambda * dt = {lambda_dt}: {e}"
                    ))
                })?;
                Some(dist)
            };

            if params.size <= 1 {
                return Ok(values);
            }

            // Merton jump compensator: λ * k̄, where k̄ = exp(μ_J + ½σ_J²) - 1.
            let compensator = if intensity.is_zero() {
                Decimal::ZERO
            } else {
                let half_jump_var = d_mul(
                    HALF,
                    d_mul(
                        jump_volatility.to_dec(),
                        jump_volatility.to_dec(),
                        "simulation::jump::compensator",
                    )?,
                    "simulation::jump::compensator",
                )?;
                let k_bar = d_sub(
                    d_exp_f64(
                        d_add(jump_mean, half_jump_var, "simulation::jump::compensator")?,
                        "simulation::jump::compensator",
                    )?,
                    Decimal::ONE,
                    "simulation::jump::compensator",
                )?;
                d_mul(intensity.to_dec(), k_bar, "simulation::jump::compensator")?
            };

            // (μ - ½σ² - λ * k̄) * dt
            let half_sigma_sq = d_mul(
                HALF,
                d_mul(
                    volatility.to_dec(),
                    volatility.to_dec(),
                    "simulation::jump::ito",
                )?,
                "simulation::jump::ito",
            )?;
            let drift_dt = d_mul(
                d_sub(
                    d_sub(drift, half_sigma_sq, "simulation::jump::ito")?,
                    compensator,
                    "simulation::jump::drift",
                )?,
                dt.to_dec(),
                "simulation::jump::drift",
            )?;

            for _ in 1..params.size {
                let z = decimal_normal_sample_with(rng);
                let diffusion = d_mul(
                    d_mul(
                        volatility.to_dec(),
                        sqrt_dt.to_dec(),
                        "simulation::jump::diffusion",
                    )?,
                    z,
                    "simulation::jump::diffusion",
                )?;

                let mut jump_sum = Decimal::ZERO;
                if let Some(ref dist) = poisson {
                    let count_f64 = dist.sample(rng);
                    let n_jumps = count_f64.to_u64().ok_or_else(|| {
                        SimulationError::non_finite("simulation::jump::poisson_count", count_f64)
                    })?;
                    if n_jumps > 0 {
                        let n_dec = Decimal::from(n_jumps);
                        let sqrt_n = d_sqrt_f64(n_dec, "simulation::jump::sqrt_n")?;
                        let z_j = decimal_normal_sample_with(rng);
                        let mean_part = d_mul(n_dec, jump_mean, "simulation::jump::sum")?;
                        let vol_part = d_mul(
                            d_mul(z_j, jump_volatility.to_dec(), "simulation::jump::size")?,
                            sqrt_n,
                            "simulation::jump::size",
                        )?;
                        jump_sum = d_add(mean_part, vol_part, "simulation::jump::sum")?;
                    }
                }

                let log_return = d_add(
                    d_add(drift_dt, diffusion, "simulation::jump::log_return")?,
                    jump_sum,
                    "simulation::jump::log_return",
                )?;
                price = scale_positive_by_exp(price, log_return, "simulation::jump::price")?;
                values.push(price);
            }

            Ok(values)
        }
        _ => Err(SimulationError::InvalidWalkType {
            expected: "JumpDiffusion",
        }),
    }
}
/// Object-safe helper trait that exposes a `Clone`-compatible operation for
/// [`WalkTypeAble`] trait objects.
///
/// `Clone::clone` requires `Self: Sized`, so it cannot be invoked through
/// `dyn WalkTypeAble<X, Y>` directly. `WalkTypeAbleClone::clone_box` returns an
/// owned `Box<dyn WalkTypeAble<X, Y>>` instead, which lets the generic
/// `Clone for Box<dyn WalkTypeAble<X, Y>>` implementation work uniformly for
/// any concrete walker that is `Clone + 'static`.
///
/// You should never implement this trait by hand: a blanket impl covers every
/// `T: WalkTypeAble<X, Y> + Clone + 'static`. Just `#[derive(Clone)]` on your
/// concrete walker and the trait object gains `Clone` for free.
pub trait WalkTypeAbleClone<X, Y>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
{
    /// Returns a boxed clone of this walker as a trait object.
    #[must_use]
    fn clone_box(&self) -> Box<dyn WalkTypeAble<X, Y>>;
}

impl<T, X, Y> WalkTypeAbleClone<X, Y> for T
where
    T: 'static + WalkTypeAble<X, Y> + Clone,
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
{
    #[inline]
    fn clone_box(&self) -> Box<dyn WalkTypeAble<X, Y>> {
        Box::new(self.clone())
    }
}

/// Trait for implementing various random walk models and stochastic processes.
///
/// This trait provides methods to generate different types of stochastic processes commonly
/// used in financial modeling, time series analysis, and simulation studies. Each method
/// implements a specific type of random walk based on the parameters provided.
///
/// The trait is generic over types `X` and `Y`, which represent the x-axis (typically time)
/// and y-axis (typically price or value) components respectively.
///
/// # Type Parameters
///
/// * `X` - The type for the x-axis values (typically time), must be `Copy`, convertible to `Positive`,
///   implement `AddAssign`, and implement `Display`.
/// * `Y` - The type for the y-axis values (typically price), must be `Copy`, convertible to `Positive`,
///   and implement `Display`.
///
/// # Methods
///
/// The trait provides methods for generating the following stochastic processes:
/// - Brownian motion (standard random walk)
/// - Geometric Brownian motion
/// - Log returns process with optional autocorrelation
/// - Mean reverting (Ornstein-Uhlenbeck) process
/// - Jump diffusion process
/// - GARCH (Generalized Autoregressive Conditional Heteroskedasticity)
/// - Heston stochastic volatility model
/// - Custom stochastic process with mean-reverting volatility
///
/// # Object safety and cloning
///
/// `WalkTypeAble` is object-safe: you can hold it behind `Box<dyn WalkTypeAble<X, Y>>`
/// (e.g., inside [`WalkParams`]). The super-trait [`WalkTypeAbleClone`] provides an
/// object-safe `clone_box` hook that `Box<dyn WalkTypeAble<X, Y>>: Clone` delegates
/// to. Concrete walkers must therefore implement `WalkTypeAbleClone` — a blanket
/// impl covers every `T: WalkTypeAble<X, Y> + Clone + 'static`, so in practice it
/// is enough to add `#[derive(Clone)]` to your walker struct and the object-safe
/// clone path works automatically.
///
/// Walkers that cannot be `Clone` may implement `WalkTypeAbleClone::clone_box`
/// by hand, but doing so is rarely necessary.
///
/// # Seeding
///
/// Every default walk method (and the public kernels [`garch_walk`],
/// [`heston_walk`], [`custom_walk`], [`telegraph_walk`]) reads
/// [`WalkParams::seed`]: `Some(seed)` draws the whole path from
/// [`optionstratlib_core::utils::deterministic_rng`]`(seed)`, so it is
/// reproducible bit for bit; `None` draws from the thread RNG. A walker that
/// overrides a method and draws its own randomness should do the same with
/// [`optionstratlib_core::model::decimal::decimal_normal_sample_with`] to keep
/// seeded runs reproducible.
///
/// # Thread safety
///
/// A walker is `Send + Sync`: [`crate::simulation::simulator::Simulator::new`]
/// builds its walks on the rayon pool, each walk on a clone of the shared
/// [`WalkParams`], so the boxed walker crosses threads (#860). Keep any
/// interior state behind `Arc`, an atomic or a `Mutex`, not `Rc` or `RefCell`.
///
/// # Output contract
///
/// The walk generators (`generator_optionchain`, `generator_positive`,
/// `generator_optionseries`) treat the FIRST element of a walker's output as a
/// duplicate of the initial value and skip it. A walker may return an empty
/// vector or a single element; the generators then yield only the initial
/// step. Returning fewer than `params.size` values is allowed and simply
/// shortens the walk.
pub trait WalkTypeAble<X, Y>: WalkTypeAbleClone<X, Y> + Send + Sync
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
{
    /// Dispatches to the walk method matching `params.walk_type`.
    ///
    /// This is the single authoritative variant→method dispatch: generators
    /// call `generate` instead of matching on [`WalkType`] themselves, so
    /// adding a new walk variant only requires extending the enum and this
    /// trait — no generator changes.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters; `params.walk_type` selects the process.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - The generated path, per
    ///   the contract of the selected walk method.
    ///
    /// # Errors
    ///
    /// Propagates the error of the dispatched walk method (see each method's
    /// documentation).
    fn generate(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        match &params.walk_type {
            WalkType::Brownian { .. } => self.brownian(params),
            WalkType::GeometricBrownian { .. } => self.geometric_brownian(params),
            WalkType::LogReturns { .. } => self.log_returns(params),
            WalkType::MeanReverting { .. } => self.mean_reverting(params),
            WalkType::JumpDiffusion { .. } => self.jump_diffusion(params),
            WalkType::Garch { .. } => self.garch(params),
            WalkType::Heston { .. } => self.heston(params),
            WalkType::Custom { .. } => self.custom(params),
            WalkType::Telegraph { .. } => self.telegraph(params),
            WalkType::Historical { .. } => self.historical(params),
        }
    }

    /// Like [`WalkTypeAble::generate`], but also exposes the per-step
    /// volatility path for walk types whose volatility varies over time.
    ///
    /// For the stochastic-volatility variants (`Garch`, `Heston`, `Custom`,
    /// `Telegraph`) the returned [`WalkPath::vols`] carries the ANNUALIZED
    /// volatility prevailing at each step, aligned index-by-index with
    /// [`WalkPath::prices`]. For every other variant `vols` is `None` — the
    /// constant volatility is available via [`WalkType::volatility`], and
    /// `Historical` per-step estimates are the caller's concern (see
    /// `simulation::walk_steps`).
    ///
    /// # Note for implementors
    ///
    /// The price-path methods (`garch`, `heston`, `custom`, `telegraph`)
    /// and their `*_with_vol` siblings are BOTH backed by the same built-in
    /// kernels ([`garch_walk`], [`heston_walk`], [`custom_walk`],
    /// [`telegraph_walk`]) but are independent override points: overriding
    /// one never changes the other's default. Consumers that need the vol
    /// path (the walk generators) call `generate_with_vol`, so a walker
    /// overriding a price-path method MUST override the matching
    /// `*_with_vol` method too — typically by wrapping its own dynamics, or
    /// by composing the public kernel — otherwise the generators will keep
    /// using the built-in dynamics.
    ///
    /// # Errors
    ///
    /// Propagates the error of the dispatched walk method.
    fn generate_with_vol(&self, params: &WalkParams<X, Y>) -> Result<WalkPath, SimulationError> {
        match &params.walk_type {
            WalkType::Garch { .. } => self.garch_with_vol(params),
            WalkType::Heston { .. } => self.heston_with_vol(params),
            WalkType::Custom { .. } => self.custom_with_vol(params),
            WalkType::Telegraph { .. } => self.telegraph_with_vol(params),
            _ => Ok(WalkPath {
                prices: self.generate(params)?,
                vols: None,
            }),
        }
    }

    /// Generates a Brownian motion (standard random walk) process.
    ///
    /// Brownian motion is a continuous-time stochastic process where changes
    /// are normally distributed with a drift term and volatility.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters including initial value, time step, drift, and volatility.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated Brownian motion path, or an error if parameters are invalid.
    ///
    /// # Errors
    ///
    /// Returns `SimulationError::InvalidWalkType` when
    /// `params.walk_type` is not a `WalkType::Brownian` variant, and
    /// propagates `SimulationError::PositiveError` from
    /// `params.ystep_as_positive()?` when the initial `y` value
    /// violates the `Positive` invariant.
    ///
    /// Generated samples are clamped with
    /// `Positive::new_decimal(x.max(Decimal::ZERO))
    /// .unwrap_or(Positive::ZERO)`, so negative realisations do not
    /// surface an error - they are replaced by `Positive::ZERO`.
    fn brownian(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        with_walk_rng!(params, brownian_path)
    }

    /// Generates a Geometric Brownian motion process.
    ///
    /// Geometric Brownian motion is a continuous-time stochastic process where the logarithm of the
    /// randomly varying quantity follows Brownian motion. It's commonly used to model stock prices
    /// in the Black-Scholes options pricing model.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters including initial value, time step, drift, and volatility.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated Geometric Brownian motion path, or an error if parameters are invalid.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::InvalidWalkType`] when
    /// `params.walk_type` is not a [`WalkType::GeometricBrownian`]
    /// variant, and [`SimulationError::PositiveError`] when a
    /// generated sample underflows below zero.
    fn geometric_brownian(
        &self,
        params: &WalkParams<X, Y>,
    ) -> Result<Vec<Positive>, SimulationError> {
        with_walk_rng!(params, geometric_brownian_path)
    }

    /// Generates a Log Returns process, potentially with autocorrelation.
    ///
    /// This process models returns (percentage changes) directly, rather than absolute values,
    /// and can include autocorrelation to capture the tendency of returns to be influenced
    /// by previous returns.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters including initial value, time step, expected return,
    ///   volatility, and optional autocorrelation coefficient.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated Log Returns path, or an error if parameters are invalid.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::InvalidWalkType`] when
    /// `params.walk_type` is not a [`WalkType::LogReturns`] variant,
    /// [`SimulationError::InvalidAutocorrelation`] when the
    /// autocorrelation coefficient is outside `[-1, 1]`, and
    /// [`SimulationError::PositiveError`] when the exponentiated
    /// sample underflows below zero.
    fn log_returns(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        with_walk_rng!(params, log_returns_path)
    }

    /// Generates a Mean Reverting (Ornstein-Uhlenbeck) process.
    ///
    /// The Ornstein-Uhlenbeck process models a value that tends to drift toward a long-term mean,
    /// with the strength of the reversion proportional to the distance from the mean.
    /// It's commonly used for interest rates, volatility, and other mean-reverting financial variables.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters including initial value, mean level, reversion speed,
    ///   volatility, and time step.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated Mean Reverting path, or an error if parameters are invalid.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::InvalidWalkType`] when
    /// `params.walk_type` is not a [`WalkType::MeanReverting`]
    /// variant, and [`SimulationError::PositiveError`] when an
    /// intermediate sample breaches the `Positive` invariant.
    fn mean_reverting(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        with_walk_rng!(params, mean_reverting_path)
    }

    /// Generates a Jump Diffusion process.
    ///
    /// Jump Diffusion combines continuous Brownian motion with discrete jumps that occur
    /// according to a Poisson process. This model is useful for capturing sudden market
    /// movements like crashes or spikes that standard Brownian motion cannot adequately model.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters including initial value, drift, volatility, jump intensity,
    ///   jump mean size, and jump volatility.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated Jump Diffusion path, or an error if parameters are invalid.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::InvalidWalkType`] when
    /// `params.walk_type` is not a [`WalkType::JumpDiffusion`]
    /// variant, [`SimulationError::InvalidParameters`] when the
    /// per-step Poisson rate `intensity * dt` exceeds `1_000_000` or
    /// cannot be accepted by the sampler, [`SimulationError::WalkError`]
    /// when a positive price underflows the `Decimal` representation,
    /// and [`SimulationError::PositiveError`] or
    /// [`SimulationError::Decimal`] on arithmetic overflow or invariant
    /// violation.
    fn jump_diffusion(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        with_walk_rng!(params, jump_diffusion_path)
    }

    /// Generates a GARCH (Generalized Autoregressive Conditional Heteroskedasticity) process.
    ///
    /// GARCH models time-varying volatility clustering, where periods of high volatility
    /// tend to be followed by high volatility, and low volatility by low volatility.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters for the GARCH process.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated GARCH path, or an error if parameters are invalid.
    ///
    /// # Note
    ///
    /// This implementation is currently a placeholder and returns an empty vector.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::InvalidWalkType`] when
    /// `params.walk_type` is not a [`WalkType::Garch`] variant,
    /// [`SimulationError::GarchStationarity`] when `alpha + beta ≥ 1`
    /// (the recurrence is non-stationary), and
    /// [`SimulationError::PositiveError`] when an intermediate
    /// variance breaches the `Positive` invariant.
    fn garch(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        // Standalone: this method never routes through `garch_with_vol`, so
        // overriding either method cannot change the other's default.
        Ok(garch_walk(params)?.prices)
    }

    /// GARCH(1,1) walk that also exposes the simulated conditional-volatility
    /// path.
    ///
    /// The annualized variance follows
    /// `var_{t+1} = (1 - α - β)·σ² + α·var_t·Z_t² + β·var_t`, where `σ` is the
    /// `volatility` parameter: the first step has variance `σ²`, and `σ²` is
    /// also the expected variance of every later step, for any `dt`.
    ///
    /// Same dynamics as [`WalkTypeAble::garch`]; `vols[i]` is the ANNUALIZED
    /// conditional volatility `sqrt(var_t)` that generated `prices[i]`
    /// (`vols[0]` is the initial `volatility` parameter).
    ///
    /// # Errors
    ///
    /// Same as [`WalkTypeAble::garch`].
    fn garch_with_vol(&self, params: &WalkParams<X, Y>) -> Result<WalkPath, SimulationError> {
        garch_walk(params)
    }

    /// Generates a Heston stochastic volatility model.
    ///
    /// The Heston model extends Geometric Brownian Motion by allowing the volatility
    /// itself to be a stochastic process, following a mean-reverting square-root process.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters for the Heston process.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated Heston model path, or an error if parameters are invalid.
    ///
    /// # Note
    ///
    /// This implementation is currently a placeholder and returns an empty vector.
    /// Generates a Heston stochastic volatility model.
    ///
    /// The Heston model extends Geometric Brownian Motion by allowing the volatility
    /// itself to be a stochastic process, following a mean-reverting square-root process.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters for the Heston process, including:
    ///   - `dt`: Time step
    ///   - `drift`: Drift coefficient for the price process
    ///   - `v0`: Initial variance
    ///   - `kappa`: Mean reversion speed for variance
    ///   - `theta`: Long-term variance mean level
    ///   - `xi`: Volatility of variance
    ///   - `rho`: Correlation between price and variance Brownian motions
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated Heston model path, or an error if parameters are invalid.
    ///
    /// # Notes
    ///
    /// The Heston model is described by the following SDEs:
    /// dS_t = μS_t dt + √v_t S_t dW^1_t
    /// dv_t = κ(θ - v_t) dt + ξ√v_t dW^2_t
    /// with dW^1_t dW^2_t = ρ dt
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::InvalidWalkType`] when
    /// `params.walk_type` is not a [`WalkType::Heston`] variant,
    /// [`SimulationError::InvalidCorrelation`] when `rho` is outside
    /// `[-1, 1]`, and [`SimulationError::PositiveError`] when an
    /// intermediate price or variance breaches the `Positive`
    /// invariant.
    fn heston(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        // Standalone: this method never routes through `heston_with_vol`, so
        // overriding either method cannot change the other's default.
        Ok(heston_walk(params)?.prices)
    }

    /// Heston walk that also exposes the simulated volatility path.
    ///
    /// Same dynamics as [`WalkTypeAble::heston`]; `vols[i]` is the ANNUALIZED
    /// instantaneous volatility `sqrt(v_t)` prevailing after the step that
    /// produced `prices[i]` (`vols[0]` is the initial `volatility`
    /// parameter).
    ///
    /// # Errors
    ///
    /// Same as [`WalkTypeAble::heston`].
    fn heston_with_vol(&self, params: &WalkParams<X, Y>) -> Result<WalkPath, SimulationError> {
        heston_walk(params)
    }

    /// Generates a custom stochastic process with mean-reverting volatility.
    ///
    /// This implements a process where the underlying value follows Brownian motion,
    /// but with volatility that follows an Ornstein-Uhlenbeck (mean-reverting) process.
    /// This allows for modeling more complex dynamics than standard models.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters including drift, initial volatility, volatility of volatility (vov),
    ///   volatility mean reversion speed, volatility mean level, and time step.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated custom process path, or an error if parameters are invalid.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::InvalidWalkType`] when
    /// `params.walk_type` is not a [`WalkType::Custom`] variant,
    /// [`SimulationError::InsufficientHistoricalData`] when the
    /// provided calibration sample is too small for the requested
    /// process order, and [`SimulationError::PositiveError`] when a
    /// generated sample violates the `Positive` invariant.
    fn custom(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        // Standalone: this method never routes through `custom_with_vol`, so
        // overriding either method cannot change the other's default.
        Ok(custom_walk(params)?.prices)
    }

    /// Custom (mean-reverting volatility) walk that also exposes the
    /// Ornstein-Uhlenbeck volatility path that drove the prices.
    ///
    /// Same dynamics as [`WalkTypeAble::custom`]; `vols[i]` is the ANNUALIZED
    /// OU volatility used to generate `prices[i]` (`vols[0]` is the initial
    /// `volatility` parameter).
    ///
    /// # Errors
    ///
    /// Same as [`WalkTypeAble::custom`].
    fn custom_with_vol(&self, params: &WalkParams<X, Y>) -> Result<WalkPath, SimulationError> {
        custom_walk(params)
    }

    /// Generates a Telegraph process (two-state regime switching model).
    ///
    /// The Telegraph process alternates between two states (+1 and -1) with specified transition rates,
    /// affecting the volatility of the price path. This model captures regime-switching behavior
    /// in financial markets where volatility can suddenly change between high and low regimes.
    ///
    /// # Parameters
    ///
    /// * `params` - Walk parameters including initial value, drift, base volatility, transition rates,
    ///   and optional volatility multipliers for each state.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<Positive>, SimulationError>` - A vector of positive values representing
    ///   the generated Telegraph process path, or an error if parameters are invalid.
    ///
    /// # Errors
    ///
    /// Returns [`SimulationError::InvalidWalkType`] when
    /// `params.walk_type` is not a [`WalkType::Telegraph`] variant,
    /// and [`SimulationError::PositiveError`] when an intermediate
    /// sample breaches the `Positive` invariant.
    fn telegraph(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        // Standalone: this method never routes through `telegraph_with_vol`, so
        // overriding either method cannot change the other's default.
        Ok(telegraph_walk(params)?.prices)
    }

    /// Telegraph (two-state regime switching) walk that also exposes the
    /// regime-dependent volatility path.
    ///
    /// Same dynamics as [`WalkTypeAble::telegraph`]; `vols[i]` is the
    /// ANNUALIZED regime volatility (base volatility times the active
    /// regime's multiplier) used to generate `prices[i]` (`vols[0]` is the
    /// base `volatility` parameter).
    ///
    /// # Errors
    ///
    /// Same as [`WalkTypeAble::telegraph`].
    fn telegraph_with_vol(&self, params: &WalkParams<X, Y>) -> Result<WalkPath, SimulationError> {
        telegraph_walk(params)
    }

    /// Generates a historical walk based on the given parameters.
    ///
    /// This function processes the historical walk by extracting a specified number of elements
    /// from the provided price data (`prices`) based on the `size` defined in `params`.
    ///
    /// # Parameters
    ///
    /// * `self`: Reference to the instance of the object.
    /// * `params`: A reference to `WalkParams<X, Y>` containing the configuration details for the walk.
    ///   - Expected to have a `walk_type` of `WalkType::Historical` with associated timeframe and price data.
    ///   - `params.size` determines the number of historical prices to include in the result.
    ///
    /// # Returns
    ///
    /// * `Ok(Vec<Positive>)`: A vector containing the first `params.size` elements from the given price data (`prices`),
    ///   if there are at least `params.size` elements available.
    /// * `Err(Box<dyn Error>)`: If the `walk_type` is not `WalkType::Historical` or if the provided price data
    ///   does not contain enough elements to fulfill the requested size (`params.size`).
    ///
    /// # Errors
    ///
    /// * Returns an error if:
    ///     - The `walk_type` in `params` is not `WalkType::Historical`.
    ///     - The `prices` do not contain at least `params.size` elements.
    ///
    fn historical(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
        match &params.walk_type {
            WalkType::Historical {
                timeframe: _timeframe,
                prices,
                symbol: _symbol,
            } => match prices.get(0..params.size) {
                Some(window) => Ok(window.to_vec()),
                None => Err(SimulationError::InsufficientHistoricalData {
                    required: params.size,
                    found: prices.len(),
                }),
            },
            _ => Err(SimulationError::InvalidWalkType {
                expected: "Historical",
            }),
        }
    }
}

impl<X, Y> Debug for Box<dyn WalkTypeAble<X, Y>> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WalkTypeAble")
    }
}

impl<X, Y> Clone for Box<dyn WalkTypeAble<X, Y>>
where
    X: Copy + TryInto<Positive> + AddAssign + Display,
    Y: TryInto<Positive> + Display + Clone,
{
    fn clone(&self) -> Self {
        // Delegate to the object-safe `clone_box` hook on `WalkTypeAbleClone`.
        // The blanket impl for `T: WalkTypeAble<X, Y> + Clone + 'static`
        // forwards to `Clone::clone` on the concrete walker.
        self.clone_box()
    }
}

#[cfg(test)]
mod tests_walk_type_able {
    use super::*;
    use optionstratlib_core::model::ExpirationDate;

    use crate::simulation::model::WalkType;
    use crate::simulation::params::WalkParams;
    use crate::simulation::steps::Step;
    use crate::simulation::traits::WalkTypeAble;
    use optionstratlib_core::pos_or_panic;
    use optionstratlib_core::utils::TimeFrame;
    use rust_decimal::Decimal;
    use std::fmt::Display;
    use std::ops::AddAssign;

    /// Seed of the simulated walks, so every run draws the same stream.
    const SEED: u64 = 685;

    #[derive(Debug, Clone)]
    struct TestWalker {}

    impl<X, Y> WalkTypeAble<X, Y> for TestWalker
    where
        X: Copy + TryInto<Positive> + AddAssign + Display,
        Y: Copy + TryInto<Positive> + Display,
    {
    }

    fn create_test_params<X, Y>(
        size: usize,
        x_value: X,
        y_value: Y,
        walk_type: WalkType,
    ) -> WalkParams<X, Y>
    where
        X: Copy + TryInto<Positive> + AddAssign + Display,
        Y: Copy + TryInto<Positive> + Display,
    {
        let init_step = Step::new(
            x_value,
            TimeFrame::Day,
            ExpirationDate::Days(pos_or_panic!(30.0)),
            y_value,
        );

        WalkParams {
            size,
            init_step,
            walk_type,
            walker: Box::new(TestWalker {}),
            seed: Some(SEED),
        }
    }

    #[test]
    fn test_brownian_walk() -> Result<(), SimulationError> {
        let params = create_test_params(
            5,
            10.0,
            100.0,
            WalkType::Brownian {
                dt: Positive::ONE,
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
            },
        );

        let walker = TestWalker {};
        let result = walker.brownian(&params)?;

        assert_eq!(result.len(), 5);
        Ok(())
    }

    #[test]
    fn test_geometric_brownian_walk() -> Result<(), SimulationError> {
        let params = create_test_params(
            5,
            10.0,
            100.0,
            WalkType::GeometricBrownian {
                dt: Positive::ONE,
                drift: Decimal::new(5, 2), // 0.05
                volatility: pos_or_panic!(0.2),
            },
        );

        let walker = TestWalker {};
        let result = walker.geometric_brownian(&params)?;

        assert_eq!(result.len(), 5);
        Ok(())
    }

    #[test]
    fn test_gbm_sample_mean_and_log_moments_match_theory() -> Result<(), SimulationError> {
        use rayon::prelude::*;

        // 20_000 paths with σ = 0.25, T = 1.0 (20 steps of dt = 0.05):
        // SE(S_T / S_0) ≈ 0.254 / sqrt(20_000) ≈ 0.0018, so 5 SE ≈ 0.009,
        // whereas omitting `-0.5 * σ² * dt` biases E[S_1] by +0.0317 (> 17 SE).
        const PATHS: usize = 20_000;
        const STEPS: usize = 20;
        let dt = Positive::new_decimal(dec!(0.05))?;
        let sigma = Positive::new_decimal(dec!(0.25))?;
        let s0 = 100.0_f64;
        let t = 1.0_f64;
        let sigma_f = 0.25_f64;

        for (case_idx, drift_dec) in [Decimal::ZERO, dec!(0.08)].into_iter().enumerate() {
            let mu = decimal_to_f64(drift_dec)?;
            let walk_type = WalkType::GeometricBrownian {
                dt,
                drift: drift_dec,
                volatility: sigma,
            };
            let terminals: Vec<f64> = (0..PATHS)
                .into_par_iter()
                .map(|i| {
                    let seed = 10_130_000_u64 + (case_idx as u64) * 1_000_000 + i as u64;
                    let mut params = create_test_params(STEPS + 1, 1.0, s0, walk_type.clone());
                    params.seed = Some(seed);
                    let path = TestWalker {}.geometric_brownian(&params)?;
                    let last = path.last().copied().ok_or_else(|| {
                        SimulationError::walk_error("empty geometric brownian path")
                    })?;
                    Ok::<f64, SimulationError>(decimal_to_f64(last.to_dec())?)
                })
                .collect::<Result<Vec<_>, _>>()?;

            let n = terminals.len() as f64;
            let mean_s = terminals.iter().sum::<f64>() / n;
            let var_s = terminals.iter().map(|&s| (s - mean_s).powi(2)).sum::<f64>() / (n - 1.0);
            let se_s = (var_s / n).sqrt();
            let expected_s = s0 * (mu * t).exp();
            assert!(
                (mean_s - expected_s).abs() <= 5.0 * se_s,
                "drift={drift_dec}: sample mean {mean_s} differs from S0*exp(mu*T)={expected_s} by more than 5 SE ({se_s})"
            );

            let log_rets: Vec<f64> = terminals.iter().map(|&s| (s / s0).ln()).collect();
            let mean_lr = log_rets.iter().sum::<f64>() / n;
            let var_lr = log_rets.iter().map(|&r| (r - mean_lr).powi(2)).sum::<f64>() / (n - 1.0);
            let se_lr = (var_lr / n).sqrt();
            let expected_lr = (mu - 0.5 * sigma_f * sigma_f) * t;
            assert!(
                (mean_lr - expected_lr).abs() <= 5.0 * se_lr,
                "drift={drift_dec}: log-return mean {mean_lr} differs from {expected_lr} by more than 5 SE ({se_lr})"
            );

            let expected_var_lr = sigma_f * sigma_f * t;
            let se_var_lr = expected_var_lr * (2.0 / (n - 1.0)).sqrt();
            assert!(
                (var_lr - expected_var_lr).abs() <= 5.0 * se_var_lr,
                "drift={drift_dec}: log-return variance {var_lr} differs from {expected_var_lr} by more than 5 SE ({se_var_lr})"
            );
        }
        Ok(())
    }

    #[test]
    fn test_gbm_monte_carlo_european_call_matches_black_scholes() -> Result<(), SimulationError> {
        use optionstratlib_core::model::Options;
        use optionstratlib_core::model::types::{OptionStyle, OptionType, Side};
        use optionstratlib_pricing::pricing::black_scholes_model::black_scholes;
        use rayon::prelude::*;

        const PATHS: usize = 20_000;
        const STEPS: usize = 20;
        let dt = Positive::new_decimal(dec!(0.05))?;
        let r = dec!(0.05);
        let sigma = Positive::new_decimal(dec!(0.20))?;
        let s0 = 100.0_f64;
        let strike = 100.0_f64;
        let discount = (-0.05_f64).exp();

        let walk_type = WalkType::GeometricBrownian {
            dt,
            drift: r,
            volatility: sigma,
        };
        let payoffs: Vec<f64> = (0..PATHS)
            .into_par_iter()
            .map(|i| {
                let mut params = create_test_params(STEPS + 1, 1.0, s0, walk_type.clone());
                params.seed = Some(10_135_000_u64 + i as u64);
                let path = TestWalker {}.geometric_brownian(&params)?;
                let st = decimal_to_f64(
                    path.last()
                        .copied()
                        .ok_or_else(|| SimulationError::walk_error("empty gbm path"))?
                        .to_dec(),
                )?;
                Ok::<f64, SimulationError>((st - strike).max(0.0) * discount)
            })
            .collect::<Result<Vec<_>, _>>()?;

        let n = payoffs.len() as f64;
        let mc_price = payoffs.iter().sum::<f64>() / n;
        let var_p = payoffs.iter().map(|&p| (p - mc_price).powi(2)).sum::<f64>() / (n - 1.0);
        let se = (var_p / n).sqrt();

        let option = Options::new(
            OptionType::European,
            Side::Long,
            "TEST".to_string(),
            Positive::HUNDRED,
            ExpirationDate::Days(Positive::new_decimal(dec!(365))?),
            sigma,
            Positive::ONE,
            Positive::HUNDRED,
            r,
            OptionStyle::Call,
            Positive::ZERO,
            None,
        );
        let bs_price =
            decimal_to_f64(black_scholes(&option).map_err(|e| {
                SimulationError::walk_error(&format!("black_scholes failed: {e}"))
            })?)?;
        assert!(
            (mc_price - bs_price).abs() <= 5.0 * se,
            "GBM MC call {mc_price} differs from Black-Scholes {bs_price} by more than 5 SE ({se})"
        );
        Ok(())
    }

    #[test]
    fn test_gbm_scale_invariance_and_draw_count() -> Result<(), SimulationError> {
        let walk_type = WalkType::GeometricBrownian {
            dt: Positive::new_decimal(dec!(0.004))?,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
        };
        let mut p1 = create_test_params(16, 1.0, 100.0, walk_type.clone());
        p1.seed = Some(1013);
        let mut p2 = create_test_params(16, 1.0, 350.0, walk_type.clone());
        p2.seed = Some(1013);

        let path1 = TestWalker {}.geometric_brownian(&p1)?;
        let path2 = TestWalker {}.geometric_brownian(&p2)?;
        let scale = dec!(3.5);
        for (a, b) in path1.iter().zip(&path2) {
            let expected = a.to_dec() * scale;
            assert!(
                (b.to_dec() - expected).abs() <= dec!(0.000000000001) * expected,
                "scale invariance broken: {} vs {}",
                b.to_dec(),
                expected
            );
        }

        // Verify exact draw count and order: `size - 1` standard normal draws.
        let mut rng_kernel = deterministic_rng(1013);
        let mut rng_ref = deterministic_rng(1013);
        let _ = geometric_brownian_path(&p1, &mut rng_kernel)?;
        for _ in 1..p1.size {
            let _ = decimal_normal_sample_with(&mut rng_ref);
        }
        assert_eq!(
            decimal_normal_sample_with(&mut rng_kernel),
            decimal_normal_sample_with(&mut rng_ref)
        );
        Ok(())
    }

    #[test]
    fn test_log_returns_walk() -> Result<(), SimulationError> {
        let params = create_test_params(
            5,
            10.0,
            100.0,
            WalkType::LogReturns {
                dt: Positive::ONE,
                expected_return: Decimal::new(5, 2), // 0.05
                volatility: pos_or_panic!(0.2),
                autocorrelation: None,
            },
        );

        let walker = TestWalker {};
        let result = walker.log_returns(&params)?;

        assert_eq!(result.len(), 5);
        Ok(())
    }

    #[test]
    fn test_mean_reverting_walk() -> Result<(), SimulationError> {
        let mean_value = pos_or_panic!(150.0);
        let params = create_test_params(
            5,
            10.0,
            100.0,
            WalkType::MeanReverting {
                dt: Positive::ONE,
                volatility: pos_or_panic!(0.2),
                speed: pos_or_panic!(0.1),
                mean: mean_value,
            },
        );

        let walker = TestWalker {};
        let result = walker.mean_reverting(&params)?;

        assert_eq!(result.len(), 5);
        assert_eq!(result[0], Positive::HUNDRED);
        Ok(())
    }

    #[test]
    fn test_jump_diffusion_walk() -> Result<(), SimulationError> {
        let params = create_test_params(
            6,
            10.0,
            100.0,
            WalkType::JumpDiffusion {
                dt: Positive::ONE,
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
                intensity: pos_or_panic!(0.1),
                jump_mean: Decimal::ZERO,
                jump_volatility: Positive::ONE,
            },
        );

        let walker = TestWalker {};
        let result = walker.jump_diffusion(&params)?;

        assert_eq!(result.len(), 6);
        Ok(())
    }

    /// Recovers the per-step Poisson jump counts of a seeded jump-diffusion
    /// path with zero diffusion and deterministic log-jump size `jump_mean`.
    ///
    /// Each step has log-return `-λ * k̄ * dt + N_t * jump_mean`, where
    /// `k̄ = exp(jump_mean) - 1`, so `N_t` is recovered uniquely from the
    /// ratio `S_{t+1} / S_t`.
    fn jump_counts_per_step(
        steps: usize,
        intensity: Positive,
        dt: Positive,
    ) -> Result<Vec<u64>, SimulationError> {
        let jump_mean = dec!(0.01);
        let params = create_test_params(
            steps + 1,
            1.0,
            100.0,
            WalkType::JumpDiffusion {
                dt,
                drift: Decimal::ZERO,
                volatility: Positive::ZERO,
                intensity,
                jump_mean,
                jump_volatility: Positive::ZERO,
            },
        );
        let path = TestWalker {}.jump_diffusion(&params)?;
        assert_eq!(path.len(), steps + 1);
        let lambda_f = decimal_to_f64(intensity.to_dec())?;
        let dt_f = decimal_to_f64(dt.to_dec())?;
        let jm_f = 0.01_f64;
        let k_bar = jm_f.exp() - 1.0;
        let comp_dt = lambda_f * k_bar * dt_f;

        let mut counts = Vec::with_capacity(steps);
        for pair in path.windows(2) {
            let s0 = decimal_to_f64(pair[0].to_dec())?;
            let s1 = decimal_to_f64(pair[1].to_dec())?;
            let log_ret = (s1 / s0).ln();
            let raw_n = (log_ret + comp_dt) / jm_f;
            let rounded = raw_n.round();
            assert!(
                (raw_n - rounded).abs() < 1e-6 && rounded >= 0.0,
                "step log-return {log_ret} did not match an integer jump count (raw={raw_n})"
            );
            counts.push(rounded as u64);
        }
        Ok(counts)
    }

    /// Asserts that per-step jump counts match a `Poisson(rate)` mean and
    /// variance within five standard errors.
    fn assert_poisson_moments(counts: &[u64], rate: f64) {
        let n = counts.len() as f64;
        let mean = counts.iter().map(|&c| c as f64).sum::<f64>() / n;
        let var = counts
            .iter()
            .map(|&c| (c as f64 - mean).powi(2))
            .sum::<f64>()
            / (n - 1.0);
        // For X ~ Poisson(λ): E[X] = λ, Var(X) = λ, and Var(S²) = (λ + 2λ²) / n.
        let se_mean = (rate / n).sqrt();
        assert!(
            (mean - rate).abs() <= 5.0 * se_mean,
            "Poisson mean {mean} differs from λ·dt={rate} by more than 5 SE ({se_mean})"
        );
        let se_var = ((rate + 2.0 * rate * rate) / n).sqrt();
        assert!(
            (var - rate).abs() <= 5.0 * se_var,
            "Poisson variance {var} differs from λ·dt={rate} by more than 5 SE ({se_var})"
        );
    }

    #[test]
    fn test_jump_diffusion_daily_jump_frequency_matches_lambda_dt() -> Result<(), SimulationError> {
        // One jump a year on daily steps: `λ·dt = 1 * 0.004 = 0.004`.
        const STEPS: usize = 200_000;
        let counts = jump_counts_per_step(STEPS, Positive::ONE, pos_or_panic!(0.004))?;
        assert_poisson_moments(&counts, 0.004);
        Ok(())
    }

    #[test]
    fn test_jump_diffusion_frequent_jump_frequency_matches_lambda_dt() -> Result<(), SimulationError>
    {
        // `λ·dt = 25 * 0.004 = 0.1`.
        const STEPS: usize = 50_000;
        let counts = jump_counts_per_step(STEPS, pos_or_panic!(25.0), pos_or_panic!(0.004))?;
        assert_poisson_moments(&counts, 0.1);
        Ok(())
    }

    #[test]
    fn test_jump_diffusion_poisson_count_when_lambda_dt_at_least_one() -> Result<(), SimulationError>
    {
        // `λ·dt = 375 * 0.004 = 1.5 >= 1`: a Poisson count produces both
        // zero-jump steps (`P(0) = e^-1.5 ≈ 22.3%`) and multi-jump steps
        // (`P(>= 2) ≈ 44.2%`), unlike a Bernoulli trial.
        const STEPS: usize = 20_000;
        let counts = jump_counts_per_step(STEPS, pos_or_panic!(375.0), pos_or_panic!(0.004))?;
        assert_poisson_moments(&counts, 1.5);
        assert!(
            counts.contains(&0),
            "Poisson(1.5) must produce 0-jump steps"
        );
        assert!(
            counts.iter().any(|&c| c >= 2),
            "Poisson(1.5) must produce multi-jump steps"
        );
        Ok(())
    }

    #[test]
    fn test_jump_diffusion_zero_intensity_never_jumps() -> Result<(), SimulationError> {
        const STEPS: usize = 1_000;
        let counts = jump_counts_per_step(STEPS, Positive::ZERO, pos_or_panic!(0.004))?;
        assert!(counts.iter().all(|&c| c == 0));
        Ok(())
    }

    #[test]
    fn test_jump_diffusion_sample_mean_matches_expected_return_zero_and_nonzero_drift()
    -> Result<(), SimulationError> {
        use rayon::prelude::*;

        const PATHS: usize = 20_000;
        const STEPS: usize = 20;
        let dt = Positive::new_decimal(dec!(0.05))?;
        let s0 = 100.0_f64;
        let t = 1.0_f64;

        for (case_idx, drift_dec) in [Decimal::ZERO, dec!(0.06)].into_iter().enumerate() {
            let mu = decimal_to_f64(drift_dec)?;
            let walk_type = WalkType::JumpDiffusion {
                dt,
                drift: drift_dec,
                volatility: Positive::new_decimal(dec!(0.20))?,
                intensity: Positive::new_decimal(dec!(2.0))?,
                jump_mean: dec!(-0.05),
                jump_volatility: Positive::new_decimal(dec!(0.10))?,
            };
            let terminals: Vec<f64> = (0..PATHS)
                .into_par_iter()
                .map(|i| {
                    let seed = 10_120_000_u64 + (case_idx as u64) * 1_000_000 + i as u64;
                    let mut params = create_test_params(STEPS + 1, 1.0, s0, walk_type.clone());
                    params.seed = Some(seed);
                    let path = TestWalker {}.jump_diffusion(&params)?;
                    let last = path
                        .last()
                        .copied()
                        .ok_or_else(|| SimulationError::walk_error("empty jump diffusion path"))?;
                    Ok::<f64, SimulationError>(decimal_to_f64(last.to_dec())?)
                })
                .collect::<Result<Vec<_>, _>>()?;

            let n = terminals.len() as f64;
            let mean_s = terminals.iter().sum::<f64>() / n;
            let var_s = terminals.iter().map(|&s| (s - mean_s).powi(2)).sum::<f64>() / (n - 1.0);
            let se_s = (var_s / n).sqrt();
            let expected_s = s0 * (mu * t).exp();
            assert!(
                (mean_s - expected_s).abs() <= 5.0 * se_s,
                "JumpDiffusion drift={drift_dec}: sample mean {mean_s} differs from S0*exp(mu*T)={expected_s} by more than 5 SE ({se_s})"
            );
        }
        Ok(())
    }

    #[test]
    fn test_jump_diffusion_monte_carlo_european_call_matches_merton_series()
    -> Result<(), SimulationError> {
        use optionstratlib_core::model::Options;
        use optionstratlib_core::model::types::{OptionStyle, OptionType, Side};
        use optionstratlib_pricing::pricing::black_scholes_model::black_scholes;
        use rayon::prelude::*;

        const PATHS: usize = 30_000;
        const STEPS: usize = 20;
        let dt = Positive::new_decimal(dec!(0.05))?;
        let s0 = 100.0_f64;
        let strike = 100.0_f64;
        let r = 0.05_f64;
        let t = 1.0_f64;
        let sigma = 0.15_f64;
        let lambda = 1.5_f64;
        let mu_j = -0.05_f64;
        let sigma_j = 0.12_f64;
        let discount = (-r * t).exp();

        // Merton (1976) exact Poisson-weighted Black-Scholes series.
        let k_bar = (mu_j + 0.5 * sigma_j * sigma_j).exp() - 1.0;
        let lambda_prime = lambda * (1.0 + k_bar);
        let mut merton_price = 0.0_f64;
        let mut factorial = 1.0_f64;
        for n in 0..40_usize {
            if n > 0 {
                factorial *= n as f64;
            }
            let weight = (-lambda_prime * t).exp() * (lambda_prime * t).powi(n as i32) / factorial;
            let r_n = r - lambda * k_bar + (n as f64) * (mu_j + 0.5 * sigma_j * sigma_j) / t;
            let sigma_n = (sigma * sigma + (n as f64) * sigma_j * sigma_j / t).sqrt();
            let opt = Options::new(
                OptionType::European,
                Side::Long,
                "TEST".to_string(),
                Positive::HUNDRED,
                ExpirationDate::Days(Positive::new_decimal(dec!(365))?),
                Positive::new(sigma_n)?,
                Positive::ONE,
                Positive::HUNDRED,
                Decimal::from_f64_retain(r_n)
                    .ok_or_else(|| SimulationError::non_finite("test::merton::r_n", r_n))?,
                OptionStyle::Call,
                Positive::ZERO,
                None,
            );
            let bs_n = decimal_to_f64(black_scholes(&opt).map_err(|e| {
                SimulationError::walk_error(&format!("black_scholes failed: {e}"))
            })?)?;
            merton_price += weight * bs_n;
        }

        let walk_type = WalkType::JumpDiffusion {
            dt,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.15))?,
            intensity: Positive::new_decimal(dec!(1.5))?,
            jump_mean: dec!(-0.05),
            jump_volatility: Positive::new_decimal(dec!(0.12))?,
        };
        let payoffs: Vec<f64> = (0..PATHS)
            .into_par_iter()
            .map(|i| {
                let mut params = create_test_params(STEPS + 1, 1.0, s0, walk_type.clone());
                params.seed = Some(10_125_000_u64 + i as u64);
                let path = TestWalker {}.jump_diffusion(&params)?;
                let st = decimal_to_f64(
                    path.last()
                        .copied()
                        .ok_or_else(|| SimulationError::walk_error("empty jump path"))?
                        .to_dec(),
                )?;
                Ok::<f64, SimulationError>((st - strike).max(0.0) * discount)
            })
            .collect::<Result<Vec<_>, _>>()?;

        let n = payoffs.len() as f64;
        let mc_price = payoffs.iter().sum::<f64>() / n;
        let var_p = payoffs.iter().map(|&p| (p - mc_price).powi(2)).sum::<f64>() / (n - 1.0);
        let se = (var_p / n).sqrt();
        assert!(
            (mc_price - merton_price).abs() <= 5.0 * se,
            "JumpDiffusion MC call {mc_price} differs from Merton series {merton_price} by more than 5 SE ({se})"
        );
        Ok(())
    }

    #[test]
    fn test_jump_diffusion_scale_invariance_and_gbm_reduction() -> Result<(), SimulationError> {
        let walk_type = WalkType::JumpDiffusion {
            dt: Positive::new_decimal(dec!(0.004))?,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
            intensity: Positive::new_decimal(dec!(100.0))?,
            jump_mean: dec!(-0.02),
            jump_volatility: Positive::new_decimal(dec!(0.05))?,
        };
        let mut p1 = create_test_params(16, 1.0, 100.0, walk_type.clone());
        p1.seed = Some(1012);
        let mut p2 = create_test_params(16, 1.0, 350.0, walk_type);
        p2.seed = Some(1012);

        let path1 = TestWalker {}.jump_diffusion(&p1)?;
        let path2 = TestWalker {}.jump_diffusion(&p2)?;
        let scale = dec!(3.5);
        for (a, b) in path1.iter().zip(&path2) {
            let expected = a.to_dec() * scale;
            assert!(
                (b.to_dec() - expected).abs() <= dec!(0.000000000001) * expected,
                "JumpDiffusion scale invariance broken: {} vs {}",
                b.to_dec(),
                expected
            );
        }

        // With intensity = 0, JumpDiffusion reduces exactly to GBM (#1013).
        let jd_zero = WalkType::JumpDiffusion {
            dt: Positive::new_decimal(dec!(0.05))?,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
            intensity: Positive::ZERO,
            jump_mean: dec!(-0.05),
            jump_volatility: Positive::new_decimal(dec!(0.10))?,
        };
        let gbm = WalkType::GeometricBrownian {
            dt: Positive::new_decimal(dec!(0.05))?,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
        };
        let mut p_jd = create_test_params(21, 1.0, 100.0, jd_zero);
        p_jd.seed = Some(1012);
        let mut p_gbm = create_test_params(21, 1.0, 100.0, gbm);
        p_gbm.seed = Some(1012);
        let path_jd = TestWalker {}.jump_diffusion(&p_jd)?;
        let path_gbm = TestWalker {}.geometric_brownian(&p_gbm)?;
        assert_eq!(path_jd, path_gbm);

        // Excessively large Poisson rate returns a typed InvalidParameters error.
        let invalid_rate = create_test_params(
            4,
            1.0,
            100.0,
            WalkType::JumpDiffusion {
                dt: Positive::ONE,
                drift: Decimal::ZERO,
                volatility: Positive::new_decimal(dec!(0.20))?,
                intensity: Positive::new_decimal(dec!(10_000_000))?,
                jump_mean: Decimal::ZERO,
                jump_volatility: Positive::new_decimal(dec!(0.05))?,
            },
        );
        assert!(matches!(
            TestWalker {}.jump_diffusion(&invalid_rate),
            Err(SimulationError::InvalidParameters { .. })
        ));
        Ok(())
    }

    #[test]
    fn test_jump_diffusion_multiplier_underflow_scales_or_errors() -> Result<(), SimulationError> {
        // Regressions from PR #1020 review: with s0 = 1_000_000, size = 2,
        // seed = 0, dt = intensity = 1, zero drift/vols, and jump_mean in
        // {4.24, 4.25, 4.26}, seed 0 draws N = 1 so exp(log_return) sits right
        // above or below Decimal's 1e-28 underflow boundary. The chunked
        // scaling must preserve precision across all three cases instead of
        // truncating to 1e-22 (at 4.24) or collapsing to 0 (at 4.26).
        for (jump_mean_dec, jump_mean_f64) in [
            (dec!(4.24), 4.24_f64),
            (dec!(4.25), 4.25_f64),
            (dec!(4.26), 4.26_f64),
        ] {
            let mut params = create_test_params(
                2,
                1.0,
                1_000_000.0,
                WalkType::JumpDiffusion {
                    dt: Positive::ONE,
                    drift: Decimal::ZERO,
                    volatility: Positive::ZERO,
                    intensity: Positive::ONE,
                    jump_mean: jump_mean_dec,
                    jump_volatility: Positive::ZERO,
                },
            );
            params.seed = Some(0);
            let path = TestWalker {}.jump_diffusion(&params)?;
            assert_eq!(path.len(), 2);
            let actual = decimal_to_f64(path[1].to_dec())?;
            let expected = 1_000_000.0_f64 * (-(jump_mean_f64.exp() - 1.0) + jump_mean_f64).exp();
            assert!(
                actual > 0.0 && ((actual - expected) / expected).abs() < 1e-4,
                "jump_mean={jump_mean_dec}: expected ~{expected:e}, got {actual:e}"
            );
        }

        // When the final positive price itself cannot be represented in Decimal
        // (e.g. s0 = 1 with log_return ≈ -65.55 -> ~3.4e-29 < 1e-28), return a
        // typed error rather than silently emitting Positive::ZERO.
        let mut underflow_params = create_test_params(
            2,
            1.0,
            1.0,
            WalkType::JumpDiffusion {
                dt: Positive::ONE,
                drift: Decimal::ZERO,
                volatility: Positive::ZERO,
                intensity: Positive::ONE,
                jump_mean: dec!(4.26),
                jump_volatility: Positive::ZERO,
            },
        );
        underflow_params.seed = Some(0);
        assert!(matches!(
            TestWalker {}.jump_diffusion(&underflow_params),
            Err(SimulationError::WalkError { .. })
        ));
        Ok(())
    }

    #[test]
    fn test_garch_walk() -> Result<(), SimulationError> {
        let params = create_test_params(
            5,
            10.0,
            100.0,
            WalkType::Garch {
                dt: Positive::ONE,
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
                alpha: pos_or_panic!(0.1),
                beta: pos_or_panic!(0.8),
            },
        );

        let walker = TestWalker {};
        let result = walker.garch(&params)?;

        assert_eq!(result.len(), 5);
        Ok(())
    }

    #[test]
    fn test_heston_walk() -> Result<(), SimulationError> {
        let params = create_test_params(
            5,
            10.0,
            100.0,
            WalkType::Heston {
                dt: Positive::ONE,
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
                kappa: Positive::TWO,
                theta: pos_or_panic!(0.04),
                xi: pos_or_panic!(0.4),
                rho: Decimal::new(-5, 1), // -0.5
            },
        );

        let walker = TestWalker {};
        let result = walker.heston(&params)?;

        assert_eq!(result.len(), 5);
        Ok(())
    }

    #[test]
    fn test_heston_sample_mean_matches_expected_return_zero_and_nonzero_drift()
    -> Result<(), SimulationError> {
        use rayon::prelude::*;

        // Parameters from #1014: v0 = 0.04 (vol = 0.20), kappa = 5, theta = 0.04,
        // xi = 0.5, rho = -0.7, T = 1.0 (100 steps of dt = 0.01), 20_000 paths.
        // SE(S_1 / S_0) ≈ 0.0014 -> 5 SE ≈ 0.007, whereas the old scheme had a
        // ~-6.75% bias (> 45 SE).
        const PATHS: usize = 20_000;
        const STEPS: usize = 100;
        let dt = Positive::new_decimal(dec!(0.01))?;
        let s0 = 100.0_f64;
        let t = 1.0_f64;

        for (case_idx, drift_dec) in [Decimal::ZERO, dec!(0.06)].into_iter().enumerate() {
            let mu = decimal_to_f64(drift_dec)?;
            let walk_type = WalkType::Heston {
                dt,
                drift: drift_dec,
                volatility: Positive::new_decimal(dec!(0.20))?,
                kappa: Positive::new_decimal(dec!(5.0))?,
                theta: Positive::new_decimal(dec!(0.04))?,
                xi: Positive::new_decimal(dec!(0.50))?,
                rho: dec!(-0.7),
            };
            let terminals: Vec<f64> = (0..PATHS)
                .into_par_iter()
                .map(|i| {
                    let seed = 10_140_000_u64 + (case_idx as u64) * 1_000_000 + i as u64;
                    let mut params = create_test_params(STEPS + 1, 1.0, s0, walk_type.clone());
                    params.seed = Some(seed);
                    let path = TestWalker {}.heston(&params)?;
                    let last = path
                        .last()
                        .copied()
                        .ok_or_else(|| SimulationError::walk_error("empty heston path"))?;
                    Ok::<f64, SimulationError>(decimal_to_f64(last.to_dec())?)
                })
                .collect::<Result<Vec<_>, _>>()?;

            let n = terminals.len() as f64;
            let mean_s = terminals.iter().sum::<f64>() / n;
            let var_s = terminals.iter().map(|&s| (s - mean_s).powi(2)).sum::<f64>() / (n - 1.0);
            let se_s = (var_s / n).sqrt();
            let expected_s = s0 * (mu * t).exp();
            assert!(
                (mean_s - expected_s).abs() <= 5.0 * se_s,
                "Heston drift={drift_dec}: sample mean {mean_s} differs from S0*exp(mu*T)={expected_s} by more than 5 SE ({se_s})"
            );
        }
        Ok(())
    }

    #[test]
    fn test_heston_monte_carlo_european_call_matches_semi_analytic() -> Result<(), SimulationError>
    {
        use optionstratlib_core::model::Options;
        use optionstratlib_core::model::types::{OptionStyle, OptionType, Side};
        use optionstratlib_pricing::pricing::black_scholes_model::black_scholes;
        use rayon::prelude::*;

        // Minimal complex arithmetic for Heston (1993) Little-Heston-Trap
        // characteristic function (Albrecher et al., 2007).
        #[derive(Clone, Copy)]
        struct C(f64, f64);
        impl C {
            fn add(self, o: Self) -> Self {
                Self(self.0 + o.0, self.1 + o.1)
            }
            fn sub(self, o: Self) -> Self {
                Self(self.0 - o.0, self.1 - o.1)
            }
            fn mul(self, o: Self) -> Self {
                Self(self.0 * o.0 - self.1 * o.1, self.0 * o.1 + self.1 * o.0)
            }
            fn div(self, o: Self) -> Self {
                let d = o.0 * o.0 + o.1 * o.1;
                Self(
                    (self.0 * o.0 + self.1 * o.1) / d,
                    (self.1 * o.0 - self.0 * o.1) / d,
                )
            }
            fn scale(self, s: f64) -> Self {
                Self(self.0 * s, self.1 * s)
            }
            fn exp(self) -> Self {
                let e = self.0.exp();
                Self(e * self.1.cos(), e * self.1.sin())
            }
            fn ln(self) -> Self {
                Self(self.0.hypot(self.1).ln(), self.1.atan2(self.0))
            }
            fn sqrt(self) -> Self {
                let r = self.0.hypot(self.1);
                if self.0 >= 0.0 {
                    let re = ((r + self.0) * 0.5).sqrt();
                    let im = if re == 0.0 { 0.0 } else { self.1 / (2.0 * re) };
                    Self(re, im)
                } else {
                    let im = ((r - self.0) * 0.5).sqrt().copysign(self.1);
                    let re = if im == 0.0 { 0.0 } else { self.1 / (2.0 * im) };
                    Self(re.abs(), im)
                }
            }
        }

        #[derive(Clone, Copy)]
        struct HestonRef {
            s0: f64,
            k: f64,
            r: f64,
            t: f64,
            v0: f64,
            kappa: f64,
            theta: f64,
            xi: f64,
            rho: f64,
        }

        fn heston_cf(u: C, p: HestonRef) -> C {
            let iu = C(-u.1, u.0);
            let b = C(p.kappa, 0.0).sub(iu.scale(p.rho * p.xi));
            let u_sq = u.mul(u);
            let d = b.mul(b).add(iu.add(u_sq).scale(p.xi * p.xi)).sqrt();
            let b_minus_d = b.sub(d);
            let b_plus_d = b.add(d);
            let g = b_minus_d.div(b_plus_d);
            let exp_neg_dt = d.scale(-p.t).exp();
            let one = C(1.0, 0.0);
            let xi_sq = p.xi * p.xi;
            let c_term = b_minus_d
                .scale(p.t)
                .sub(one.sub(g.mul(exp_neg_dt)).div(one.sub(g)).ln().scale(2.0))
                .scale(p.kappa * p.theta / xi_sq);
            let d_term = b_minus_d
                .div(C(xi_sq, 0.0))
                .mul(one.sub(exp_neg_dt).div(one.sub(g.mul(exp_neg_dt))));
            let drift_phase = iu.scale(p.s0.ln() + p.r * p.t);
            drift_phase.add(c_term).add(d_term.scale(p.v0)).exp()
        }

        fn heston_call_semi_analytic(p: HestonRef) -> f64 {
            // Composite Simpson rule on [1e-6, 120.0] with 2000 subintervals.
            const N: usize = 2000;
            let a = 1e-6_f64;
            let b = 120.0_f64;
            let h = (b - a) / (N as f64);
            let ln_k = p.k.ln();
            let fwd = p.s0 * (p.r * p.t).exp();
            let mut sum1 = 0.0_f64;
            let mut sum2 = 0.0_f64;
            for i in 0..=N {
                let u = a + (i as f64) * h;
                let w = if i == 0 || i == N {
                    1.0
                } else if i % 2 == 1 {
                    4.0
                } else {
                    2.0
                };
                let e_neg_iuk = C(0.0, -u * ln_k).exp();
                let iu = C(0.0, u);
                let phi2 = heston_cf(C(u, 0.0), p);
                let phi1 = heston_cf(C(u, -1.0), p);
                sum2 += w * e_neg_iuk.mul(phi2).div(iu).0;
                sum1 += w * e_neg_iuk.mul(phi1).div(iu.scale(fwd)).0;
            }
            let p1 = 0.5 + (h / 3.0) * sum1 / std::f64::consts::PI;
            let p2 = 0.5 + (h / 3.0) * sum2 / std::f64::consts::PI;
            p.s0 * p1 - p.k * (-p.r * p.t).exp() * p2
        }

        // Self-check: semi-analytic Heston matches Black-Scholes in the xi -> 0 limit.
        let s0 = 100.0_f64;
        let strike = 100.0_f64;
        let r = 0.05_f64;
        let t = 1.0_f64;
        let bs_option = Options::new(
            OptionType::European,
            Side::Long,
            "TEST".to_string(),
            Positive::HUNDRED,
            ExpirationDate::Days(Positive::new_decimal(dec!(365))?),
            Positive::new_decimal(dec!(0.20))?,
            Positive::ONE,
            Positive::HUNDRED,
            dec!(0.05),
            OptionStyle::Call,
            Positive::ZERO,
            None,
        );
        let bs_ref =
            decimal_to_f64(black_scholes(&bs_option).map_err(|e| {
                SimulationError::walk_error(&format!("black_scholes failed: {e}"))
            })?)?;
        let heston_bs_limit = heston_call_semi_analytic(HestonRef {
            s0,
            k: strike,
            r,
            t,
            v0: 0.04,
            kappa: 5.0,
            theta: 0.04,
            xi: 1e-3,
            rho: -0.7,
        });
        assert!(
            (heston_bs_limit - bs_ref).abs() < 1e-3,
            "Heston semi-analytic BS limit {heston_bs_limit} vs BS {bs_ref}"
        );

        let ref_price = heston_call_semi_analytic(HestonRef {
            s0,
            k: strike,
            r,
            t,
            v0: 0.04,
            kappa: 5.0,
            theta: 0.04,
            xi: 0.5,
            rho: -0.7,
        });

        const PATHS: usize = 25_000;
        const STEPS: usize = 100;
        let dt = Positive::new_decimal(dec!(0.01))?;
        let discount = (-r * t).exp();
        let walk_type = WalkType::Heston {
            dt,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
            kappa: Positive::new_decimal(dec!(5.0))?,
            theta: Positive::new_decimal(dec!(0.04))?,
            xi: Positive::new_decimal(dec!(0.50))?,
            rho: dec!(-0.7),
        };
        let payoffs: Vec<f64> = (0..PATHS)
            .into_par_iter()
            .map(|i| {
                let mut params = create_test_params(STEPS + 1, 1.0, s0, walk_type.clone());
                params.seed = Some(10_145_000_u64 + i as u64);
                let path = TestWalker {}.heston(&params)?;
                let st = decimal_to_f64(
                    path.last()
                        .copied()
                        .ok_or_else(|| SimulationError::walk_error("empty heston path"))?
                        .to_dec(),
                )?;
                Ok::<f64, SimulationError>((st - strike).max(0.0) * discount)
            })
            .collect::<Result<Vec<_>, _>>()?;

        let n = payoffs.len() as f64;
        let mc_price = payoffs.iter().sum::<f64>() / n;
        let var_p = payoffs.iter().map(|&p| (p - mc_price).powi(2)).sum::<f64>() / (n - 1.0);
        let se = (var_p / n).sqrt();
        // Tolerance covers 5 Monte Carlo standard errors plus Euler-Maruyama
        // variance discretization bias at dt = 0.01 (0.10 on a ~10.2 call).
        let tolerance = 5.0 * se + 0.10;
        assert!(
            (mc_price - ref_price).abs() <= tolerance,
            "Heston MC call {mc_price} differs from semi-analytic {ref_price} by more than {tolerance} (SE={se})"
        );
        Ok(())
    }

    #[test]
    fn test_heston_scale_invariance_draw_count_and_gbm_reduction() -> Result<(), SimulationError> {
        use rayon::prelude::*;

        let walk_type = WalkType::Heston {
            dt: Positive::new_decimal(dec!(0.004))?,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
            kappa: Positive::new_decimal(dec!(2.0))?,
            theta: Positive::new_decimal(dec!(0.04))?,
            xi: Positive::new_decimal(dec!(0.30))?,
            rho: dec!(-0.7),
        };
        let mut p1 = create_test_params(16, 1.0, 100.0, walk_type.clone());
        p1.seed = Some(1014);
        let mut p2 = create_test_params(16, 1.0, 350.0, walk_type.clone());
        p2.seed = Some(1014);

        let path1 = TestWalker {}.heston_with_vol(&p1)?;
        let path2 = TestWalker {}.heston_with_vol(&p2)?;
        let scale = dec!(3.5);
        for (a, b) in path1.prices.iter().zip(&path2.prices) {
            let expected = a.to_dec() * scale;
            assert!(
                (b.to_dec() - expected).abs() <= dec!(0.000000000001) * expected,
                "Heston scale invariance broken: {} vs {}",
                b.to_dec(),
                expected
            );
        }
        assert_eq!(path1.vols, path2.vols);

        // Exact draw count and order: 2 normal draws per step (`z1`, `z_indep`).
        let mut rng_kernel = deterministic_rng(1014);
        let mut rng_ref = deterministic_rng(1014);
        let _ = heston_path(&p1, &mut rng_kernel)?;
        for _ in 1..p1.size {
            let _ = decimal_normal_sample_with(&mut rng_ref);
            let _ = decimal_normal_sample_with(&mut rng_ref);
        }
        assert_eq!(
            decimal_normal_sample_with(&mut rng_kernel),
            decimal_normal_sample_with(&mut rng_ref)
        );

        // Reduction to GBM when xi = 0 and v0 = theta: terminal distribution
        // matches the GBM walk after #1013.
        const PATHS: usize = 10_000;
        const STEPS: usize = 20;
        let dt = Positive::new_decimal(dec!(0.05))?;
        let heston_gbm = WalkType::Heston {
            dt,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
            kappa: Positive::new_decimal(dec!(3.0))?,
            theta: Positive::new_decimal(dec!(0.04))?,
            xi: Positive::ZERO,
            rho: dec!(-0.7),
        };
        let gbm = WalkType::GeometricBrownian {
            dt,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
        };
        let sample_log_stats =
            |wt: WalkType, base_seed: u64| -> Result<(f64, f64, f64), SimulationError> {
                let logs: Vec<f64> = (0..PATHS)
                    .into_par_iter()
                    .map(|i| {
                        let mut params = create_test_params(STEPS + 1, 1.0, 100.0, wt.clone());
                        params.seed = Some(base_seed + i as u64);
                        let path = TestWalker {}.generate(&params)?;
                        let st = decimal_to_f64(
                            path.last()
                                .copied()
                                .ok_or_else(|| SimulationError::walk_error("empty path"))?
                                .to_dec(),
                        )?;
                        Ok::<f64, SimulationError>((st / 100.0).ln())
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let n = logs.len() as f64;
                let mean = logs.iter().sum::<f64>() / n;
                let var = logs.iter().map(|&x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0);
                let se = (var / n).sqrt();
                Ok((mean, var, se))
            };
        let (h_mean, h_var, h_se) = sample_log_stats(heston_gbm, 10_148_000)?;
        let (g_mean, g_var, g_se) = sample_log_stats(gbm, 10_160_000)?;
        let se_diff = (h_se * h_se + g_se * g_se).sqrt();
        assert!(
            (h_mean - g_mean).abs() <= 5.0 * se_diff,
            "Heston (xi=0) log-return mean {h_mean} differs from GBM {g_mean} (5 SE = {})",
            5.0 * se_diff
        );
        let se_var_diff =
            (h_var * h_var + g_var * g_var).sqrt() * (2.0 / ((PATHS - 1) as f64)).sqrt();
        assert!(
            (h_var - g_var).abs() <= 5.0 * se_var_diff,
            "Heston (xi=0) log-return var {h_var} differs from GBM {g_var} (5 SE = {})",
            5.0 * se_var_diff
        );
        Ok(())
    }

    /// `volatility` is both the starting and the long-run level, so the
    /// expected conditional variance is `volatility²` at every step (#1025).
    #[test]
    fn test_garch_mean_variance_stays_at_the_configured_level() -> Result<(), SimulationError> {
        use rayon::prelude::*;

        // With alpha = 0.1 and beta = 0.8 the variance has a standard deviation
        // of 0.34 σ², so 5 SE of 4_000 paths is 2.7% of σ². Feeding back the
        // shock of one step in place of the annualized one halves the variance.
        const PATHS: usize = 4_000;
        const STEPS: usize = 60;
        let sigma = 0.25_f64;
        let walk_type = WalkType::Garch {
            dt: Positive::new_decimal(dec!(0.004))?,
            drift: Decimal::ZERO,
            volatility: Positive::new_decimal(dec!(0.25))?,
            alpha: Positive::new_decimal(dec!(0.10))?,
            beta: Positive::new_decimal(dec!(0.80))?,
        };
        let samples: Vec<(f64, f64)> = (0..PATHS)
            .into_par_iter()
            .map(|i| {
                let mut params = create_test_params(STEPS + 1, 1.0, 100.0, walk_type.clone());
                params.seed = Some(10_250_000 + i as u64);
                let path = garch_walk(&params)?;
                let missing = || SimulationError::walk_error("short garch path");
                let vols = path.vols.ok_or_else(missing)?;
                let first = decimal_to_f64(vols.get(1).ok_or_else(missing)?.to_dec())?;
                let last = decimal_to_f64(vols.last().ok_or_else(missing)?.to_dec())?;
                Ok((first / sigma, (last / sigma).powi(2)))
            })
            .collect::<Result<_, SimulationError>>()?;

        assert!(samples.iter().all(|(first, _)| (first - 1.0).abs() < 1e-12));
        let n = PATHS as f64;
        let mean = samples.iter().map(|(_, v)| v).sum::<f64>() / n;
        let var = samples.iter().map(|(_, v)| (v - mean).powi(2)).sum::<f64>() / (n - 1.0);
        let se = (var / n).sqrt();
        assert!(
            (mean - 1.0).abs() < 5.0 * se,
            "GARCH mean variance is {mean} of the configured one, SE {se}"
        );
        Ok(())
    }

    /// The conditional volatility is annualized, so for the same draws it does
    /// not depend on the length of the step (#1025).
    #[test]
    fn test_garch_volatility_path_does_not_depend_on_dt() -> Result<(), SimulationError> {
        let vols = |dt: Decimal| -> Result<Option<Vec<Positive>>, SimulationError> {
            let mut params = create_test_params(
                50,
                1.0,
                100.0,
                WalkType::Garch {
                    dt: Positive::new_decimal(dt)?,
                    drift: dec!(0.05),
                    volatility: Positive::new_decimal(dec!(0.25))?,
                    alpha: Positive::new_decimal(dec!(0.10))?,
                    beta: Positive::new_decimal(dec!(0.80))?,
                },
            );
            params.seed = Some(1_025);
            Ok(garch_walk(&params)?.vols)
        };
        let daily = vols(dec!(0.004))?;
        assert!(daily.is_some());
        assert_eq!(daily, vols(dec!(0.08))?);
        Ok(())
    }

    #[test]
    fn test_garch_sample_mean_matches_expected_return_and_draw_order() -> Result<(), SimulationError>
    {
        use rayon::prelude::*;

        // 20_000 paths with σ0 = 0.25, alpha = 0.1, beta = 0.8, T = 1.0 (20 steps of dt = 0.05):
        // SE(S_1 / S_0) ≈ 0.0018 -> 5 SE ≈ 0.009, whereas omitting `-0.5 * var * dt`
        // biases E[S_1] by > +2% (> 11 SE).
        const PATHS: usize = 20_000;
        const STEPS: usize = 20;
        let dt = Positive::new_decimal(dec!(0.05))?;
        let s0 = 100.0_f64;
        let t = 1.0_f64;

        for (case_idx, drift_dec) in [Decimal::ZERO, dec!(0.07)].into_iter().enumerate() {
            let mu = decimal_to_f64(drift_dec)?;
            let walk_type = WalkType::Garch {
                dt,
                drift: drift_dec,
                volatility: Positive::new_decimal(dec!(0.25))?,
                alpha: Positive::new_decimal(dec!(0.10))?,
                beta: Positive::new_decimal(dec!(0.80))?,
            };
            let terminals: Vec<f64> = (0..PATHS)
                .into_par_iter()
                .map(|i| {
                    let seed = 10_150_000_u64 + (case_idx as u64) * 1_000_000 + i as u64;
                    let mut params = create_test_params(STEPS + 1, 1.0, s0, walk_type.clone());
                    params.seed = Some(seed);
                    let path = TestWalker {}.garch(&params)?;
                    let last = path
                        .last()
                        .copied()
                        .ok_or_else(|| SimulationError::walk_error("empty garch path"))?;
                    Ok::<f64, SimulationError>(decimal_to_f64(last.to_dec())?)
                })
                .collect::<Result<Vec<_>, _>>()?;

            let n = terminals.len() as f64;
            let mean_s = terminals.iter().sum::<f64>() / n;
            let var_s = terminals.iter().map(|&s| (s - mean_s).powi(2)).sum::<f64>() / (n - 1.0);
            let se_s = (var_s / n).sqrt();
            let expected_s = s0 * (mu * t).exp();
            assert!(
                (mean_s - expected_s).abs() <= 5.0 * se_s,
                "GARCH drift={drift_dec}: sample mean {mean_s} differs from S0*exp(mu*T)={expected_s} by more than 5 SE ({se_s})"
            );
        }

        // Verify exact draw count and order: 1 standard normal draw per step.
        let wt = WalkType::Garch {
            dt: Positive::new_decimal(dec!(0.004))?,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
            alpha: Positive::new_decimal(dec!(0.10))?,
            beta: Positive::new_decimal(dec!(0.80))?,
        };
        let mut params = create_test_params(16, 1.0, 100.0, wt);
        params.seed = Some(1015);
        let mut rng_kernel = deterministic_rng(1015);
        let mut rng_ref = deterministic_rng(1015);
        let _ = garch_path(&params, &mut rng_kernel)?;
        for _ in 1..params.size {
            let _ = decimal_normal_sample_with(&mut rng_ref);
        }
        assert_eq!(
            decimal_normal_sample_with(&mut rng_kernel),
            decimal_normal_sample_with(&mut rng_ref)
        );
        Ok(())
    }

    #[test]
    fn test_telegraph_sample_mean_matches_expected_return_and_draw_order()
    -> Result<(), SimulationError> {
        use rayon::prelude::*;

        // Distinct up/down volatility multipliers (1.5x and 0.5x on base 0.25)
        // with frequent regime switching (lambda_up = 4, lambda_down = 3).
        const PATHS: usize = 20_000;
        const STEPS: usize = 20;
        let dt = Positive::new_decimal(dec!(0.05))?;
        let s0 = 100.0_f64;
        let t = 1.0_f64;

        for (case_idx, drift_dec) in [Decimal::ZERO, dec!(0.07)].into_iter().enumerate() {
            let mu = decimal_to_f64(drift_dec)?;
            let walk_type = WalkType::Telegraph {
                dt,
                drift: drift_dec,
                volatility: Positive::new_decimal(dec!(0.25))?,
                lambda_up: Positive::new_decimal(dec!(4.0))?,
                lambda_down: Positive::new_decimal(dec!(3.0))?,
                vol_multiplier_up: Some(Positive::new_decimal(dec!(1.5))?),
                vol_multiplier_down: Some(Positive::new_decimal(dec!(0.5))?),
            };
            let terminals: Vec<f64> = (0..PATHS)
                .into_par_iter()
                .map(|i| {
                    let seed = 10_155_000_u64 + (case_idx as u64) * 1_000_000 + i as u64;
                    let mut params = create_test_params(STEPS + 1, 1.0, s0, walk_type.clone());
                    params.seed = Some(seed);
                    let path = TestWalker {}.telegraph(&params)?;
                    let last = path
                        .last()
                        .copied()
                        .ok_or_else(|| SimulationError::walk_error("empty telegraph path"))?;
                    Ok::<f64, SimulationError>(decimal_to_f64(last.to_dec())?)
                })
                .collect::<Result<Vec<_>, _>>()?;

            let n = terminals.len() as f64;
            let mean_s = terminals.iter().sum::<f64>() / n;
            let var_s = terminals.iter().map(|&s| (s - mean_s).powi(2)).sum::<f64>() / (n - 1.0);
            let se_s = (var_s / n).sqrt();
            let expected_s = s0 * (mu * t).exp();
            assert!(
                (mean_s - expected_s).abs() <= 5.0 * se_s,
                "Telegraph drift={drift_dec}: sample mean {mean_s} differs from S0*exp(mu*T)={expected_s} by more than 5 SE ({se_s})"
            );
        }

        // Verify exact draw count and order: 1 initial normal + per step (1 uniform, 1 normal).
        let wt = WalkType::Telegraph {
            dt: Positive::new_decimal(dec!(0.004))?,
            drift: dec!(0.05),
            volatility: Positive::new_decimal(dec!(0.20))?,
            lambda_up: Positive::new_decimal(dec!(250))?,
            lambda_down: Positive::new_decimal(dec!(250))?,
            vol_multiplier_up: Some(Positive::new_decimal(dec!(1.5))?),
            vol_multiplier_down: Some(Positive::new_decimal(dec!(0.5))?),
        };
        let mut params = create_test_params(16, 1.0, 100.0, wt);
        params.seed = Some(1015);
        let mut rng_kernel = deterministic_rng(1015);
        let mut rng_ref = deterministic_rng(1015);
        let _ = telegraph_path(&params, &mut rng_kernel)?;
        let _ = decimal_normal_sample_with(&mut rng_ref);
        for _ in 1..params.size {
            let _ = decimal_uniform_sample_with(&mut rng_ref);
            let _ = decimal_normal_sample_with(&mut rng_ref);
        }
        assert_eq!(
            decimal_normal_sample_with(&mut rng_kernel),
            decimal_normal_sample_with(&mut rng_ref)
        );
        Ok(())
    }

    #[test]
    fn test_custom_walk() -> Result<(), SimulationError> {
        let params = create_test_params(
            5,
            10.0,
            100.0,
            WalkType::Custom {
                dt: Positive::ONE,
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
                vov: pos_or_panic!(0.4),
                vol_speed: Positive::ONE,
                vol_mean: pos_or_panic!(0.2),
            },
        );

        let walker = TestWalker {};
        let result = walker.custom(&params)?;

        assert_eq!(result.len(), 5);
        Ok(())
    }

    #[test]
    fn test_telegraph_walk() -> Result<(), SimulationError> {
        let params = create_test_params(
            5,
            10.0,
            100.0,
            WalkType::Telegraph {
                dt: Positive::ONE,
                drift: Decimal::new(5, 2), // 0.05
                volatility: pos_or_panic!(0.2),
                lambda_up: pos_or_panic!(0.5),
                lambda_down: pos_or_panic!(0.3),
                vol_multiplier_up: Some(pos_or_panic!(1.5)),
                vol_multiplier_down: Some(pos_or_panic!(0.8)),
            },
        );

        let walker = TestWalker {};
        let result = walker.telegraph(&params)?;

        assert_eq!(result.len(), 5);
        assert_eq!(result[0], Positive::HUNDRED); // Initial value should be preserved
        Ok(())
    }

    /// Regime-switch tallies of a seeded telegraph path, read off its
    /// volatility path: `+1` runs at `0.30`, `-1` at `0.10`.
    #[derive(Debug, Default)]
    struct SwitchTally {
        /// Trials made from the `+1` regime, and how many switched.
        up_trials: u64,
        up_switches: u64,
        /// Trials made from the `-1` regime, and how many switched.
        down_trials: u64,
        down_switches: u64,
    }

    fn tally_switches(
        steps: usize,
        lambda_up: Positive,
        lambda_down: Positive,
    ) -> Result<SwitchTally, SimulationError> {
        let params = create_test_params(
            steps + 1,
            1.0,
            100.0,
            WalkType::Telegraph {
                dt: pos_or_panic!(0.004),
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
                lambda_up,
                lambda_down,
                vol_multiplier_up: Some(pos_or_panic!(1.5)),
                vol_multiplier_down: Some(pos_or_panic!(0.5)),
            },
        );
        let vols = telegraph_walk(&params)?
            .vols
            .ok_or_else(|| SimulationError::walk_error("telegraph returned no vols"))?;
        assert_eq!(vols.len(), steps + 1);
        let up = pos_or_panic!(0.3);
        let down = pos_or_panic!(0.1);
        let mut tally = SwitchTally::default();
        // `vols[0]` is the base volatility, not a regime, so the first trial
        // has no known starting regime; every later trial starts from the
        // regime of the previous point.
        for pair in vols.windows(2).skip(1) {
            let (from, to) = (pair[0], pair[1]);
            assert!(to == up || to == down, "{to} is not a regime volatility");
            if from == up {
                tally.up_trials += 1;
                tally.up_switches += u64::from(to == down);
            } else {
                tally.down_trials += 1;
                tally.down_switches += u64::from(to == up);
            }
        }
        Ok(tally)
    }

    /// Asserts that `switches` out of `trials` Bernoulli(`1 - e^(-λ·dt)`)
    /// trials lie within five standard errors, `5 * sqrt(n p (1 - p))`, of
    /// the mean `n p`. Each trial is independent of the past given its
    /// starting regime, so the count is binomial given the number of trials.
    fn assert_switch_frequency(switches: u64, trials: u64, lambda_dt: f64) {
        assert!(trials > 0, "no trial started from this regime");
        let n = trials as f64;
        let p = 1.0 - (-lambda_dt).exp();
        let mean = n * p;
        let bound = 5.0 * (n * p * (1.0 - p)).sqrt();
        assert!(
            (switches as f64 - mean).abs() < bound,
            "{switches} switches in {trials} trials, expected {mean} +- {bound}"
        );
    }

    #[test]
    fn test_telegraph_switch_frequency_matches_one_minus_exp_lambda_dt()
    -> Result<(), SimulationError> {
        // #683: realistic regime rates on daily steps (dt = 0.004). Leaving
        // `+1` at λ = 12 a year gives p = 1 - e^(-0.048) = 0.046866, leaving
        // `-1` at λ = 4 a year gives p = 1 - e^(-0.016) = 0.015873. Over
        // 200_000 steps the chain spends about a quarter of them in `+1`
        // (λ_up / (λ_up + λ_down)), some 50_000 trials expecting 2_343
        // switches +- 236, and 150_000 in `-1` expecting 2_381 +- 242. The
        // former `(|z| + 1) / 2` sample is never below 0.5, so it never
        // switched at these rates.
        const STEPS: usize = 200_000;
        let tally = tally_switches(STEPS, pos_or_panic!(4.0), pos_or_panic!(12.0))?;
        assert_eq!(tally.up_trials + tally.down_trials, STEPS as u64 - 1);
        assert_switch_frequency(tally.up_switches, tally.up_trials, 12.0 * 0.004);
        assert_switch_frequency(tally.down_switches, tally.down_trials, 4.0 * 0.004);
        Ok(())
    }

    #[test]
    fn test_telegraph_zero_rates_never_switch() -> Result<(), SimulationError> {
        let tally = tally_switches(1_000, Positive::ZERO, Positive::ZERO)?;
        assert_eq!(tally.up_switches + tally.down_switches, 0);
        Ok(())
    }

    #[test]
    fn test_telegraph_flushed_rate_switches_every_step() -> Result<(), SimulationError> {
        // λ·dt = 100: `e^(-100)` is below the 28th decimal place, so the
        // switch probability is exactly one.
        let tally = tally_switches(1_000, pos_or_panic!(25_000.0), pos_or_panic!(25_000.0))?;
        assert_eq!(tally.up_switches, tally.up_trials);
        assert_eq!(tally.down_switches, tally.down_trials);
        Ok(())
    }

    #[test]
    fn test_with_different_types() -> Result<(), SimulationError> {
        #[derive(Debug, Copy, Clone, PartialEq)]
        struct XType(f64);

        impl From<XType> for Positive {
            fn from(val: XType) -> Self {
                pos_or_panic!(val.0)
            }
        }

        impl AddAssign for XType {
            fn add_assign(&mut self, other: Self) {
                self.0 += other.0;
            }
        }

        impl Display for XType {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        #[derive(Debug, Copy, Clone, PartialEq)]
        struct YType(f64);

        impl From<YType> for Positive {
            fn from(val: YType) -> Self {
                pos_or_panic!(val.0)
            }
        }

        impl Display for YType {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        let params = create_test_params(
            5,
            XType(10.0),
            YType(100.0),
            WalkType::Brownian {
                dt: Positive::ONE,
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
            },
        );

        let walker = TestWalker {};
        let result = walker.brownian(&params)?;

        assert_eq!(result.len(), 5);
        Ok(())
    }

    #[test]
    fn test_error_handling() {
        #[derive(Clone)]
        struct ErrorWalker {}

        impl<X, Y> WalkTypeAble<X, Y> for ErrorWalker
        where
            X: Copy + TryInto<Positive> + AddAssign + Display,
            Y: Copy + TryInto<Positive> + Display,
        {
            fn brownian(
                &self,
                _params: &WalkParams<X, Y>,
            ) -> Result<Vec<Positive>, SimulationError> {
                Err(SimulationError::walk_error("Error simulado para prueba"))
            }

            fn geometric_brownian(
                &self,
                params: &WalkParams<X, Y>,
            ) -> Result<Vec<Positive>, SimulationError> {
                self.brownian(params)
            }

            fn log_returns(
                &self,
                params: &WalkParams<X, Y>,
            ) -> Result<Vec<Positive>, SimulationError> {
                self.brownian(params)
            }

            fn mean_reverting(
                &self,
                params: &WalkParams<X, Y>,
            ) -> Result<Vec<Positive>, SimulationError> {
                self.brownian(params)
            }

            fn jump_diffusion(
                &self,
                params: &WalkParams<X, Y>,
            ) -> Result<Vec<Positive>, SimulationError> {
                self.brownian(params)
            }

            fn garch(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
                self.brownian(params)
            }

            fn heston(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
                self.brownian(params)
            }

            fn custom(&self, params: &WalkParams<X, Y>) -> Result<Vec<Positive>, SimulationError> {
                self.brownian(params)
            }
        }

        let params = create_test_params(
            5,
            10.0,
            100.0,
            WalkType::Brownian {
                dt: Positive::ONE,
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
            },
        );

        let error_walker = ErrorWalker {};
        assert!(error_walker.brownian(&params).is_err());
    }

    /// Review regression (#408/#416): the legacy price-path methods stay
    /// authoritative override points — overriding `heston` changes
    /// `generate`, and overriding `heston_with_vol` changes
    /// `generate_with_vol`; neither default silently reroutes through the
    /// other.
    #[test]
    fn test_price_path_and_with_vol_overrides_are_independent() {
        use crate::simulation::model::WalkPath;

        #[derive(Clone)]
        struct RampHestonWalker {}
        impl WalkTypeAble<Positive, Positive> for RampHestonWalker {
            fn heston(
                &self,
                params: &WalkParams<Positive, Positive>,
            ) -> Result<Vec<Positive>, SimulationError> {
                let start = params.ystep_as_positive()?;
                Ok((0..params.size).map(|i| start + i as f64).collect())
            }
        }

        let params = create_test_params(
            4,
            Positive::ONE,
            Positive::HUNDRED,
            WalkType::Heston {
                dt: pos_or_panic!(0.01),
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
                kappa: Positive::TWO,
                theta: pos_or_panic!(0.04),
                xi: pos_or_panic!(0.1),
                rho: Decimal::ZERO,
            },
        );
        let params = WalkParams {
            walker: Box::new(RampHestonWalker {}),
            ..params
        };

        // generate() dispatches to the OVERRIDDEN heston: deterministic ramp.
        let walker = RampHestonWalker {};
        let prices = match walker.generate(&params) {
            Ok(prices) => prices,
            Err(e) => panic!("generate failed: {e}"),
        };
        assert_eq!(
            prices,
            vec![
                Positive::HUNDRED,
                pos_or_panic!(101.0),
                pos_or_panic!(102.0),
                pos_or_panic!(103.0)
            ],
            "generate must honor the heston override"
        );

        // Overriding the *_with_vol sibling governs generate_with_vol.
        #[derive(Clone)]
        struct RampHestonVolWalker {}
        impl WalkTypeAble<Positive, Positive> for RampHestonVolWalker {
            fn heston_with_vol(
                &self,
                params: &WalkParams<Positive, Positive>,
            ) -> Result<WalkPath, SimulationError> {
                let start = params.ystep_as_positive()?;
                let prices: Vec<Positive> = (0..params.size).map(|i| start + i as f64).collect();
                let vols = vec![pos_or_panic!(0.5); params.size];
                Ok(WalkPath {
                    prices,
                    vols: Some(vols),
                })
            }
        }
        let params = WalkParams {
            walker: Box::new(RampHestonVolWalker {}),
            ..params
        };
        let walker = RampHestonVolWalker {};
        let path = match walker.generate_with_vol(&params) {
            Ok(path) => path,
            Err(e) => panic!("generate_with_vol failed: {e}"),
        };
        assert_eq!(path.vols, Some(vec![pos_or_panic!(0.5); 4]));
        assert_eq!(path.prices.first(), Some(&Positive::HUNDRED));
    }

    /// Regression for issue #358: cloning through `Box<dyn WalkTypeAble>`
    /// delegates to `clone_box`, which forwards to the concrete walker's
    /// `Clone::clone`. Calling `.clone()` must not panic and must produce a
    /// walker that produces byte-identical output on the same input.
    #[test]
    fn test_box_dyn_walktypeable_clone_roundtrip() {
        // Deterministic walker so we can compare the full `Vec<Positive>`
        // output rather than just its length. `brownian` returns a ramp
        // seeded with the struct's `seed` field, which survives `Clone`.
        #[derive(Clone, Debug, PartialEq)]
        struct CountingWalker {
            seed: u32,
        }
        impl<X, Y> WalkTypeAble<X, Y> for CountingWalker
        where
            X: Copy + TryInto<Positive> + AddAssign + Display,
            Y: Copy + TryInto<Positive> + Display,
        {
            fn brownian(
                &self,
                params: &WalkParams<X, Y>,
            ) -> Result<Vec<Positive>, SimulationError> {
                let start = params.ystep_as_positive()?;
                let mut out = path_buffer(params.size, 0)?;
                out.push(start);
                for i in 1..params.size {
                    let offset = Positive::new(f64::from(self.seed) + i as f64)?;
                    out.push(start + offset);
                }
                Ok(out)
            }
        }

        let original: Box<dyn WalkTypeAble<Positive, Positive>> =
            Box::new(CountingWalker { seed: 42 });
        // Would previously panic; now forwards through clone_box to
        // CountingWalker::clone.
        let cloned = original.clone();

        let params = create_test_params(
            4,
            pos_or_panic!(1.0),
            Positive::HUNDRED,
            WalkType::Brownian {
                dt: pos_or_panic!(0.01),
                drift: Decimal::ZERO,
                volatility: pos_or_panic!(0.2),
            },
        );
        let original_out = original
            .brownian(&params)
            .expect("deterministic walker succeeds");
        let cloned_out = cloned.brownian(&params).expect("cloned walker succeeds");
        assert_eq!(original_out, cloned_out);
    }
}

/// Every walk kernel reserved its path with `Vec::with_capacity(size + 1)`,
/// which overflowed at `size = usize::MAX` and hit `capacity overflow` for any
/// size whose points do not fit in `isize::MAX` bytes (#788).
#[cfg(test)]
mod tests_walk_size_panic_freedom {
    use super::*;
    use crate::simulation::steps::Step;
    use optionstratlib_core::model::ExpirationDate;
    use optionstratlib_core::utils::TimeFrame;
    use rust_decimal_macros::dec;

    #[derive(Debug, Clone)]
    struct BareWalker;

    impl WalkTypeAble<Positive, Positive> for BareWalker {}

    fn walk_types() -> Vec<WalkType> {
        let dt = Positive::new_decimal(dec!(0.004)).unwrap_or(Positive::ONE);
        let volatility = Positive::new_decimal(dec!(0.2)).unwrap_or(Positive::ONE);
        vec![
            WalkType::Brownian {
                dt,
                drift: Decimal::ZERO,
                volatility,
            },
            WalkType::GeometricBrownian {
                dt,
                drift: Decimal::ZERO,
                volatility,
            },
            WalkType::LogReturns {
                dt,
                expected_return: Decimal::ZERO,
                volatility,
                autocorrelation: None,
            },
            WalkType::MeanReverting {
                dt,
                volatility,
                speed: Positive::ONE,
                mean: Positive::HUNDRED,
            },
            WalkType::JumpDiffusion {
                dt,
                drift: Decimal::ZERO,
                volatility,
                intensity: Positive::ONE,
                jump_mean: Decimal::ZERO,
                jump_volatility: volatility,
            },
            WalkType::Garch {
                dt,
                drift: Decimal::ZERO,
                volatility,
                alpha: Positive::new_decimal(dec!(0.1)).unwrap_or(Positive::ZERO),
                beta: Positive::new_decimal(dec!(0.8)).unwrap_or(Positive::ZERO),
            },
            WalkType::Heston {
                dt,
                drift: Decimal::ZERO,
                volatility,
                kappa: Positive::ONE,
                theta: volatility,
                xi: volatility,
                rho: Decimal::ZERO,
            },
            WalkType::Custom {
                dt,
                drift: Decimal::ZERO,
                volatility,
                vov: volatility,
                vol_speed: Positive::ONE,
                vol_mean: volatility,
            },
            WalkType::Telegraph {
                dt,
                drift: Decimal::ZERO,
                volatility,
                lambda_up: Positive::ONE,
                lambda_down: Positive::ONE,
                vol_multiplier_up: None,
                vol_multiplier_down: None,
            },
        ]
    }

    #[test]
    fn test_walk_kernels_unrepresentable_size_return_error() {
        for size in [usize::MAX, usize::MAX / 2] {
            for walk_type in walk_types() {
                let params = WalkParams {
                    size,
                    init_step: Step::new(
                        Positive::ONE,
                        TimeFrame::Day,
                        ExpirationDate::Days(Positive::HUNDRED),
                        Positive::HUNDRED,
                    ),
                    walk_type: walk_type.clone(),
                    walker: Box::new(BareWalker),
                    seed: Some(788),
                };
                let result = BareWalker.generate(&params);
                assert!(
                    matches!(result, Err(SimulationError::InvalidParameters { .. })),
                    "size {size}, {walk_type:?}: {result:?}"
                );
            }
        }
    }
}
