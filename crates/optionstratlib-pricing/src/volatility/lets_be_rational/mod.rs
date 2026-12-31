//! Peter Jäckel's *Let's Be Rational*: the total volatility of a normalised
//! Black price, from a rational initial guess on four branches and at most two
//! third or fourth order Householder steps.
//!
//! Jäckel, P. (2017), *Let's Be Rational*, Wilmott,
//! <https://doi.org/10.1002/wilm.10395>.
//
// Ported to Rust from the reference implementation of "Let's Be Rational",
// www.jaeckel.org/LetsBeRational.7z, whose notice follows.
//
// Copyright © 2013-2024 Peter Jäckel.
//
// Permission to use, copy, modify, and distribute this software is freely granted,
// provided that this notice is preserved.
//
// WARRANTY DISCLAIMER
// The Software is provided "as is" without warranty of any kind, either express or implied,
// including without limitation any implied warranties of condition, uninterrupted use,
// merchantability, fitness for a particular purpose, or non-infringement.

mod black;
mod rational_cubic;
mod special;

pub(super) use special::{inverse_norm_cdf, norm_cdf};

use black::{SQRT_PI_OVER_TWO, SQRT_TWO_PI, inverse_vega, ln_vega, price, price_over_vega, vega};
use rational_cubic::Segment;
use special::{erfc, erfcx, exp, ln, quantile_above_median, rational, sqrt};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_2_SQRT_PI, PI, SQRT_2};

/// Householder steps after the initial guess; two reach `f64` precision.
const MAX_ITERATIONS: usize = 2;
/// `√3`.
const SQRT_THREE: f64 = 1.7320508075688772;
/// `2π/√27`.
const TWO_PI_OVER_SQRT_27: f64 = 1.2091995761561452;
/// `√3/∛(2π)`.
const SQRT_THREE_OVER_CBRT_TWO_PI: f64 = 0.9386434874273836;
/// Below this `x`, the lowest branch takes a fourth order step.
const FOURTH_ORDER_BELOW_LOWEST: f64 = -190.0;
/// Below this `x`, the highest branch takes a fourth order step.
const FOURTH_ORDER_BELOW_HIGHEST: f64 = -580.0;

