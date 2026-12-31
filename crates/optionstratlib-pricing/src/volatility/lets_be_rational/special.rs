//! Error function and normal distribution to full `f64` precision.
//!
//! `erfc` and `erfcx` use the rational approximations of W. J. Cody (1969),
//! *Rational Chebyshev Approximations for the Error Function*, Mathematics of
//! Computation 23. The normal quantile is PJ-2024-Inverse-Normal by Peter
//! Jäckel.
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

use std::f64::consts::FRAC_1_SQRT_2;

/// `1/√π`.
const FRAC_1_SQRT_PI: f64 = 0.5641895835477563;
/// Below this `|x|`, `erf` is evaluated directly.
pub(super) const CODY_THRESHOLD: f64 = 0.46875;
/// `erfc(x)` underflows from here on.
const ERFC_UNDERFLOW: f64 = 26.543;
/// `erfcx(x)` overflows below this point.
const ERFCX_OVERFLOW: f64 = -26.6287357137514;
/// Half-width in probability of the central range of the quantile.
const QUANTILE_MID_LIMIT: f64 = 0.3413447460685429;

/// `erf(x)/x` in `x²` for `|x| <= 0.46875`, numerator.
const ERF_NUM: [f64; 5] = [
    3209.3775891384694,
    377.485237685302,
    113.86415415105016,
    3.1611237438705655,
    0.18577770618460315,
];
/// `erf(x)/x` in `x²` for `|x| <= 0.46875`, denominator.
const ERF_DEN: [f64; 5] = [
    2844.236833439171,
    1282.6165260773723,
    244.02463793444417,
    23.601290952344122,
    1.0,
];
/// `erfcx(x)` for `0.46875 < x <= 4`, numerator.
const ERFCX_MID_NUM: [f64; 9] = [
    1230.3393547979972,
    2051.0783778260716,
    1712.0476126340707,
    881.952221241769,
    298.6351381974001,
    66.11919063714163,
    8.883149794388377,
    0.5641884969886701,
    2.1531153547440383e-8,
];
/// `erfcx(x)` for `0.46875 < x <= 4`, denominator.
const ERFCX_MID_DEN: [f64; 9] = [
    1230.3393548037495,
    3439.3676741437216,
    4362.619090143247,
    3290.7992357334597,
    1621.3895745666903,
    537.1811018620099,
    117.6939508913125,
    15.744926110709835,
    1.0,
];
/// Tail correction of `erfcx(x)` in `1/x²` for `x > 4`, numerator.
const ERFCX_TAIL_NUM: [f64; 6] = [
    0.0006587491615298378,
    0.016083785148742275,
    0.12578172611122926,
    0.36034489994980445,
    0.30532663496123236,
    0.016315387137302097,
];
/// Tail correction of `erfcx(x)` in `1/x²` for `x > 4`, denominator.
const ERFCX_TAIL_DEN: [f64; 6] = [
    0.0023352049762686918,
    0.06051834131244132,
    0.5279051029514285,
    1.8729528499234604,
    2.568520192289822,
    1.0,
];
/// Lower-tail quantile for `r < 2.05`, numerator.
const QUANTILE_1_NUM: [f64; 6] = [
    3.691562302945566,
    47.17059060074069,
    65.45129211026145,
    -74.59468772604593,
    -83.38389400363697,
    -13.054072340494093,
];
/// Lower-tail quantile for `r < 2.05`, denominator.
const QUANTILE_1_DEN: [f64; 6] = [
    1.0,
    20.837211328697755,
    71.81381218257926,
    59.270122556046076,
    9.221688797873743,
    0.0001829517485205353,
];
/// Lower-tail quantile for `2.05 <= r < 3.41`, numerator.
const QUANTILE_2_NUM: [f64; 6] = [
    3.234017911631797,
    14.49177828689122,
    0.6839737025659153,
    -18.12544277917892,
    -10.059163395686461,
    -1.2013147879435526,
];
/// Lower-tail quantile for `2.05 <= r < 3.41`, denominator.
const QUANTILE_2_DEN: [f64; 6] = [
    1.0,
    8.882093177330434,
    14.6563706651768,
    7.136981105610977,
    0.8488489219914925,
    1.0957576098829594e-5,
];
/// Lower-tail quantile for `3.41 <= r < 6.7`, numerator.
const QUANTILE_3_NUM: [f64; 6] = [
    3.1252235780087583,
    9.948372431703657,
    -5.163392911552553,
    -11.070534689309367,
    -2.8699061335882528,
    -0.15414319494013598,
];
/// Lower-tail quantile for `3.41 <= r < 6.7`, denominator.
const QUANTILE_3_DEN: [f64; 6] = [
    1.0,
    7.076769154309171,
    8.108634112236153,
    2.030707606430904,
    0.1089797223413183,
    1.3565983564441297e-7,
];
/// Lower-tail quantile for `6.7 <= r < 12.9`, numerator.
const QUANTILE_4_NUM: [f64; 6] = [
    2.6161264950897283,
    2.250881388987032,
    -3.688196041019692,
    -2.9644251353150604,
    -0.47595169546783217,
    -0.01612303318390145,
];
/// Lower-tail quantile for `6.7 <= r < 12.9`, denominator.
const QUANTILE_4_DEN: [f64; 6] = [
    1.0,
    3.251745516903592,
    2.128203027215319,
    0.336637464056264,
    0.011400087282177594,
    3.0848093570966786e-9,
];
/// Lower-tail quantile for `r >= 12.9`, numerator.
const QUANTILE_5_NUM: [f64; 6] = [
    2.32268490478723,
    -0.04279965073450209,
    -2.589445156846573,
    -0.8638518121921376,
    -0.06512759375378167,
    -0.0010566357727202584,
];
/// Lower-tail quantile for `r >= 12.9`, denominator.
const QUANTILE_5_DEN: [f64; 6] = [
    1.0,
    1.9361316119254413,
    0.613208413291975,
    0.04605497451247444,
    0.0007471447992167226,
    2.3135343206304887e-11,
];
/// Central quantile, numerator.
const QUANTILE_MID_NUM: [f64; 7] = [
    2.929589546983088,
    50.2605721673031,
    301.8705419229339,
    749.9778145665792,
    690.4892420614086,
    134.23324350265386,
    -7.5893988140125925,
];
/// Central quantile, denominator.
const QUANTILE_MID_DEN: [f64; 6] = [
    1.0,
    18.9185380745746,
    129.4041204487553,
    386.82120854041744,
    479.12391450975673,
    179.2270085081026,
];

