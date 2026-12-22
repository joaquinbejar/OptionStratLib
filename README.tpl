<div style="text-align: center;">
<img src="https://raw.githubusercontent.com/joaquinbejar/OptionStratLib/refs/heads/main/doc/images/logo.png" alt="OptionStratLib" style="width: 100%; height: 100%;">
</div>

[![Dual License](https://img.shields.io/badge/license-MIT%20and%20Apache%202.0-blue)](https://github.com/joaquinbejar/OptionStratLib/blob/main/LICENSE)
[![Crates.io](https://img.shields.io/crates/v/optionstratlib.svg)](https://crates.io/crates/optionstratlib)
[![Downloads](https://img.shields.io/crates/d/optionstratlib.svg)](https://crates.io/crates/optionstratlib)
[![Stars](https://img.shields.io/github/stars/joaquinbejar/OptionStratLib.svg)](https://github.com/joaquinbejar/OptionStratLib/stargazers)
[![Issues](https://img.shields.io/github/issues/joaquinbejar/OptionStratLib.svg)](https://github.com/joaquinbejar/OptionStratLib/issues)
[![PRs](https://img.shields.io/github/issues-pr/joaquinbejar/OptionStratLib.svg)](https://github.com/joaquinbejar/OptionStratLib/pulls)
[![Build Status](https://img.shields.io/github/workflow/status/joaquinbejar/OptionStratLib/CI)](https://github.com/joaquinbejar/OptionStratLib/actions)
[![Coverage](https://img.shields.io/codecov/c/github/joaquinbejar/OptionStratLib)](https://codecov.io/gh/joaquinbejar/OptionStratLib)
[![Dependencies](https://img.shields.io/librariesio/github/joaquinbejar/OptionStratLib)](https://libraries.io/github/joaquinbejar/OptionStratLib)
[![Documentation](https://img.shields.io/badge/docs-latest-blue.svg)](https://docs.rs/optionstratlib)
[![Wiki](https://img.shields.io/badge/wiki-latest-blue.svg)](https://deepwiki.com/joaquinbejar/OptionStratLib)


{{readme}}


## Upgrading from 0.23

0.24 makes the wall clock optional, renames `iv_surface` to say what it computes,
and adds a calibrated implied volatility surface, SVI slices, static arbitrage
checks and settlement obligations. A build that sets
`default-features = false` must add the `clock` feature to keep reading the time.
The [0.24 migration
guide](https://github.com/joaquinbejar/OptionStratLib/blob/main/docs/migration-0.24.md)
lists what to change, and the [0.24 release
notes](https://github.com/joaquinbejar/OptionStratLib/blob/main/docs/release/0.24/RELEASE-NOTES.md)
summarise the release.

## Upgrading from 0.22

0.23 changes one area: PNG and SVG export under `static_export` are drawn
natively, with no browser, WebDriver or installed font, and `GraphError` is
`#[non_exhaustive]` with typed variants for data the export will not repair.
Every other API and result is unchanged. The [0.23 migration
guide](https://github.com/joaquinbejar/OptionStratLib/blob/main/docs/migration-0.23.md)
lists what to change, and the [0.23 release
notes](https://github.com/joaquinbejar/OptionStratLib/blob/main/docs/release/0.23/RELEASE-NOTES.md)
summarise the release.

## Upgrading from 0.21

0.22 splits the library into nine component crates behind this facade and
redesigns several APIs without keeping compatibility with 0.21. The [0.22
architecture and adoption
guide](https://github.com/joaquinbejar/OptionStratLib/blob/main/docs/migration-0.22.md)
explains the layers, facade versus component use, feature selection, and the
replacement workflow for each redesign, including serialized data that no
longer reads the same way.



## QuantStratum

OptionStratLib is maintained by [QuantStratum](https://quantstratum.com/en), which builds exchange and trading software. See its [open source projects](https://quantstratum.com/en/open-source).

- [Chainwalk](https://chainwalk.quantstratum.com): a browser simulator for multi-leg option positions. It takes its pricing, Greeks and strategy catalog from this library.

## Contribution and Contact

We welcome contributions to this project! If you would like to contribute, please follow these steps:

1. Fork the repository.
2. Create a new branch for your feature or bug fix.
3. Find the crate that owns what you are changing in the
   [public concept ownership map](https://github.com/joaquinbejar/OptionStratLib/blob/main/docs/ownership.md): put new code in the
   lowest layer that can own it, export it from its module's flat path, and
   update the map with the code (`make check-graph` checks both the layering
   and the map).
4. Make your changes and ensure that the project still builds and all tests pass.
5. Commit your changes and push your branch to your forked repository.
6. Submit a pull request to the main repository.

To build and test from source:

```bash
git clone https://github.com/joaquinbejar/OptionStratLib.git
cd OptionStratLib
cargo build --all-features
cargo test --all-features
```

Code must pass `cargo clippy` without warnings and be formatted with `cargo fmt`. Add tests
for new functionality, and update the documentation when the API changes.

If you have any questions, issues, or would like to provide feedback, please feel free to contact the project maintainer:


### **Contact Information**
- **Author**: Joaquín Béjar García
- **Email**: jb@taunais.com
- **Telegram**: [@joaquin_bejar](https://t.me/joaquin_bejar)
- **Repository**: <https://github.com/joaquinbejar/OptionStratLib>
- **Documentation**: <https://docs.rs/optionstratlib>

We appreciate your interest and look forward to your contributions!

## ✍️ License

Licensed under **MIT** license

<!-- related-projects:start -->
## Related projects

Repositories by the same author that this project depends on, and repositories that depend on it.

### Depends on

| Repository | Description |
|------------|-------------|
| [ExpirationDate](https://github.com/joaquinbejar/ExpirationDate) | Expiration date type and time-to-expiry calculations for every option. |
| [financial_types](https://github.com/joaquinbejar/financial_types) | Shared enums such as side, option style and asset class used across the API. |
| [option_type](https://github.com/joaquinbejar/option_type) | Classification of vanilla and exotic option contracts used by the pricing models. |
| [positive](https://github.com/joaquinbejar/positive) | The `Positive` decimal type used for prices, strikes, volatilities and quantities. |

### Used by

| Repository | Description |
|------------|-------------|
| [ChainView](https://github.com/joaquinbejar/ChainView) | Terminal UI for option chains, Greeks and volatility; uses OptionStratLib for pricing and Greeks. |
| [fauxchange](https://github.com/joaquinbejar/fauxchange) | Exchange-in-a-box options venue simulator; uses OptionStratLib for pricing, Greeks and price walks. |
| [IronCondor](https://github.com/joaquinbejar/IronCondor) | Options backtesting engine; uses OptionStratLib for strategy definitions and pricing. |
| [market-maker-rs](https://github.com/joaquinbejar/market-maker-rs) | Quantitative market making library; uses OptionStratLib for options pricing and Greeks. |
| [metalbook](https://github.com/joaquinbejar/metalbook) | Cash-settled gold and silver options on Solana; uses OptionStratLib as the off-chain pricing reference. |
| [optfix](https://github.com/joaquinbejar/optfix) | Fixed-point option pricing for Solana programs; uses OptionStratLib as its floating-point reference. |
| [Option-Chain-OrderBook](https://github.com/joaquinbejar/Option-Chain-OrderBook) | Option chain order book infrastructure; uses OptionStratLib for option contract types and pricing. |
| [Option-Chain-OrderBook-Backend](https://github.com/joaquinbejar/Option-Chain-OrderBook-Backend) | REST and WebSocket backend for option-chain-orderbook; uses OptionStratLib for option types and pricing. |
| [OptionChain-Simulator](https://github.com/joaquinbejar/OptionChain-Simulator) | RESTful option chain simulator; uses OptionStratLib to price and evolve the chains. |

<!-- related-projects:end -->