/// Correction of `1 - erfcx(x)` near zero, numerator.
const ONE_MINUS_ERFCX_NUM: [f64; 5] = [
    1.0000000000000002,
    1.1514967181784757,
    0.5768900120887374,
    0.1406918874460965,
    0.014069285713634565,
];
/// Correction of `1 - erfcx(x)` near zero, denominator.
const ONE_MINUS_ERFCX_DEN: [f64; 6] = [
    1.0,
    1.9037494962421564,
    1.5089908593742722,
    0.6248608165864026,
    0.1358008134514386,
    0.012463320728346347,
];
/// Lower branch point, first range, numerator.
const LOWER_RATIO_1_NUM: [f64; 6] = [
    0.08074107237288286,
    0.0980789117863589,
    0.039760631445677055,
    0.005971692845958919,
    -6.40363993414798e-6,
    4.5425102093616064e-7,
];
/// Lower branch point, first range, denominator.
const LOWER_RATIO_1_DEN: [f64; 5] = [
    1.0,
    1.8594977672287665,
    1.365880147571179,
    0.4613270710865565,
    0.06125459704983172,
];
/// Lower branch point, range 2, numerator.
const LOWER_RATIO_2_NUM: [f64; 7] = [
    1.979573792759858e-9,
    -2.7081288564685587e-8,
    0.07561014227254904,
    0.06917130174466835,
    0.029537058950963018,
    0.006584925270230231,
    0.0006971140063983471,
];
/// Lower branch point, range 2, denominator.
const LOWER_RATIO_2_DEN: [f64; 7] = [
    1.0,
    2.194144852558658,
    2.129710354999518,
    1.1571483187179783,
    0.3783162225306046,
    0.07171486244882935,
    0.00663619758278612,
];
/// Lower branch point, range 3, numerator.
const LOWER_RATIO_3_NUM: [f64; 7] = [
    -9.332511535483788e-5,
    0.0005311803397279465,
    0.07411485544834501,
    0.07403965818682282,
    0.039225177407687606,
    0.01002291337825409,
    0.0017012579407246055,
];
/// Lower branch point, range 3, denominator.
const LOWER_RATIO_3_DEN: [f64; 7] = [
    1.0,
    2.2217238132228134,
    2.3441816707087404,
    1.391232364627114,
    0.5323125844350184,
    0.11744005919716101,
    0.016195405895930937,
];
/// Lower branch point, range 4, numerator.
const LOWER_RATIO_4_NUM: [f64; 7] = [
    0.0014500072297240604,
    -0.0015116692485011196,
    0.07168217831093633,
    0.039216108578204636,
    0.029342405658628445,
    0.005183252617163152,
    0.0016930208078421475,
];
/// Lower branch point, range 4, denominator.
const LOWER_RATIO_4_DEN: [f64; 7] = [
    1.0,
    1.6176313502305415,
    1.6823159175281532,
    0.8487830756737222,
    0.3754374213737579,
    0.07126137099644303,
    0.016116992546788677,
];
/// Upper branch point, first range, numerator.
const UPPER_RATIO_1_NUM: [f64; 6] = [
    -0.060630998812335614,
    -0.08101194663712061,
    -0.042505564862438755,
    -0.008988000094686869,
    -7.560307211044327e-6,
    4.387955662154015e-7,
];
/// Upper branch point, first range, denominator.
const UPPER_RATIO_1_DEN: [f64; 5] = [
    1.0,
    1.8400371530721829,
    1.5709283443886144,
    0.689132454536114,
    0.1470317306172098,
];
/// Upper branch point, range 2, numerator.
const UPPER_RATIO_2_NUM: [f64; 7] = [
    0.7899094443575528,
    -1.2655410534988973,
    -2.8803040699221003,
    -2.693619868911326,
    -1.1213067281643205,
    -0.2127779380169163,
    5.14864459052998e-6,
];
/// Upper branch point, range 2, denominator.
const UPPER_RATIO_2_DEN: [f64; 6] = [
    1.0,
    -1.6021222722060444,
    -3.7242680976480704,
    -3.2083117718907364,
    -1.292233383593096,
    -0.2376232833405,
];
/// Upper branch point, range 3, numerator.
const UPPER_RATIO_3_NUM: [f64; 7] = [
    0.789906400489676,
    1.5993699253596663,
    1.648172903914037,
    0.982271881098692,
    0.3631355796618694,
    0.0782770362611796,
    0.009340430736453872,
];
/// Upper branch point, range 3, denominator.
const UPPER_RATIO_3_DEN: [f64; 7] = [
    1.0,
    2.02474070056404,
    2.008745427910374,
    1.1627561803056963,
    0.42004672123723824,
    0.08913086279388724,
    0.010436767768858022,
];
/// Upper branch point, range 4, numerator.
const UPPER_RATIO_4_NUM: [f64; 7] = [
    0.7911338259484194,
    1.2465373321088005,
    1.3274742698053739,
    0.6950097057178468,
    0.3059659442682285,
    0.06022003633913529,
    0.012905024445434484,
];
/// Upper branch point, range 4, denominator.
const UPPER_RATIO_4_DEN: [f64; 7] = [
    1.0,
    1.5811748671463468,
    1.6014471324762964,
    0.8300401858368824,
    0.35307186381340155,
    0.06959016841317585,
    0.014419758064389,
];

/// Total volatility `σ√T` of an out-of-the-money option.
///
/// `beta` is the undiscounted price over `√(F·K)` and `x = -|ln(F/K)|`.
/// Returns `None` when `x > 0`, when `beta` is outside `(0, e^(x/2))`, or when
/// the result is not a positive finite number.
pub(super) fn total_volatility(beta: f64, x: f64) -> Option<f64> {
    let b_max = exp(0.5 * x);
    if !(x <= 0.0 && beta > 0.0 && beta < b_max) {
        return None;
    }
    let s = if x == 0.0 {
        2.0 * quantile_above_median(0.5 * beta)
    } else {
        solve(beta, x, b_max)
    };
    (s.is_finite() && s > 0.0).then_some(s)
}

