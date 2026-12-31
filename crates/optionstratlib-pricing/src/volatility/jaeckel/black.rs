//! Normalised Black price `b(x, s)` of an out-of-the-money option and its vega.
//!
//! With `x = -|ln(F/K)| < 0` and `s = σ√T`, `b` is the undiscounted price over
//! `√(F·K)`. The functions take `h = x/s` and `t = s/2`.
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

use super::special::{CODY_THRESHOLD, erfc, erfcx, exp, polynomial, rational};
use std::f64::consts::FRAC_1_SQRT_2;

/// `√(2π)`.
pub(super) const SQRT_TWO_PI: f64 = 2.5066282746310002;
/// `√(π/2)`.
pub(super) const SQRT_PI_OVER_TWO: f64 = 1.2533141373155001;
/// `ln(2π)/2`.
const HALF_LN_TWO_PI: f64 = 0.9189385332046728;
/// The asymptotic expansion holds for `h` below this value.
const ETA: f64 = -13.0;
/// Largest `t` of the small-`t` expansion, `2·ε^(1/16)`.
const TAU: f64 = 0.21022410381342863;
/// Values of `-h - t + τ + 1/2` from which one more term of the asymptotic
/// expansion can be dropped, starting from all of them.
const ASYMPTOTIC_THRESHOLDS: [f64; 12] = [
    12.347, 12.958, 13.729, 14.718, 16.016, 17.769, 20.221, 23.816, 29.419, 38.93, 57.171, 99.347,
];

