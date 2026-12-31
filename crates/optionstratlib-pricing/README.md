# optionstratlib-pricing

Option pricing models, Greeks and implied volatility of
[OptionStratLib](https://github.com/joaquinbejar/OptionStratLib), on the core
domain types. The crate depends only on `optionstratlib-core`,
`optionstratlib-math` and general numeric crates: no option chain, simulation
engine, strategy, plotting, I/O or async runtime.

| Module       | Contents                                                                 |
|--------------|--------------------------------------------------------------------------|
| `pricing`    | Black-Scholes, Black-76, Garman-Kohlhagen, binomial, Monte Carlo over supplied paths, telegraph, American and exotic kernels; `OptionPricing`; `price_option_with`; `Profit`; solver defaults |
| `greeks`     | First and higher-order Greeks, `Greeks`, model-specific and numerical Greeks, Greeks of the leg types |
| `volatility` | Implied-volatility solvers, volatility models and traits, raw SVI slices and their calibration, butterfly and calendar checks on a grid, a surface calibrated from quotes |
| `error`      | `PricingError`, `GreeksError`, `VolatilityError`, `SviError`, `StaticArbitrageError`, `ImpliedVolatilitySurfaceError` |

Prices, premia and Greeks cross the public boundary as `rust_decimal::Decimal`
or `Positive`; `f64` stays inside the numerical kernels.

For European calls and puts, `volatility::implied_volatility_jaeckel` applies
Peter Jäckel's *Let's Be Rational* to the observed premium of one long unit,
using the spot contract's rate and dividend yield.
`volatility::black_forward_implied_volatility_jaeckel` takes an undiscounted
forward premium and time to expiry in years. Both return annualized volatility
as a fraction (`0.25` means 25%). The solver is a Rust port of Jäckel's reference
implementation, in `volatility/lets_be_rational`, with no extra dependency.

## European IV accuracy and timing

The `jaeckel_iv` integration test checks all six public entry points against 672
independently priced European calls and puts. It also checks the 50-strike
benchmark chain, a deep-in-the-money call and put and a 600% IV. A premium only
`1e-16` above intrinsic value is checked on the entry points that can resolve it.

| Public entry point | One call at spot ATM | 50 strikes, sequential |
| --- | ---: | ---: |
| `OptionPricing::calculate_implied_volatility` (Newton) | 33.92 µs | 4.271 ms |
| `implied_volatility` (Newton) | 34.10 µs | 4.293 ms |
| `calculate_iv` (zero-rate Newton wrapper) | 29.10 µs | 3.770 ms |
| `implied_volatility_jaeckel` (spot) | pending | pending |
| `black_forward_implied_volatility` (bisection) | 2.410 µs | 146.98 µs |
| `black_forward_implied_volatility_jaeckel` (forward) | pending | pending |

The fixture has spot 100, 30 days to expiry, a 5% rate, zero dividends and 25%
volatility. The single call has strike 100. The chain covers strikes 80 through
129. Forward quotes are prepared before timing. `calculate_iv` receives the
undiscounted premium and the forward as its zero-rate underlying.

The two Jäckel rows are being measured again with the in-house solver. The rest
are Criterion 0.8.2 point estimates from 40 samples on one pinned AMD
Ryzen 9 5900X core, using rustc 1.100.1, the optimized bench profile, default
pricing features and `-C target-cpu=native`. To reproduce the checks from the
workspace root, run

```sh
cargo test -p optionstratlib-pricing --test jaeckel_iv
cargo bench -p optionstratlib-pricing --bench volatility -- \
  'volatility/implied/.*(/atm|_chain/50)$' --sample-size 40 --warm-up-time 2 --measurement-time 5
```

## Place in the workspace

- **Depends on** `optionstratlib-core` and `optionstratlib-math`.
- **Must not depend on** `optionstratlib-simulation`, `-market`, `-analytics`,
  `-strategies`, `-backtest` and `-visualization`; `make check-graph` enforces
  the layering (ADR-0001 D9).
- **In the facade:** `optionstratlib::{pricing, greeks, volatility}` and the
  pricing errors in `optionstratlib::error`, under the facade feature
  `pricing`. The facade paths are the same types as the paths here; the
  [ownership
  map](https://github.com/joaquinbejar/OptionStratLib/blob/main/docs/ownership.md)
  lists every one with its feature.

Moving from 0.21? The [0.22 architecture and adoption
guide](https://github.com/joaquinbejar/OptionStratLib/blob/main/docs/migration-0.22.md)
maps each redesign to its replacement workflow; 0.22 keeps no
compatibility with 0.21.

## Minimal example

```rust
use optionstratlib_pricing::error::PricingError;
use optionstratlib_core::model::{ExpirationDate, OptionStyle, OptionType, Options, Positive, Side};
use optionstratlib_core::pos_or_panic;
use optionstratlib_pricing::pricing::black_scholes;
use rust_decimal_macros::dec;

fn main() -> Result<(), PricingError> {
    // Hull's worked example: S = 42, K = 40, r = 10%, sigma = 20%, T = 0.5.
    let call = Options::new(
        OptionType::European,
        Side::Long,
        "XYZ".to_string(),
        pos_or_panic!(40.0),
        ExpirationDate::Days(pos_or_panic!(182.5)),
        pos_or_panic!(0.2),
        Positive::ONE,
        pos_or_panic!(42.0),
        dec!(0.10),
        OptionStyle::Call,
        Positive::ZERO,
        None,
    );
    let price = black_scholes(&call)?;
    assert!((price - dec!(4.76)).abs() < dec!(0.01));
    Ok(())
}
```

## Runnable example

A runnable program that depends on this crate directly, with the smallest
dependency set and no facade, is [`osl-example-direct-pricing`](https://github.com/joaquinbejar/OptionStratLib/tree/main/examples/direct/pricing); `make tree-example-direct-pricing`
asserts its resolved graph.

## Features

| Feature  | Default | Effect                                                              |
|----------|---------|---------------------------------------------------------------------|
| `clock`  | yes     | The wall clock, forwarded to the crates below. See the `clock` feature of `optionstratlib-core` |
| `schema` | no      | Derives `utoipa::ToSchema` on pricing types and enables `schema` in core and math |

## License

MIT
