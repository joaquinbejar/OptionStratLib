#!/usr/bin/env python3
"""Pin the dependency graph of the minimal market surface and of `synthetic`.

Roadmap M1-15 asks for cargo-tree fixtures that assert the expected
difference between the market surface without `synthetic` and with it. Each
surface gets its own fixture holding the whole graph, so a change that adds,
removes or re-parents a dependency shows up even when it lands on both
surfaces at once; the difference between the two is derived from them and
printed. Since #536 extracted `optionstratlib-simulation` that difference is
the edge to the simulation crate and its own graph, and that *is* the
assertion: enabling `synthetic` adds exactly that crate. When #537 moves the
generators behind market's own `synthetic` feature, the same fixtures carry
the new edge without the check having to change.

Normalisation, and what it costs:

* `--target all` resolves every target's dependencies, so the fixture is the
  same on macOS, Linux and Windows. Without it the graph is the host's and a
  developer machine and CI disagree.
* The graph is stored as a sorted `parent -> child` edge list plus one
  `package [features]` line per package, so a dependency that `synthetic`
  promotes from transitive to direct is a new edge, and a feature it turns on
  for a package both surfaces already share is a changed feature line. Either
  one fails the check.
* Nodes are package names without versions. `Cargo.lock` is not committed, so
  a version recorded here would be whatever the resolver picked that day and
  an unrelated upstream patch release would fail CI for every contributor.
  The cost is real: a version bump, and two versions of one package
  collapsing into one node, are invisible to this check. Pinning those needs
  a committed lockfile, which is a packaging decision, tracked in #616.

The `visualization`, `plotly`, `static_export` and `static_export,async`
surfaces also carry dependency assertions that do not depend on the
fixtures, so an `--update` run cannot record a regression (#544): no surface
below `plotly` resolves a Plotly, image-export, WebDriver or async-runtime
package or the visualization crate where it does not belong, `plotly`
resolves Plotly and neither the native renderer nor any export stack,
`static_export` resolves Plotly and the native renderer (#927) but no browser
exporter, HTTP client or font parser, and `tokio` comes only from the market
crate's `async` or Plotly's `wasm32` dependency (#928). No surface resolves a
zip below 9, build dependencies included (#919, #928).

Usage:
    check_feature_trees.py              compare against the fixtures
    check_feature_trees.py --update     rewrite the fixtures
    check_feature_trees.py --self-test  prove the dependency assertions
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# CI sets `CARGO_TERM_COLOR=always`, so `--color never` alone is not enough on
# every cargo version; the output is stripped as well, or a coloured `(*)`
# marker would be read as a package's feature list.
ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
FIXTURES = ROOT / "tests" / "fixtures" / "feature-trees"

# name -> the cargo feature flags that select the surface. `market` is a facade
# capability (ADR-0002), so the minimal market surface names it explicitly:
# `--no-default-features` alone builds no market at all.
SURFACES = {
    # The facade with no capability at all (#548): headless, and nothing
    # optional resolved.
    "none": ["--no-default-features"],
    # `schema` alone adds the derive crate to core and nothing else (#549).
    "schema": ["--no-default-features", "--features", "schema"],
    "pricing": ["--no-default-features", "--features", "pricing"],
    "simulation": ["--no-default-features", "--features", "simulation"],
    "minimal": ["--no-default-features", "--features", "market"],
    "io": ["--no-default-features", "--features", "io"],
    "async": ["--no-default-features", "--features", "async"],
    "analytics": ["--no-default-features", "--features", "analytics"],
    "strategies": ["--no-default-features", "--features", "strategies"],
    "synthetic": ["--no-default-features", "--features", "synthetic"],
    # `backtest` enables strategies and simulation and no market feature
    # beyond the minimal one: in particular not `synthetic` (#541).
    "backtest": ["--no-default-features", "--features", "backtest"],
    # `visualization` adds the chart crate on top of `backtest` and no Plotly,
    # image-export or async package: those come only with `plotly` and
    # `static_export` (#542).
    "visualization": ["--no-default-features", "--features", "visualization"],
    # `plotly` adds Plotly itself; `static_export` adds the image exporter, the
    # WebDriver client and the async runtime on top (#544).
    "plotly": ["--no-default-features", "--features", "plotly"],
    "static_export": ["--no-default-features", "--features", "static_export"],
    # Both: the native renderer and the market's async runtime, each from its
    # own feature (#833, #928).
    "static_export_async": ["--no-default-features", "--features", "static_export,async"],
    # The facade default: the headless full domain, every capability and no
    # rendering backend, async runtime or HTTP client (#549).
    "default": [],
}

# What each surface's graph must and must not resolve, whatever its fixture
# says. `EXPORT_STACK` is the image exporter and its WebDriver client,
# `RUNTIME` the async runtime and HTTP client under it, `VISUALIZATION_CRATE`
# the chart crate: all absent from every surface that does not ask for them.
# `plotly` may resolve `tokio` here, and only as a child of
# `wasm-bindgen-futures`: Plotly's own `wasm32` dependency names it, and
# `--target all` resolves that target too (`ONLY_VIA`). `check-graph`
# resolves the host and asserts `plotly` alone adds no `tokio` or `reqwest`
# there.
PLOTLY = {"plotly"}
# The browser exporter `static_export` used before #927 and its webdriver
# download stack; no surface resolves it any more.
EXPORT_STACK = {"plotly_static", "fantoccini", "webdriver", "webdriver-downloader"}
RUNTIME = {"tokio", "reqwest"}
VISUALIZATION_CRATE = {"optionstratlib-visualization"}
# The native renderer `static_export` brings since #927, and the font parsers
# it must not bring (`ttf-parser` is unmaintained, RUSTSEC-2026-0192).
NATIVE_EXPORT = {"plotters", "plotters-backend", "skrifa", "ab_glyph_rasterizer"}
FONT_PARSERS = {"ttf-parser", "owned_ttf_parser", "ab_glyph", "font-kit"}
HEADLESS = PLOTLY | EXPORT_STACK | RUNTIME | VISUALIZATION_CRATE | NATIVE_EXPORT
BACKEND_RULES: dict[str, tuple[set[str], set[str]]] = {
    "none": (set(), HEADLESS),
    "schema": (set(), HEADLESS),
    "pricing": (set(), HEADLESS),
    "simulation": (set(), HEADLESS),
    # `io` brings `zip` -> `time` -> `js-sys`, whose emscripten target adds an
    # optional `tokio` edge under `--target all` (`ONLY_VIA`).
    "io": (set(), PLOTLY | EXPORT_STACK | {"reqwest"} | VISUALIZATION_CRATE | NATIVE_EXPORT),
    "analytics": (set(), HEADLESS),
    "strategies": (set(), HEADLESS),
    # `async` is `tokio` in the market crate and nothing else: no HTTP client
    # or export stack.
    "async": ({"tokio"}, PLOTLY | EXPORT_STACK | {"reqwest"} | VISUALIZATION_CRATE | NATIVE_EXPORT),
    # Every capability and no backend: the visualization crate is in, Plotly,
    # the exporter and the async runtime are not (`js-sys` only for emscripten
    # under `--target all`, checked by `ONLY_VIA`).
    "default": (VISUALIZATION_CRATE, PLOTLY | EXPORT_STACK | {"reqwest"} | NATIVE_EXPORT),
    "minimal": (set(), HEADLESS),
    "synthetic": (set(), HEADLESS),
    "backtest": (set(), HEADLESS),
    "visualization": (VISUALIZATION_CRATE, PLOTLY | EXPORT_STACK | RUNTIME | NATIVE_EXPORT),
    "plotly": (VISUALIZATION_CRATE | PLOTLY, EXPORT_STACK | {"reqwest"} | NATIVE_EXPORT),
    # Plotly and the native renderer; no browser exporter, HTTP client or
    # font parser beyond skrifa. `tokio` only as Plotly's wasm dependency, as
    # under `plotly` (`ONLY_VIA`).
    "static_export": (
        VISUALIZATION_CRATE | PLOTLY | NATIVE_EXPORT,
        EXPORT_STACK | {"reqwest"} | FONT_PARSERS,
    ),
    # The two features side by side: `tokio` from the market crate's `async`
    # (and Plotly's wasm dependency), still no browser exporter or HTTP
    # client (`ONLY_VIA`).
    "static_export_async": (
        VISUALIZATION_CRATE | PLOTLY | NATIVE_EXPORT | {"tokio"},
        EXPORT_STACK | {"reqwest"} | FONT_PARSERS,
    ),
}

# The `optionstratlib-*` packages each surface resolves, exactly: a capability
# alone brings the layers below it and no unrelated component (ADR-0002
# section 2, #549).
CORE = {"optionstratlib-core"}
MATH = CORE | {"optionstratlib-math"}
PRICING = MATH | {"optionstratlib-pricing"}
MARKET = PRICING | {"optionstratlib-market"}
SIMULATION = PRICING | {"optionstratlib-simulation"}
ANALYTICS = MARKET | {"optionstratlib-analytics"}
STRATEGIES = ANALYTICS | {"optionstratlib-strategies"}
BACKTEST = STRATEGIES | SIMULATION | {"optionstratlib-backtest"}
EVERYTHING = BACKTEST | VISUALIZATION_CRATE
COMPONENTS: dict[str, set[str]] = {
    "none": CORE,
    "schema": CORE,
    "pricing": PRICING,
    "simulation": SIMULATION,
    "minimal": MARKET,
    "io": MARKET,
    "async": MARKET,
    "synthetic": MARKET | SIMULATION,
    "analytics": ANALYTICS,
    "strategies": STRATEGIES,
    "backtest": BACKTEST,
    "visualization": EVERYTHING,
    "plotly": EVERYTHING,
    "static_export": EVERYTHING,
    "static_export_async": EVERYTHING,
    "default": EVERYTHING,
}


# `utoipa` is declared by each component behind its own `schema` feature
# (ADR-0002 section 2): the surfaces with the facade's `schema` on have an
# edge to it from every component that has the feature, and no other surface
# resolves the package at all: `positive` and its siblings bring `utoipa`
# only behind their own `utoipa` feature since `expiration_date` 0.4.1
# (#628).
SCHEMA_SURFACES = {"schema", "default"}
NO_SCHEMA_COMPONENTS = {"optionstratlib-visualization"}


# Packages a surface tolerates only as a child of the named parents.
# `js-sys` (>= 0.3.108) declares a `cfg(all(target_os = "emscripten",
# wasm_bindgen_unstable_tokio))` dependency on `tokio`, which `--target all`
# surfaces on every feature set that resolves `js-sys` (via `zip` -> `time` or
# `plotly` -> `wasm-bindgen-futures`). Native host builds never resolve it.
ONLY_VIA: dict[str, dict[str, set[str]]] = {
    "io": {"tokio": {"js-sys"}},
    "default": {"tokio": {"js-sys"}},
    "plotly": {"tokio": {"wasm-bindgen-futures", "js-sys"}},
    "static_export": {"tokio": {"wasm-bindgen-futures", "js-sys"}},
    "async": {"tokio": {"optionstratlib-market", "js-sys"}},
    "static_export_async": {"tokio": {"optionstratlib-market", "wasm-bindgen-futures", "js-sys"}},
}


HEADER = """# Dependency graph of the `{surface}` facade surface, resolved with
# `cargo tree --target all -e no-dev`: a sorted `parent -> child` edge list
# over package names, then the features enabled on each package. Generated by
# `make feature-trees-update`; see scripts/check_feature_trees.py for why
# versions are not recorded.
"""


def edges(flags: list[str]) -> list[str]:
    """The edges and per-package features `cargo tree` resolves for a surface."""
    result = subprocess.run(
        [
            "cargo", "tree", "--color", "never", "--target", "all",
            "-e", "no-dev", "--prefix", "depth", "--format", "{p} {f}", *flags,
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        print(result.stderr, file=sys.stderr)
        raise SystemExit(f"cargo tree failed for {' '.join(flags)}")

    found: set[str] = set()
    features: dict[str, set[str]] = {}
    stack: list[str] = []
    for line in ANSI_RE.sub("", result.stdout).splitlines():
        line = line.rstrip()
        if not line or not line[0].isdigit():
            continue
        digits = len(line) - len(line.lstrip("0123456789"))
        depth = int(line[:digits])
        # `{p} {f}` gives "name v1.2.3 [(...)] [feat,feat]", where the
        # parenthesised field is a local path, `(proc-macro)` or `(*)` for an
        # already-shown subtree. Those are dropped, along with the version
        # (see the module docstring); whatever is left after the version is
        # the feature list. Dropping the path matters: for the root package
        # it is this checkout's absolute path.
        fields = [f for f in line[digits:].split() if not f.startswith("(")]
        name = fields[0]
        feats: set[str] = set()
        if len(fields) > 2:
            feats = {f for f in fields[2].split(",") if f}
        del stack[depth:]
        stack.append(name)
        if depth:
            found.add(f"{stack[depth - 1]} -> {name}")
        features.setdefault(name, set()).update(feats)
    graph = sorted(found)
    graph.append("")
    graph.extend(
        f"{name} [{','.join(sorted(feats))}]" for name, feats in sorted(features.items())
    )
    return graph


# The zip advisories RUSTSEC-2026-0367/0368/0369 affect zip below 9 (#919).
# They were waived for the `plotly_static` build-dependency copies that
# `static_export` brought until #927; since #928 nothing is waived, so no
# surface may resolve a zip below the fixed line (build dependencies
# included), and the zip `optionstratlib-market` depends on must be on it.
ZIP_FIXED_MAJOR = 9
ZIP_VERSION_RE = re.compile(r"^zip v(\d+)\.(\d+)\.(\d+)")


def zip_majors(lines: list[str]) -> list[int]:
    """The major version of every `zip vX.Y.Z` package line."""
    return [int(m.group(1)) for line in lines if (m := ZIP_VERSION_RE.match(line.strip()))]


def zip_violations(surface: str, resolved: list[str], market_direct: list[str]) -> list[str]:
    """A zip below the fixed line anywhere in the surface's graph or the market crate."""
    problems = []
    old = sorted({major for major in zip_majors(resolved) if major < ZIP_FIXED_MAJOR})
    if old:
        problems.append(f"{surface}: resolves zip {old} below {ZIP_FIXED_MAJOR}, which RUSTSEC-2026-0367/0368/0369 affect")
    old_market = [major for major in zip_majors(market_direct) if major < ZIP_FIXED_MAJOR]
    if old_market:
        problems.append(f"{surface}: optionstratlib-market depends on zip {old_market}, below {ZIP_FIXED_MAJOR}")
    return problems