/// Coefficients `A₀ … A₁₆` of the asymptotic expansion, each a polynomial in `e = (t/h)²`.
const ASYMPTOTIC: [&[f64]; 17] = [
    &[2.0],
    &[-6.0, -2.0],
    &[30.0, 60.0, 6.0],
    &[-210.0, -1050.0, -630.0, -30.0],
    &[1890.0, 17640.0, 26460.0, 7560.0, 210.0],
    &[
        -20790.0, -311850.0, -873180.0, -623700.0, -103950.0, -1890.0,
    ],
    &[
        270270.0, 5945940.0, 26756730.0, 35675640.0, 14864850.0, 1621620.0, 20790.0,
    ],
    &[
        -4054050.0,
        -122972850.0,
        -811620810.0,
        -1739187450.0,
        -1352701350.0,
        -368918550.0,
        -28378350.0,
        -270270.0,
    ],
    &[
        68918850.0,
        2756754000.0,
        25086461400.0,
        78843164400.0,
        98553955500.0,
        50172922800.0,
        9648639000.0,
        551350800.0,
        4054050.0,
    ],
    &[
        -1309458150.0,
        -66782365650.0,
        -801388387800.0,
        -3472683013800.0,
        -6366585525300.0,
        -5209024520700.0,
        -1869906238200.0,
        -267129462600.0,
        -11785123350.0,
        -68918850.0,
    ],
    &[
        27498621150.0,
        1741579339500.0,
        26646163894350.0,
        152263793682000.0,
        384889034029500.0,
        461866840835400.0,
        266461638943500.0,
        71056437051600.0,
        7837107027750.0,
        274986211500.0,
        1309458150.0,
    ],
    &[
        -632468286450.0,
        -48700058056650.0,
        -925301103076350.0,
        -6741479465270550.0,
        -2.24715982175685e16,
        -3.71802806872497e16,
        -3.14602375045959e16,
        -1.34829589305411e16,
        -2775903309229050.0,
        -243500290283250.0,
        -6957151150950.0,
        -27498621150.0,
    ],
    &[
        15811707161250.0,
        1454677058835000.0,
        3.36030400590885e16,
        3.04027505296515e17,
        1.2921168975101888e18,
        2.81916414002223e18,
        3.289024830025935e18,
        2.067387036016302e18,
        6.840618869171588e17,
        1.12010133530295e17,
        8000723823592500.0,
        189740485935000.0,
        632468286450.0,
    ],
    &[
        -426916093353750.0,
        -4.624924344665625e16,
        -1.2764791191277125e18,
        -1.4041270310404837e19,
        -7.410670441602553e19,
        -2.0615137773912556e20,
        -3.171559657525009e20,
        -2.7486850365216742e20,
        -1.3339206794884596e20,
        -3.5103175776012095e19,
        -4.680423436801613e18,
        -2.774954606799375e17,
        -5549909213598750.0,
        -15811707161250.0,
    ],
    &[
        1.238056670725875e16,
        1.5599514051146025e18,
        5.069842066622458e19,
        6.66322100184666e20,
        4.275566809518273e21,
        1.477013988742676e22,
        2.8972197471490954e22,
        3.311108282456109e22,
        2.215520983114014e22,
        8.551133619036546e21,
        1.8323857755078313e21,
        2.0279368266489833e20,
        1.0139684133244916e19,
        1.733279339016225e17,
        426916093353750.0,
    ],
    &[
        -3.8379756792502125e17,
        -5.565064734912808e19,
        -2.1035944697970415e21,
        -3.2555628699239928e22,
        -2.4959315336083945e23,
        -1.0482912441155257e24,
        -2.553529953614742e24,
        -3.720857932410053e24,
        -3.283109940361811e24,
        -1.747152073525876e24,
        -5.4910493739384675e23,
        -9.766688609771979e22,
        -9.11557603578718e21,
        -3.8955453144389655e20,
        -5.756963518875318e18,
        -1.238056670725875e16,
    ],
    &[
        1.26653197415257e19,
        2.093999530598916e21,
        9.108897958105285e22,
        1.6396016324589512e24,
        1.4801959181921086e25,
        7.427892244018582e25,
        2.199798856882426e26,
        3.9805884076920094e26,
        4.478161958653511e26,
        3.142569795546323e26,
        1.36178024473674e26,
        3.5524702036610607e25,
        5.328705305491592e24,
        4.250819047115799e23,
        1.570499647949187e22,
        2.026451158644112e20,
        3.8379756792502125e17,
    ],
];
/// Tail of `Y'(h)` in `w = 1/h²` for `h < -4`, numerator.
const Y_TAIL_NUM: [f64; 6] = [
    -2.999999999999466,
    -175.56263323542206,
    -3473.5035445495632,
    -27805.745693864308,
    -83836.02146074198,
    -66818.24903261685,
];
/// Tail of `Y'(h)` in `w = 1/h²` for `h < -4`, denominator.
const Y_TAIL_DEN: [f64; 7] = [
    1.0,
    63.520877744831736,
    1440.4389037604337,
    14562.545638507034,
    66886.79416565168,
    125699.70380923909,
    69286.51867980375,
];
/// `Y'(h)` in `-h` for `-4 <= h <= -0.46875`, numerator.
const Y_MID_NUM: [f64; 8] = [
    1.0000000000594318,
    0.6191144987969411,
    0.22180844736576014,
    0.04565090035135299,
    0.0055455210077353795,
    0.00030717392274913903,
    4.2766597835908714e-8,
    -8.45924364065806e-10,
];
/// `Y'(h)` in `-h` for `-4 <= h <= -0.46875`, denominator.
const Y_MID_DEN: [f64; 8] = [
    1.0,
    1.8724286369589163,
    1.5685497236077652,
    0.7657648983658903,
    0.2367770140309464,
    0.04676254890319496,
    0.005529045357693659,
    0.00030822020417927147,
];

/// `b/vega` for `h << 0`, by the asymptotic expansion.
fn asymptotic(h: f64, t: f64) -> f64 {
    let e = (t / h) * (t / h);
    let r = (h + t) * (h - t);
    let q = (h / r) * (h / r);
    let distance = -h - t + TAU + 0.5;
    let dropped = ASYMPTOTIC_THRESHOLDS
        .iter()
        .take_while(|threshold| **threshold <= distance)
        .count();
    let sum = ASYMPTOTIC
        .iter()
        .rev()
        .skip(dropped)
        .fold(0.0, |sum, term| polynomial(term, e) + q * sum);
    (t / r) * sum
}

/// `Y'(h) = 1 + h·Φ(h)/φ(h)`.
fn y_prime(h: f64) -> f64 {
    if h < -4.0 {
        let w = 1.0 / (h * h);
        w * (1.0 + w * rational(&Y_TAIL_NUM, &Y_TAIL_DEN, w))
    } else if h <= -CODY_THRESHOLD {
        rational(&Y_MID_NUM, &Y_MID_DEN, -h)
    } else {
        1.0 + h * SQRT_PI_OVER_TWO * erfcx(-FRAC_1_SQRT_2 * h)
    }
}