/// Picks the branch of `beta`: the price at the point of largest vega, `s_c`,
/// separates the two middle ones.
fn solve(beta: f64, x: f64, b_max: f64) -> f64 {
    let sqrt_ax = sqrt(-x);
    let s_c = SQRT_2 * sqrt_ax;
    let ome = one_minus_erfcx(sqrt_ax);
    let b_c = 0.5 * b_max * ome;
    let inv_v_c = SQRT_TWO_PI / b_max;
    if beta < b_c {
        let s_l = s_c - SQRT_PI_OVER_TWO * ome;
        let b_l = lower_ratio(s_c) * b_max;
        if beta < b_l {
            return solve_lowest(beta, x, s_l, b_l);
        }
        let segment = Segment {
            x: (b_l, b_c),
            y: (s_l, s_c),
            slope: (inverse_vega(x, s_l), inv_v_c),
        };
        let guess = segment.interpolate(beta, segment.control_at_right(0.0, false));
        return solve_middle(beta, x, guess);
    }
    let s_u = s_c + SQRT_PI_OVER_TWO * (2.0 - ome);
    let b_u = upper_ratio(s_c) * b_max;
    if beta <= b_u {
        let segment = Segment {
            x: (b_c, b_u),
            y: (s_c, s_u),
            slope: (inv_v_c, inverse_vega(x, s_u)),
        };
        let guess = segment.interpolate(beta, segment.control_at_left(0.0, false));
        return solve_middle(beta, x, guess);
    }
    // `b_u/b_max` is at least 0.78, so the distance to `b_max` is exact here.
    solve_highest(b_max - beta, x, highest_guess(beta, x, b_max, s_u, b_u))
}

/// Applies `step` until it stops moving `s`, at most [`MAX_ITERATIONS`] times.
fn iterate(mut s: f64, step: impl Fn(f64) -> f64) -> f64 {
    for _ in 0..MAX_ITERATIONS {
        let ds = step(s);
        s += ds;
        if ds.abs() <= f64::EPSILON * s {
            break;
        }
    }
    s
}

/// Middle branches: the objective is the price itself.
fn solve_middle(beta: f64, x: f64, guess: f64) -> f64 {
    iterate(guess, |s| {
        let newton = (beta - price(x, s)) * inverse_vega(x, s);
        let d = Derivatives::at(x, s);
        newton * householder3(newton, d.second, d.third)
    })
}

/// Lowest branch: the objective is `1/ln(b)`.
fn solve_lowest(beta: f64, x: f64, s_l: f64, b_l: f64) -> f64 {
    let ln_beta = ln(beta);
    iterate(lowest_guess(beta, x, s_l, b_l), |s| {
        let scaled = price_over_vega(x, s);
        let ln_b = ln(scaled) + ln_vega(x, s);
        let ratio = 1.0 / scaled;
        let newton = (ln_beta - ln_b) * ln_b / ln_beta * scaled;
        let d = Derivatives::at(x, s);
        let lambda = 1.0 / ln_b;
        let otl = 1.0 + 2.0 * lambda;
        let mu = 6.0 * lambda * (1.0 + lambda);
        let cross = d.second * ratio;
        let square = ratio * ratio;
        let h2 = d.second - ratio * otl;
        let h3 = d.third + square * (2.0 + mu) - cross * 3.0 * otl;
        if x < FOURTH_ORDER_BELOW_LOWEST {
            let h4 = d.fourth
                - ratio
                    * (square * (6.0 + lambda * (22.0 + lambda * (36.0 + lambda * 24.0)))
                        - cross * (12.0 + 6.0 * mu))
                - cross * d.second * 3.0 * otl
                - d.third * ratio * 4.0 * otl;
            newton * householder4(newton, h2, h3, h4)
        } else {
            newton * householder3(newton, h2, h3)
        }
    })
}