/// `e^x` in `f64`.
#[inline]
pub(super) fn exp(x: f64) -> f64 {
    x.exp() // scan-banned: allow -- f64 `exp`: returns inf on overflow, it does not abort; the caller rejects a non-finite volatility
}

/// `ln x` in `f64`.
#[inline]
pub(super) fn ln(x: f64) -> f64 {
    x.ln() // scan-banned: allow -- f64 `ln`: returns -inf or NaN outside its domain, it does not abort; the caller rejects a non-finite volatility
}

/// `√x` in `f64`.
#[inline]
pub(super) fn sqrt(x: f64) -> f64 {
    x.sqrt() // scan-banned: allow -- f64 `sqrt`: returns NaN for negative input, it does not abort; the caller rejects a non-finite volatility
}

/// Polynomial with ascending `coefficients`, by Horner's rule.
#[inline]
pub(super) fn polynomial(coefficients: &[f64], x: f64) -> f64 {
    coefficients.iter().rev().fold(0.0, |sum, c| sum * x + c)
}

/// Quotient of two polynomials with ascending coefficients.
#[inline]
pub(super) fn rational(numerator: &[f64], denominator: &[f64], x: f64) -> f64 {
    polynomial(numerator, x) / polynomial(denominator, x)
}

/// `e^(scale·y²)`, splitting `y` so that rounding `y²` costs no accuracy.
#[inline]
fn exp_scaled_square(scale: f64, y: f64) -> f64 {
    let head = (y * 16.0).trunc() / 16.0;
    exp(scale * head * head) * exp(scale * (y - head) * (y + head))
}

/// `erfcx(y)` for `y > 0.46875`.
#[inline]
fn erfcx_above_threshold(y: f64) -> f64 {
    if y <= 4.0 {
        return rational(&ERFCX_MID_NUM, &ERFCX_MID_DEN, y);
    }
    let z = 1.0 / (y * y);
    (FRAC_1_SQRT_PI - z * rational(&ERFCX_TAIL_NUM, &ERFCX_TAIL_DEN, z)) / y
}