/// `b/vega` for small `t`, by its Taylor expansion of order 13.
fn small_t(h: f64, t: f64) -> f64 {
    let a = y_prime(h);
    let g = h * h;
    let terms = [
        2.0 * a,
        (-1.0 + a * (3.0 + g)) / 3.0,
        (-7.0 - g + a * (15.0 + g * (10.0 + g))) / 60.0,
        (-57.0 + (-18.0 - g) * g + a * (105.0 + g * (105.0 + g * (21.0 + g)))) / 2520.0,
        (-561.0
            + g * (-285.0 + (-33.0 - g) * g)
            + a * (945.0 + g * (1260.0 + g * (378.0 + g * (36.0 + g)))))
            / 181440.0,
        (-6555.0
            + g * (-4680.0 + g * (-840.0 + (-52.0 - g) * g))
            + a * (10395.0 + g * (17325.0 + g * (6930.0 + g * (990.0 + g * (55.0 + g))))))
            / 19958400.0,
        (-89055.0
            + g * (-82845.0 + g * (-20370.0 + g * (-1926.0 + (-75.0 - g) * g)))
            + a * (135135.0
                + g * (270270.0 + g * (135135.0 + g * (25740.0 + g * (2145.0 + g * (78.0 + g)))))))
            / 3113510400.0,
    ];
    t * polynomial(&terms, t * t)
}

/// `b` through `erfc` and `erfcx`, each where it keeps its accuracy.
fn through_erfc(x: f64, h: f64, t: f64) -> f64 {
    let (q1, q2) = (-FRAC_1_SQRT_2 * (h + t), -FRAC_1_SQRT_2 * (h - t));
    let scale = exp(-0.5 * (h * h + t * t));
    let first = if q1 < CODY_THRESHOLD {
        exp(0.5 * x) * erfc(q1)
    } else {
        scale * erfcx(q1)
    };
    let second = if q2 < CODY_THRESHOLD {
        exp(-0.5 * x) * erfc(q2)
    } else {
        scale * erfcx(q2)
    };
    (0.5 * (first - second)).max(0.0)
}

/// `b/vega` from the expansion that covers `(x, s)`, if one does.
fn expansion(x: f64, s: f64) -> Option<f64> {
    let (h, t) = (x / s, 0.5 * s);
    if x < s * ETA && s * (t - (TAU + 0.5 + ETA)) + x < 0.0 {
        Some(asymptotic(h, t))
    } else if s * (s - 2.0 * TAU) - x / ETA < 0.0 {
        Some(small_t(h, t))
    } else {
        None
    }
}

/// `∂b/∂s`.
#[inline]
pub(super) fn vega(x: f64, s: f64) -> f64 {
    let (h, t) = (x / s, 0.5 * s);
    exp(-0.5 * (h * h + t * t)) / SQRT_TWO_PI
}

/// `1/vega`.
#[inline]
pub(super) fn inverse_vega(x: f64, s: f64) -> f64 {
    let (h, t) = (x / s, 0.5 * s);
    SQRT_TWO_PI * exp(0.5 * (h * h + t * t))
}

/// Logarithm of the vega.
#[inline]
pub(super) fn ln_vega(x: f64, s: f64) -> f64 {
    let (h, t) = (x / s, 0.5 * s);
    -HALF_LN_TWO_PI - 0.5 * (h * h + t * t)
}

/// Normalised Black price for `x < 0` and `s > 0`.
pub(super) fn price(x: f64, s: f64) -> f64 {
    match expansion(x, s) {
        Some(scaled) => scaled * vega(x, s),
        None => through_erfc(x, x / s, 0.5 * s),
    }
}

/// Normalised Black price over its vega, for `x < 0` and `s > 0`.
pub(super) fn price_over_vega(x: f64, s: f64) -> f64 {
    expansion(x, s).unwrap_or_else(|| through_erfc(x, x / s, 0.5 * s) * inverse_vega(x, s))
}

#[cfg(test)]
mod tests {
    //! References computed with mpmath at 60 digits or more.
    use super::*;