/// Highest branch: the objective is the logarithm of the distance `gap` to the
/// largest price.
fn solve_highest(gap: f64, x: f64, guess: f64) -> f64 {
    iterate(guess, |s| {
        let (h, t) = (x / s, 0.5 * s);
        let gp =
            2.0 / SQRT_TWO_PI / (erfcx((t + h) * FRAC_1_SQRT_2) + erfcx((t - h) * FRAC_1_SQRT_2));
        let newton = -ln(gap / (vega(x, s) / gp)) / gp;
        let d = Derivatives::at(x, s);
        let h2 = d.second + gp;
        let h3 = d.third + gp * (2.0 * gp + 3.0 * d.second);
        if x < FOURTH_ORDER_BELOW_HIGHEST {
            let h4 = d.fourth
                + gp * (6.0 * gp * (gp + 2.0 * d.second)
                    + 3.0 * d.second * d.second
                    + 4.0 * d.third);
            newton * householder4(newton, h2, h3, h4)
        } else {
            newton * householder3(newton, h2, h3)
        }
    })
}

/// Second to fourth derivatives of the normalised price over its vega.
struct Derivatives {
    second: f64,
    third: f64,
    fourth: f64,
}

impl Derivatives {
    #[inline]
    fn at(x: f64, s: f64) -> Self {
        let h = x / s;
        let x2_over_s3 = h * h / s;
        let c = 3.0 * (x2_over_s3 / s);
        let second = x2_over_s3 - 0.25 * s;
        let third = second * second - c - 0.25;
        let fourth = second * (third - 0.5) - (second - 2.0 / s) * 2.0 * c;
        Self {
            second,
            third,
            fourth,
        }
    }
}

/// Factor on the Newton step of the third order Householder method.
#[inline]
fn householder3(newton: f64, h2: f64, h3: f64) -> f64 {
    (1.0 + 0.5 * h2 * newton) / (1.0 + newton * (h2 + h3 * newton / 6.0))
}

/// Factor on the Newton step of the fourth order Householder method.
#[inline]
fn householder4(newton: f64, h2: f64, h3: f64, h4: f64) -> f64 {
    (1.0 + newton * (h2 + newton * h3 / 6.0))
        / (1.0 + newton * (1.5 * h2 + newton * (h2 * h2 * 0.25 + h3 / 3.0 + newton * h4 / 24.0)))
}

/// Initial guess below `b_l`, interpolating a transform of the price that is
/// close to linear.
fn lowest_guess(beta: f64, x: f64, s_l: f64, b_l: f64) -> f64 {
    let ax = -x;
    let z = ax / (SQRT_THREE * s_l);
    let y = z * z;
    let s2 = s_l * s_l;
    let cdf = 0.5 * erfc(FRAC_1_SQRT_2 * z);
    let pdf = exp(-0.5 * y) / SQRT_TWO_PI;
    let value = TWO_PI_OVER_SQRT_27 * ax * (cdf * cdf * cdf);
    let slope = 2.0 * PI * y * (cdf * cdf) * exp(y + 0.125 * s2);
    let curvature = PI / 6.0 * y / (s2 * s_l)
        * cdf
        * (8.0 * SQRT_THREE * s_l * ax + (3.0 * s2 * (s2 - 8.0) - 8.0 * x * x) * cdf / pdf)
        * exp(2.0 * y + 0.25 * s2);
    let segment = Segment {
        x: (0.0, b_l),
        y: (0.0, value),
        slope: (1.0, slope),
    };
    let mut f = segment.interpolate(beta, segment.control_at_right(curvature, true));
    if f.is_nan() || f <= 0.0 {
        // Rounding can take the interpolant to zero; a quadratic cannot.
        let t = beta / b_l;
        f = (value * t + b_l * (1.0 - t)) * t;
    }
    // Two cube roots: contracted into one, the ratio could underflow.
    (x / (SQRT_THREE * inverse_norm_cdf(SQRT_THREE_OVER_CBRT_TWO_PI * f.cbrt() / ax.cbrt()))).abs()
}

/// Initial guess above `b_u`, interpolating a transform of the price that is
/// close to linear.
fn highest_guess(beta: f64, x: f64, b_max: f64, s_u: f64, b_u: f64) -> f64 {
    let w = (x / s_u) * (x / s_u);
    let value = 0.5 * erfc(0.5 * FRAC_1_SQRT_2 * s_u);
    let slope = -0.5 * exp(0.5 * w);
    let curvature = SQRT_PI_OVER_TWO * exp(w + 0.125 * s_u * s_u) * w / s_u;
    let mut f = 0.0;
    if curvature < sqrt(f64::MAX) {
        let segment = Segment {
            x: (b_u, b_max),
            y: (value, 0.0),
            slope: (slope, -0.5),
        };
        f = segment.interpolate(beta, segment.control_at_left(curvature, true));
    }
    if f.is_nan() || f <= 0.0 {
        let h = b_max - b_u;
        let t = (beta - b_u) / h;
        f = (value * (1.0 - t) + 0.5 * h * t) * (1.0 - t);
    }
    -2.0 * inverse_norm_cdf(f)
}