/// Complementary error function.
pub(super) fn erfc(x: f64) -> f64 {
    let y = x.abs();
    if y <= CODY_THRESHOLD {
        return 1.0 - x * rational(&ERF_NUM, &ERF_DEN, y * y);
    }
    let tail = if y >= ERFC_UNDERFLOW {
        0.0
    } else {
        erfcx_above_threshold(y) * exp_scaled_square(-1.0, y)
    };
    if x < 0.0 { 2.0 - tail } else { tail }
}

/// Scaled complementary error function `e^(x²)·erfc(x)`.
pub(super) fn erfcx(x: f64) -> f64 {
    let y = x.abs();
    if y <= CODY_THRESHOLD {
        let z = y * y;
        return exp(z) * (1.0 - x * rational(&ERF_NUM, &ERF_DEN, z));
    }
    if x < ERFCX_OVERFLOW {
        return f64::MAX;
    }
    let tail = erfcx_above_threshold(y);
    if x < 0.0 {
        2.0 * exp_scaled_square(1.0, x) - tail
    } else {
        tail
    }
}

/// Standard normal distribution function, accurate in relative terms in the
/// lower tail.
pub(in crate::volatility) fn norm_cdf(z: f64) -> f64 {
    let y = -z * FRAC_1_SQRT_2;
    if y <= CODY_THRESHOLD {
        return 0.5 * erfc(y);
    }
    // `z` itself is exact, unlike `z/√2`, so the exponential is taken on it.
    0.5 * exp_scaled_square(-0.5, z) * erfcx_above_threshold(y)
}

/// Quantile of a lower-tail probability `p` at or below about `0.1587`.
fn lower_tail_quantile(p: f64) -> f64 {
    let r = sqrt(-ln(p));
    if r < 2.05 {
        rational(&QUANTILE_1_NUM, &QUANTILE_1_DEN, r)
    } else if r < 3.41 {
        rational(&QUANTILE_2_NUM, &QUANTILE_2_DEN, r)
    } else if r < 6.7 {
        rational(&QUANTILE_3_NUM, &QUANTILE_3_DEN, r)
    } else if r < 12.9 {
        rational(&QUANTILE_4_NUM, &QUANTILE_4_DEN, r)
    } else {
        rational(&QUANTILE_5_NUM, &QUANTILE_5_DEN, r)
    }
}

/// Quantile of the probability `1/2 + u` for `|u|` below the central limit.
fn central_quantile(u: f64) -> f64 {
    let s = QUANTILE_MID_LIMIT * QUANTILE_MID_LIMIT - u * u;
    u * rational(&QUANTILE_MID_NUM, &QUANTILE_MID_DEN, s)
}

/// Standard normal quantile of a probability in `(0, 1)`.
pub(in crate::volatility) fn inverse_norm_cdf(p: f64) -> f64 {
    let u = p - 0.5;
    if u.abs() < QUANTILE_MID_LIMIT {
        central_quantile(u)
    } else if u > 0.0 {
        -lower_tail_quantile(1.0 - p)
    } else {
        lower_tail_quantile(p)
    }
}

/// Quantile of the probability `1/2 + u` for `u` in `[0, 1/2)`, exact in `u`.
pub(super) fn quantile_above_median(u: f64) -> f64 {
    if u < QUANTILE_MID_LIMIT {
        central_quantile(u)
    } else {
        -lower_tail_quantile(0.5 - u)
    }
}

#[cfg(test)]
mod tests {
    //! References computed with mpmath at 60 digits or more.
    use super::*;

    /// `(x, erfc(x))` on every branch.
    const ERFC: [(f64, f64); 17] = [
        (-30.0, 2.0),
        (-5.5, 1.9999999999999927),
        (-4.0, 1.999999984582742),
        (-2.3, 1.9988568234026434),
        (-0.47, 1.4937450508860821),
        (-0.46875, 1.492613473217938),
        (-0.2, 1.2227025892104784),
        (1.0e-9, 0.9999999988716208),
        (0.3, 0.6713732405408726),
        (0.46875, 0.507386526782062),
        (0.5, 0.4795001221869535),
        (1.7, 0.01620954140922544),
        (4.0, 1.541725790028002e-8),
        (4.1, 6.700027654084918e-9),
        (9.3, 1.653244184030135e-39),
        (20.7, 2.2085481102488885e-188),
        (26.5, 2.2109076642637343e-307),
    ];