def packages_with_versions(args: list[str]) -> list[str]:
    """`name vX.Y.Z` lines `cargo tree` resolves for the given arguments."""
    result = subprocess.run(
        ["cargo", "tree", "--color", "never", "--target", "all", "--prefix", "none", "--format", "{p}", *args],
        cwd=ROOT, capture_output=True, text=True, check=False,
    )
    if result.returncode != 0:
        print(result.stderr, file=sys.stderr)
        raise SystemExit(f"cargo tree failed for {' '.join(args)}")
    return ANSI_RE.sub("", result.stdout).splitlines()


def packages_of(graph: list[str]) -> set[str]:
    """The package names in a graph, from its `name [features]` lines."""
    return {line.split(" [")[0] for line in graph if line and " -> " not in line and not line.startswith("#")}


def backend_violations(surface: str, graph: list[str]) -> list[str]:
    """Packages a surface must resolve and does not, or must not and does."""
    required, forbidden = BACKEND_RULES.get(surface, (set(), set()))
    names = packages_of(graph)
    if surface in SCHEMA_SURFACES:
        required = required | {"utoipa"}
    else:
        forbidden = forbidden | {"utoipa"}
    problems = [f"{surface}: does not resolve {name}" for name in sorted(required - names)] + [
        f"{surface}: resolves {name}" for name in sorted(forbidden & names)
    ]
    components = {name for name in names if name.startswith("optionstratlib-")}
    expected = COMPONENTS.get(surface)
    if expected is not None:
        problems += [
            f"{surface}: does not resolve {name}" for name in sorted(expected - components - required)
        ]
        problems += [
            f"{surface}: resolves {name}, an unrelated component"
            for name in sorted(components - expected - forbidden)
        ]
    if expected is not None:
        derived = {line.split(" -> ")[0] for line in graph if line.endswith(" -> utoipa")}
        derived = {name for name in derived if name.startswith("optionstratlib-")}
        want = expected - NO_SCHEMA_COMPONENTS if surface in SCHEMA_SURFACES else set()
        problems += [f"{surface}: {name} lacks the schema derive crate" for name in sorted(want - derived)]
        problems += [f"{surface}: {name} resolves utoipa without schema" for name in sorted(derived - want)]
    for name, parents in sorted(ONLY_VIA.get(surface, {}).items()):
        incoming = {line.split(" -> ")[0] for line in graph if line.endswith(f" -> {name}")}
        problems += [f"{surface}: {parent} brings {name}" for parent in sorted(incoming - parents)]
    return problems