/// `1 - erfcx(x)` for `x >= 0`, without cancellation near zero.
fn one_minus_erfcx(x: f64) -> f64 {
    if x > 1.0 / 3.0 {
        return 1.0 - erfcx(x);
    }
    x * (FRAC_2_SQRT_PI - x * rational(&ONE_MINUS_ERFCX_NUM, &ONE_MINUS_ERFCX_DEN, x))
}

/// `b_l/b_max`, the price that separates the two lower branches, as a
/// function of `s_c`.
fn lower_ratio(s_c: f64) -> f64 {
    if s_c < 0.7099295739719539 {
        let g = rational(&LOWER_RATIO_1_NUM, &LOWER_RATIO_1_DEN, s_c);
        (s_c * s_c) * (0.07560996640296362 + s_c * (s_c * g - 0.09672719281339437))
    } else if s_c < 2.6267851073127395 {
        rational(&LOWER_RATIO_2_NUM, &LOWER_RATIO_2_DEN, s_c)
    } else if s_c < 7.348469228349534 {
        rational(&LOWER_RATIO_3_NUM, &LOWER_RATIO_3_DEN, s_c)
    } else {
        rational(&LOWER_RATIO_4_NUM, &LOWER_RATIO_4_DEN, s_c)
    }
}

/// `b_u/b_max`, the price that separates the two upper branches, as a
/// function of `s_c`.
fn upper_ratio(s_c: f64) -> f64 {
    if s_c < 0.7745966692414833 {
        let g = rational(&UPPER_RATIO_1_NUM, &UPPER_RATIO_1_DEN, s_c);
        0.7899085945560627 + (s_c * s_c) * (0.06146168058051474 + s_c * g)
    } else if s_c < 1.7888543819998317 {
        rational(&UPPER_RATIO_2_NUM, &UPPER_RATIO_2_DEN, s_c)
    } else if s_c < 6.164414002968976 {
        rational(&UPPER_RATIO_3_NUM, &UPPER_RATIO_3_DEN, s_c)
    } else {
        rational(&UPPER_RATIO_4_NUM, &UPPER_RATIO_4_DEN, s_c)
    }
}

#[cfg(test)]
mod tests {
    //! References computed with mpmath at 60 digits or more.
    use super::*;