    /// `(x, erfcx(x))` on every branch.
    const ERFCX: [(f64, f64); 11] = [
        (-26.0, 7.657724931490568e293),
        (-5.5, 27443409954929.71),
        (-1.3, 10.481318741176324),
        (-0.3, 1.4537492328427655),
        (0.0, 1.0),
        (0.4, 0.6707877852947615),
        (0.5, 0.6156903441929259),
        (3.9, 0.14031418160068973),
        (4.1, 0.133834116418652),
        (50.0, 0.011281536265323773),
        (100000000.0, 5.641895835477562e-9),
    ];

    /// `(z, Φ(z))` on every branch.
    const CDF: [(f64, f64); 12] = [
        (-37.3, 8.205494844930773e-305),
        (-20.13, 2.0149730599617775e-90),
        (-10.0, 7.619853024160525e-24),
        (-9.99, 8.429087200443072e-24),
        (-5.7, 5.990371401063528e-9),
        (-3.1, 0.0009676032132183566),
        (-0.7, 0.24196365222307303),
        (-0.66, 0.25462691467133614),
        (0.0, 0.5),
        (0.6, 0.7257468822499265),
        (0.7, 0.758036347776927),
        (4.2, 0.9999866542509841),
    ];

    /// `(p, z)` with `p` the `f64` nearest to `Φ(z)`, on every branch.
    const QUANTILE: [(f64, f64); 16] = [
        (5.725571222524577e-300, -37.0),
        (3.056696706382561e-138, -25.0),
        (4.1059962020989065e-65, -17.0),
        (1.776482112077679e-33, -12.0),
        (6.220960574271784e-16, -8.0),
        (9.86587645037698e-10, -6.0),
        (3.1671241833119924e-5, -4.0),
        (0.0013498980316300946, -3.0),
        (0.02275013194817921, -2.0),
        (0.11506967022170828, -1.2),
        (0.18406012534675947, -0.9),
        (0.460172162722971, -0.10000000000000002),
        (0.6179114221889527, 0.3000000000000001),
        (0.8389129404891691, 0.99),
        (0.8643339390536173, 1.1),
        (0.9986501019683699, 2.999999999999998),
    ];

    /// Asserts `actual` within a relative `tolerance` of `expected`.
    fn assert_close(actual: f64, expected: f64, tolerance: f64, case: &str) {
        assert!(
            (actual - expected).abs() <= tolerance * expected.abs(),
            "{case}: expected {expected:e}, got {actual:e}"
        );
    }

    #[test]
    fn test_erfc_matches_reference_on_every_branch() {
        for (x, expected) in ERFC {
            assert_close(erfc(x), expected, 5e-16, &format!("erfc({x})"));
        }
        assert_eq!(erfc(30.0), 0.0);
    }

    #[test]
    fn test_erfcx_matches_reference_on_every_branch() {
        for (x, expected) in ERFCX {
            assert_close(erfcx(x), expected, 5e-16, &format!("erfcx({x})"));
        }
        assert_eq!(erfcx(-27.0), f64::MAX);
    }

    #[test]
    fn test_norm_cdf_matches_reference_on_every_branch() {
        for (z, expected) in CDF {
            assert_close(norm_cdf(z), expected, 5e-16, &format!("norm_cdf({z})"));
        }
    }

    #[test]
    fn test_inverse_norm_cdf_matches_reference_on_every_branch() {
        for (p, expected) in QUANTILE {
            assert_close(
                inverse_norm_cdf(p),
                expected,
                1e-15,
                &format!("inverse_norm_cdf({p:e})"),
            );
        }
    }

    #[test]
    fn test_quantile_above_median_agrees_with_the_quantile() {
        for u in [0.01, 0.3, 0.35, 0.45, 0.4999] {
            let expected = -inverse_norm_cdf(0.5 - u);
            assert_close(quantile_above_median(u), expected, 1e-15, &format!("u={u}"));
        }
    }
}