    /// `(x, s, b(x, s)/vega(x, s))`: every length of the asymptotic expansion, the
    /// three ranges of `Y'` in the small-`t` expansion, and every combination of
    /// `erfc` and `erfcx`.
    const PRICE_OVER_VEGA: [(f64, f64, f64); 45] = [
        (-21.493241433898515, 1.6, 0.008753006458422787),
        (-75.66637948093285, 5.0, 0.022138807413399703),
        (-1.3563275896186573, 0.1, 0.000534963709268361),
        (-22.901241433898516, 1.6, 0.007721506002811351),
        (-80.06637948093285, 5.0, 0.019743484086418413),
        (-1.4706775896186572, 0.1, 0.0004560797070911031),
        (-24.730841433898515, 1.6, 0.006631909695197561),
        (-85.78387948093285, 5.0, 0.017172172173307573),
        (-1.6232275896186572, 0.1, 0.00037528785178032024),
        (-27.171641433898515, 1.6, 0.005503085851197791),
        (-93.41137948093285, 5.0, 0.01445791482266292),
        (-1.8334775896186573, 0.1, 0.0002948599581058757),
        (-30.535641433898515, 1.6, 0.004364675744680952),
        (-103.92387948093285, 5.0, 0.011660433015083503),
        (-2.1358275896186574, 0.1, 0.00021778876152252785),
        (-35.37324143389852, 1.6, 0.0032578005862206514),
        (-119.04137948093286, 5.0, 0.008871267488724438),
        (-2.5957275896186576, 0.1, 0.00014776093290275356),
        (-42.73164143389852, 1.6, 0.0022357803805935156),
        (-142.03637948093285, 5.0, 0.006220864817378069),
        (-3.351427589618657, 0.1, 8.879426271211909e-5),
        (-54.82284143389851, 1.6, 0.001360084281672854),
        (-179.82137948093285, 5.0, 0.003875386807497241),
        (-4.739027589618657, 0.1, 4.4467506466624776e-5),
        (-77.02444143389852, 1.6, 0.0006897013461037286),
        (-249.20137948093284, 5.0, 0.002015470152499229),
        (-7.759877589618657, 0.1, 1.659870457934492e-5),
        (-125.3580414338985, 1.6, 0.0002605485471270121),
        (-400.24387948093283, 5.0, 0.0007806938183483778),
        (-12.401327589618656, 0.1, 6.500982746425411e-6),
        (-199.6212414338985, 1.6, 0.00010277337292482949),
        (-632.3163794809328, 5.0, 0.0003127010797290198),
        (-0.001, 0.1, 0.09883844747073903),
        (-1.0, 0.35, 0.032676871656611164),
        (-0.3, 0.3, 0.10372178726550958),
        (-0.05, 0.41, 0.357613389577209),
        (-1.0e-6, 0.4, 0.40537496626687936),
        (-3.9, 0.31, 0.0019229236612330887),
        (-0.1, 0.6, 0.503202947454377),
        (-1.0, 1.0, 0.360548818235729),
        (-10.0, 2.0, 0.0742747220166932),
        (-0.1, 3.0, 6.316657103673371),
        (-5.0, 6.0, 25.568065536558247),
        (-0.01, 12.0, 163764319.90273654),
        (-30.0, 9.0, 4.222510846763858),
    ];

    /// Asserts `actual` within a relative `tolerance` of `expected`.
    fn assert_close(actual: f64, expected: f64, tolerance: f64, case: &str) {
        assert!(
            (actual - expected).abs() <= tolerance * expected.abs(),
            "{case}: expected {expected:e}, got {actual:e}"
        );
    }

    #[test]
    fn test_price_over_vega_matches_reference_in_every_region() {
        for (x, s, expected) in PRICE_OVER_VEGA {
            let case = format!("x={x} s={s}");
            assert_close(price_over_vega(x, s), expected, 2e-14, &case);
            assert_close(price(x, s), expected * vega(x, s), 2e-14, &case);
        }
    }

    #[test]
    fn test_vega_forms_agree() {
        for (x, s) in [(-0.5, 0.3), (-2.0, 1.0), (-20.0, 4.0)] {
            let case = format!("x={x} s={s}");
            assert_close(vega(x, s) * inverse_vega(x, s), 1.0, 1e-14, &case);
            assert_close(exp(ln_vega(x, s)), vega(x, s), 1e-14, &case);
        }
    }
}
