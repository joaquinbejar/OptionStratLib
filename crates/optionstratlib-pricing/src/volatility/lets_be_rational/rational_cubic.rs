//! Shape-preserving rational cubic interpolation of Delbourgo and Gregory
//! (1985), *Shape preserving piecewise rational interpolation*, SIAM Journal on
//! Scientific and Statistical Computing 6.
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

use super::special::sqrt;

/// Control parameter from which the interpolant is a straight line.
const MAX_CONTROL: f64 = 2.0 / (f64::EPSILON * f64::EPSILON);

/// Smallest admissible control parameter, just above the pole at `-1`.
#[inline]
fn min_control() -> f64 {
    sqrt(f64::EPSILON) - 1.0
}

/// Zero or subnormal.
#[inline]
fn is_zero(x: f64) -> bool {
    x.abs() < f64::MIN_POSITIVE
}

/// An interval with the values and slopes at both ends.
#[derive(Debug, Clone, Copy)]
pub(super) struct Segment {
    /// Abscissae of the left and right ends.
    pub(super) x: (f64, f64),
    /// Values at both ends.
    pub(super) y: (f64, f64),
    /// Slopes at both ends.
    pub(super) slope: (f64, f64),
}

impl Segment {
    /// Interpolant at `x` for the control parameter `r`.
    pub(super) fn interpolate(&self, x: f64, r: f64) -> f64 {
        let h = self.x.1 - self.x.0;
        if h == 0.0 {
            return 0.5 * (self.y.0 + self.y.1);
        }
        let t = (x - self.x.0) / h;
        let u = 1.0 - t;
        if r >= MAX_CONTROL {
            return self.y.1 * t + self.y.0 * u;
        }
        (self.y.1 * t * t * t
            + (r * self.y.1 - h * self.slope.1) * t * t * u
            + (r * self.y.0 + h * self.slope.0) * t * u * u
            + self.y.0 * u * u * u)
            / (1.0 + (r - 3.0) * t * u)
    }

    /// Control parameter matching the second derivative `curvature` at the
    /// left end, limited to keep the shape.
    pub(super) fn control_at_left(&self, curvature: f64, prefer_shape: bool) -> f64 {
        self.control(curvature, self.secant() - self.slope.0, prefer_shape)
    }

    /// Control parameter matching the second derivative `curvature` at the
    /// right end, limited to keep the shape.
    pub(super) fn control_at_right(&self, curvature: f64, prefer_shape: bool) -> f64 {
        self.control(curvature, self.slope.1 - self.secant(), prefer_shape)
    }

    #[inline]
    fn secant(&self) -> f64 {
        (self.y.1 - self.y.0) / (self.x.1 - self.x.0)
    }

    fn control(&self, curvature: f64, denominator: f64, prefer_shape: bool) -> f64 {
        let numerator = 0.5 * (self.x.1 - self.x.0) * curvature + (self.slope.1 - self.slope.0);
        let fitted = if !is_zero(denominator) {
            numerator / denominator
        } else if numerator > 0.0 {
            MAX_CONTROL
        } else {
            min_control()
        };
        fitted.max(self.shape_control(prefer_shape))
    }

    /// Smallest control parameter that keeps monotonicity and convexity.
    fn shape_control(&self, prefer_shape: bool) -> f64 {
        let (left, right) = self.slope;
        let s = self.secant();
        let monotonic = left * s >= 0.0 && right * s >= 0.0;
        let curved = (left <= s && s <= right) || (left >= s && s >= right);
        let straight = if prefer_shape {
            MAX_CONTROL
        } else {
            min_control()
        };
        let mut control = min_control();
        if monotonic {
            control = control.max(if is_zero(s) {
                straight
            } else {
                (right + left) / s
            });
        }
        if curved {
            let (rise, to_right, to_left) = (right - left, right - s, s - left);
            control = control.max(if is_zero(to_left) || is_zero(to_right) {
                straight
            } else {
                (rise / to_right).abs().max((rise / to_left).abs())
            });
        } else if monotonic {
            control = control.max(straight);
        }
        control
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `x²` on `[1, 3]`.
    const PARABOLA: Segment = Segment {
        x: (1.0, 3.0),
        y: (1.0, 9.0),
        slope: (2.0, 6.0),
    };

    #[test]
    fn test_interpolate_reproduces_a_parabola_and_its_ends() {
        for control in [
            PARABOLA.control_at_left(2.0, true),
            PARABOLA.control_at_right(2.0, true),
        ] {
            for x in [1.0_f64, 1.3, 2.0, 2.9, 3.0] {
                let y = PARABOLA.interpolate(x, control);
                assert!((y - x * x).abs() < 1e-14, "x={x} control={control} y={y}");
            }
        }
    }

    #[test]
    fn test_interpolate_is_linear_at_the_largest_control() {
        assert_eq!(PARABOLA.interpolate(2.0, MAX_CONTROL), 5.0);
    }

    #[test]
    fn test_interpolate_empty_interval_returns_the_mean() {
        let segment = Segment {
            x: (1.0, 1.0),
            ..PARABOLA
        };
        assert_eq!(segment.interpolate(1.0, 0.0), 5.0);
    }

    #[test]
    fn test_control_of_a_straight_line_keeps_it_straight() {
        let line = Segment {
            x: (0.0, 1.0),
            y: (0.0, 1.0),
            slope: (1.0, 1.0),
        };
        assert_eq!(line.control_at_left(1.0, false), MAX_CONTROL);
        assert_eq!(line.control_at_left(0.0, true), MAX_CONTROL);
        let y = line.interpolate(0.25, line.control_at_right(0.0, false));
        assert!((y - 0.25).abs() < 1e-15, "{y}");
    }

    #[test]
    fn test_control_without_shape_to_keep_falls_back_to_the_fit() {
        // Slopes of opposite sign, both above the secant.
        let bent = Segment {
            x: (0.0, 1.0),
            y: (0.0, -1.0),
            slope: (1.0, 2.0),
        };
        assert_eq!(bent.control_at_left(4.0, true), min_control());
        assert_eq!(bent.control_at_right(4.0, true), 1.0);
    }
}