def self_test() -> int:
    """Prove the dependency assertions see a regression a regenerated fixture would hide."""
    def graph(*extra: str) -> list[str]:
        """Packages a case adds to its surface's expected components; `-name` removes one."""
        return [f"{name} []" if " -> " not in name else name for name in extra]

    cases = {
        "headless surface is clean": ("minimal", graph(), 0),
        "no-capability surface resolves the visualization crate": ("none", graph("optionstratlib-visualization"), 1),
        "headless surface resolves plotly": ("minimal", graph("plotly"), 1),
        "headless surface resolves the visualization crate": ("backtest", graph("optionstratlib-visualization"), 1),
        "headless surface resolves tokio": ("synthetic", graph("tokio"), 1),
        "pricing alone is clean": ("pricing", graph(), 0),
        "pricing alone resolves market": ("pricing", graph("optionstratlib-market"), 1),
        "pricing lost math": ("pricing", graph("-optionstratlib-math"), 1),
        "market alone resolves simulation": ("minimal", graph("optionstratlib-simulation"), 1),
        "market alone resolves a made-up component": ("io", graph("optionstratlib-extra"), 1),
        "simulation alone resolves market": ("simulation", graph("optionstratlib-market"), 1),
        "analytics alone resolves strategies": ("analytics", graph("optionstratlib-strategies"), 1),
        "no-capability surface resolves pricing": ("none", graph("optionstratlib-pricing"), 1),
        "schema alone is clean": ("schema", graph(), 0),
        "schema alone lost the package": ("schema", graph("-utoipa"), 1),
        "no-capability facade resolves utoipa": ("none", graph("utoipa"), 1),
        "pricing resolves utoipa without schema": ("pricing", graph("utoipa"), 1),
        "visualization resolves utoipa without schema": ("visualization", graph("utoipa"), 1),
        "static_export resolves utoipa without schema": (
            "static_export",
            graph("utoipa", "plotly", *sorted(NATIVE_EXPORT)),
            1,
        ),
        "schema alone resolves pricing": ("schema", graph("optionstratlib-pricing"), 1),
        "schema lost core's derive crate": ("schema", graph("-optionstratlib-core -> utoipa"), 1),
        "market without schema derives": ("minimal", graph("optionstratlib-market -> utoipa"), 1),
        "no-capability facade with a derive edge": ("none", graph("optionstratlib-core -> utoipa"), 1),
        "default lost a derive edge": ("default", graph("-optionstratlib-strategies -> utoipa"), 1),
        "default derives on every component": ("default", graph("optionstratlib-visualization -> utoipa"), 1),
        "async is clean": ("async", graph("tokio"), 0),
        "async lost tokio": ("async", graph(), 1),
        "async resolves reqwest": ("async", graph("tokio", "reqwest"), 1),
        "default is clean": ("default", graph(), 0),
        "default resolves the exporter": ("default", graph("plotly_static"), 1),
        "default resolves tokio through another parent": (
            "default",
            graph("tokio") + ["optionstratlib -> tokio"],
            1,
        ),
        "default may resolve tokio via js-sys for emscripten": (
            "default",
            graph("tokio", "js-sys") + ["js-sys -> tokio"],
            0,
        ),
        "visualization is clean": ("visualization", graph("optionstratlib-visualization"), 0),
        "visualization lost its crate": ("visualization", graph("-optionstratlib-visualization"), 1),
        "visualization resolves plotly": ("visualization", graph("optionstratlib-visualization", "plotly"), 1),
        "plotly is clean": ("plotly", graph("optionstratlib-visualization", "plotly"), 0),
        "plotly lost plotly": ("plotly", graph("optionstratlib-visualization"), 1),
        "plotly resolves the exporter": (
            "plotly",
            graph("optionstratlib-visualization", "plotly", "plotly_static", "fantoccini"),
            2,
        ),
        "plotly may resolve tokio for wasm": (
            "plotly",
            graph("optionstratlib-visualization", "plotly", "tokio", "wasm-bindgen-futures")
            + ["wasm-bindgen-futures -> tokio"],
            0,
        ),
        "plotly resolves tokio through another parent": (
            "plotly",
            graph("optionstratlib-visualization", "plotly", "tokio", "wasm-bindgen-futures")
            + ["wasm-bindgen-futures -> tokio", "plotly_x -> tokio"],
            1,
        ),
        "plotly resolves tokio through the facade": (
            "plotly",
            graph("optionstratlib-visualization", "plotly", "tokio") + ["optionstratlib -> tokio"],
            1,
        ),
        "plotly resolves reqwest": ("plotly", graph("optionstratlib-visualization", "plotly", "reqwest"), 1),
        "visualization resolves tokio": ("visualization", graph("optionstratlib-visualization", "tokio"), 1),
        "static_export is complete": (
            "static_export",
            graph("optionstratlib-visualization", "plotly", *sorted(NATIVE_EXPORT)),
            0,
        ),
        "static_export lost the native renderer": (
            "static_export",
            graph("optionstratlib-visualization", "plotly", "plotters"),
            len(NATIVE_EXPORT) - 1,
        ),
        "static_export brings back the browser exporter": (
            "static_export",
            graph("optionstratlib-visualization", "plotly", *sorted(NATIVE_EXPORT | EXPORT_STACK), "reqwest"),
            len(EXPORT_STACK) + 1,
        ),
        "static_export resolves ttf-parser": (
            "static_export",
            graph("optionstratlib-visualization", "plotly", *sorted(NATIVE_EXPORT), "ttf-parser", "ab_glyph"),
            2,
        ),
        "plotly resolves the native renderer": (
            "plotly",
            graph("optionstratlib-visualization", "plotly", "plotters"),
            1,
        ),
        "plotly resolves the native text stack": (
            "plotly",
            graph("optionstratlib-visualization", "plotly", "skrifa", "ab_glyph_rasterizer"),
            2,
        ),
        "visualization resolves the native renderer": (
            "visualization",
            graph("optionstratlib-visualization", "plotters", "skrifa"),
            2,
        ),
        "default resolves the native renderer": ("default", graph("plotters-backend"), 1),
        "async resolves the native renderer": (
            "async",
            graph("tokio", "plotters") + ["optionstratlib-market -> tokio"],
            1,
        ),
        "async resolves tokio outside the market crate": (
            "async",
            graph("tokio") + ["optionstratlib-market -> tokio", "optionstratlib -> tokio"],
            1,
        ),
        "static_export brings back the webdriver downloader": (
            "static_export",
            graph("optionstratlib-visualization", "plotly", *sorted(NATIVE_EXPORT), "webdriver-downloader"),
            1,
        ),
        "static_export,async is complete": (
            "static_export_async",
            graph("optionstratlib-visualization", "plotly", *sorted(NATIVE_EXPORT), "tokio")
            + ["optionstratlib-market -> tokio", "wasm-bindgen-futures -> tokio"],
            0,
        ),
        "static_export,async lost tokio": (
            "static_export_async",
            graph("optionstratlib-visualization", "plotly", *sorted(NATIVE_EXPORT)),
            1,
        ),
        "static_export,async lost the native renderer": (
            "static_export_async",
            graph("optionstratlib-visualization", "plotly", "tokio") + ["optionstratlib-market -> tokio"],
            len(NATIVE_EXPORT),
        ),
        "static_export,async gets tokio from the browser exporter": (
            "static_export_async",
            graph("optionstratlib-visualization", "plotly", *sorted(NATIVE_EXPORT), "tokio", "fantoccini")
            + ["optionstratlib-market -> tokio", "fantoccini -> tokio"],
            2,
        ),
        "static_export,async resolves reqwest": (
            "static_export_async",
            graph("optionstratlib-visualization", "plotly", *sorted(NATIVE_EXPORT), "tokio", "reqwest")
            + ["optionstratlib-market -> tokio"],
            1,
        ),
        "an edge is not a package": ("minimal", graph("optionstratlib -> plotly"), 0),
    }
    failures = 0
    for name, (surface, extra, expected) in cases.items():
        removed = {line[1:].removesuffix(" []") for line in extra if line.startswith("-")}
        components = [f"{c} []" for c in sorted(COMPONENTS.get(surface, set()) - removed)]
        derives = [
            f"{c} -> utoipa"
            for c in sorted(COMPONENTS.get(surface, set()) - NO_SCHEMA_COMPONENTS - removed)
            if surface in SCHEMA_SURFACES and f"-{c} -> utoipa" not in extra
        ]
        schema_package = ["utoipa []"] if surface in SCHEMA_SURFACES and "-utoipa []" not in extra else []
        case = components + derives + schema_package + [line for line in extra if not line.startswith("-")]
        got = len(backend_violations(surface, case))
        ok = got == expected
        failures += 0 if ok else 1
        print(f"self-test {'ok' if ok else 'FAIL'}: {name} (expected {expected}, got {got})")
    surfaces = set(SURFACES) == set(BACKEND_RULES)
    failures += 0 if surfaces else 1
    print(f"self-test {'ok' if surfaces else 'FAIL'}: every surface has a backend rule and the reverse")
    zip_cases = {
        "zip 9 everywhere is clean": ("default", ["zip v9.0.5"], ["zip v9.0.5"], 0),
        "zip 8 on a default surface fails": ("default", ["zip v8.6.0"], ["zip v8.6.0"], 2),
        "an old build-time zip under static_export fails": ("static_export", ["zip v4.6.1", "zip v9.0.5"], ["zip v9.0.5"], 1),
        "market on zip 8 under static_export fails twice": ("static_export", ["zip v8.6.0"], ["zip v8.6.0"], 2),
        "an old zip on the io surface fails": ("io", ["zip v0.6.6"], [], 1),
    }
    for name, (surface, resolved, market, expected) in zip_cases.items():
        got = len(zip_violations(surface, resolved, market))
        ok = got == expected
        failures += 0 if ok else 1
        print(f"self-test {'ok' if ok else 'FAIL'}: {name} (expected {expected}, got {got})")
    return 1 if failures else 0