    /// `(beta, x, s)` with `s` the exact root for the `f64` price `beta`: at least
    /// one row on every branch and order of the step.
    const TOTAL_VOLATILITY: [(f64, f64, f64); 34] = [
        (
            0.18880751741279822,
            -0.0033403773875627057,
            0.48207244229043933,
        ),
        (
            0.23663603371855138,
            -0.011978783911302563,
            0.6177330427449098,
        ),
        (
            0.12461326314763736,
            -7.024306259728807e-6,
            0.3136488447542595,
        ),
        (
            0.019236366793742233,
            -8.734429872567321e-7,
            0.048224188057602986,
        ),
        (
            0.16732979540004198,
            -0.34611891635690556,
            0.7955995848906314,
        ),
        (
            0.0014416082687178752,
            -3.757863072466288e-6,
            0.003618285852582431,
        ),
        (
            2.47329547067539e-7,
            -0.01922262358404601,
            0.005398204217384392,
        ),
        (
            0.011074328669959905,
            -7.981465265478427e-6,
            0.02777011979989038,
        ),
        (
            0.013537063226053974,
            -0.0037436808335882875,
            0.03844459664310115,
        ),
        (
            4.916070090242056e-45,
            -25.243844420705997,
            1.8216189010002475,
        ),
        (
            0.002331533218706354,
            -7.76961453432179e-5,
            0.005941165470176055,
        ),
        (
            0.05218848261183182,
            -0.03916980559612836,
            0.17577496585906702,
        ),
        (
            4.613341823964965e-266,
            -34.9759095383472,
            1.0073005259272039,
        ),
        (
            0.0023930628295639224,
            -9.188563605883054e-5,
            0.006112999471106537,
        ),
        (
            2.687584012116478e-138,
            -121.40520578224525,
            4.89133719502047,
        ),
        (
            0.002452381659708976,
            -0.0016389746616172912,
            0.008034794198637635,
        ),
        (
            0.0002926825501508919,
            -0.09218559546096806,
            0.044095863476424246,
        ),
        (
            1.8780040976990548e-6,
            -0.13900491523626898,
            0.03916116751917634,
        ),
        (
            4.799094396663256e-236,
            -638.1628418838831,
            20.497374552016005,
        ),
        (
            2.1092504146382146e-198,
            -370.38277579510174,
            12.627956019979303,
        ),
        (
            1.6218644534733825e-120,
            -222.15718076527162,
            9.75970991955727,
        ),
        (
            0.7998131178322363,
            -2.7464986580429377e-6,
            2.5620464479324006,
        ),
        (0.08884532276007195, -4.662448266506375, 5.038729449100267),
        (
            0.8031565032337431,
            -1.6511728709626862e-5,
            2.5812413631167255,
        ),
        (
            0.7945847521366759,
            -0.003574392218914664,
            2.5425559814693792,
        ),
        (
            1.4255187598541565e-47,
            -215.66380076991248,
            22.71683370525781,
        ),
        (
            1.9692609296907754e-21,
            -95.3029748511957,
            15.983948167080822,
        ),
        (
            2.0534853574607295e-159,
            -505.9049348014407,
            20.332155989686665,
        ),
        (
            4.102293171185436e-182,
            -278.8400484518864,
            9.855677570825742,
        ),
        (
            1.5172605589089372e-55,
            -244.84050925281028,
            20.253418195052944,
        ),
        (6.990734916292333e-129, -590.0, 35.78),
        (4.989588480402504e-131, -600.0, 36.59),
        (6.649540144984453e-142, -650.0, 37.59),
        (2.5273763181833975e-261, -1200.0, 50.72),
    ];

    #[test]
    fn test_total_volatility_matches_reference_on_every_branch() {
        for (beta, x, expected) in TOTAL_VOLATILITY {
            let actual = total_volatility(beta, x).unwrap_or(f64::NAN);
            assert!(
                (actual - expected).abs() <= 2e-15 * expected,
                "beta={beta:e} x={x}: expected {expected}, got {actual}"
            );
        }
    }

    #[test]
    fn test_total_volatility_at_the_money_inverts_the_price() {
        // At `x = 0` the price is `2·Φ(s/2) - 1 = 1 - erfc(s/√8)`.
        for s in [0.01, 0.5, 2.0, 6.0] {
            let beta = 1.0 - erfc(0.5 * FRAC_1_SQRT_2 * s);
            let actual = total_volatility(beta, 0.0).unwrap_or(f64::NAN);
            assert!((actual - s).abs() <= 1e-13 * s, "s={s}, got {actual}");
        }
    }

    #[test]
    fn test_total_volatility_outside_the_domain_is_none() {
        for (beta, x) in [
            (0.0, -1.0),
            (-0.1, -1.0),
            (exp(-0.5), -1.0),
            (1.0, 0.0),
            (0.1, 1.0),
            (f64::NAN, -1.0),
            (0.1, f64::NAN),
            (0.1, f64::NEG_INFINITY),
        ] {
            assert_eq!(total_volatility(beta, x), None, "beta={beta} x={x}");
        }
    }

    #[test]
    fn test_total_volatility_at_the_ends_of_the_price_range() {
        // The smallest and the largest `f64` prices still give a volatility.
        for x in [-1e-12, -0.01, -1.0, -50.0, -700.0] {
            let b_max = exp(0.5 * x);
            for beta in [f64::MIN_POSITIVE, b_max * (1.0 - f64::EPSILON)] {
                let s = total_volatility(beta, x);
                assert!(s.is_some_and(|s| s < 200.0), "beta={beta:e} x={x}: {s:?}");
            }
        }
    }
}