def render(surface: str, graph: list[str]) -> str:
    return HEADER.format(surface=surface) + "\n".join(graph) + "\n"


def main() -> int:
    if "--self-test" in sys.argv:
        return self_test()
    update = "--update" in sys.argv
    FIXTURES.mkdir(parents=True, exist_ok=True)
    graphs = {name: edges(flags) for name, flags in SURFACES.items()}

    # Checked before any fixture is written, so `--update` cannot record a
    # graph that breaks the gate.
    problems = [problem for surface, graph in graphs.items() for problem in backend_violations(surface, graph)]
    # The zip `optionstratlib-market` names under `io`, the feature that
    # enables it, is the same on every surface.
    market = packages_with_versions(
        ["-e", "normal", "--depth", "1", "-p", "optionstratlib-market", "--features", "io"]
    )
    for surface, flags in SURFACES.items():
        resolved = packages_with_versions(["-e", "normal,build", *flags])
        problems += zip_violations(surface, resolved, market)
    for problem in problems:
        print(f"backend gate: {problem}", file=sys.stderr)
    if problems:
        return 1

    failures = 0
    for surface, graph in graphs.items():
        path = FIXTURES / f"{surface}.txt"
        rendered = render(surface, graph)
        if update:
            path.write_text(rendered)
            print(f"updated {path.relative_to(ROOT)} ({len(graph)} lines)")
            continue
        if not path.exists():
            print(f"missing fixture {path.relative_to(ROOT)}; run 'make feature-trees-update'", file=sys.stderr)
            failures += 1
            continue
        if path.read_text() != rendered:
            expected = set(path.read_text().splitlines())
            print(f"the {surface!r} surface's dependency graph drifted:", file=sys.stderr)
            for line in sorted(set(graph) - expected):
                print(f"  + {line}", file=sys.stderr)
            for line in sorted(expected - set(graph) - {""} ):
                if not line.startswith("#"):
                    print(f"  - {line}", file=sys.stderr)
            print("If this is intentional, run 'make feature-trees-update' and commit the diff.", file=sys.stderr)
            failures += 1

    if update:
        return 0
    if failures:
        return 1

    added = sorted(set(graphs["synthetic"]) - set(graphs["minimal"]))
    removed = sorted(set(graphs["minimal"]) - set(graphs["synthetic"]))
    detail = "nothing (the feature gates source, not crates)"
    if added or removed:
        detail = f"{len(added)} line(s) added, {len(removed)} removed: " + ", ".join(added + removed)
    print(
        f"OK: all {len(graphs)} surface dependency graphs match their fixtures "
        f"({len(graphs['minimal'])} lines); `synthetic` changes {detail}"
    )
    print("OK: Plotly, the export stack and the visualization crate appear only on the surfaces that ask for them")
    return 0


if __name__ == "__main__":
    sys.exit(main())
