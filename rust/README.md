# Standalone Rust KDM6 and KDM6AD

The Rust crate provides a column microphysics forward calculation and local
first-order JVPs and VJPs for state and forcing. It uses the Rust standard
library. The CLI, library, tests and synthetic audit build offline with Cargo.

## Build and run

Run these commands from the repository root:

```sh
cargo test --manifest-path rust/Cargo.toml --release --offline --locked
cargo run --manifest-path rust/Cargo.toml --release --offline --locked -- --precision f32 --mode value
cargo run --manifest-path rust/Cargo.toml --release --offline --locked -- --precision f64 --mode jvp
cargo run --manifest-path rust/Cargo.toml --release --offline --locked -- --precision f64 --mode vjp
```

The CLI defaults to a three-layer column. To supply another column, pass
`--input FILE` with one bottom-first layer per line and these fields:

```text
th qv qc qr qi qs qg nccn nc ni nr bg rho pii p delz
```

Use `--dt` for the step length in seconds. Set the surface and number
thresholds through `--surface land|sea`, `--ncmin-land` and `--ncmin-sea`.
A seed file uses `FIELD LEVEL WEIGHT` with one-based levels.

## Numerical and library interfaces

The KDM tape selects f32 or f64 for the primal, local coefficients and JVP/VJP
accumulation. A value-only tape skips recording. Recorded derivatives follow
the active process branches and substeps.

- `--sedimentation legacy` is the default research comparison mode. Its
  limitations include an inconsistent ice fall-speed handoff and an
  unpaired arrival limiter.
- `--sedimentation paired` uses equal departure and arrival transfers at
  each interface and normalizes the first ice fall speed by layer thickness.
  The paired option `--number-coordinate dry-mass` changes sedimentation's
  number weighting. Its interaction with volume-number diagnostics is a
  known audit finding.
- The [C ABI header](include/kdm6ad_rust.h) defines the versioned symbols and
  Fortran-order packed buffers. The KDM ABI takes 12 state and four forcing
  fields and returns state, optional derivatives and precipitation.
  Binary32 results are represented as widened doubles at the ABI boundary.
- The f64 optics ABI constructs native pressure, temperature, vapor and
  cloud profile fields and supports a local pullback through an externally
  supplied observation Jacobian. Observation ingest, radiative-transfer
  execution and the host model use separate integration software and inputs.

## Independent audit

```sh
cargo run --manifest-path rust/Cargo.toml --release --offline --locked --example independent_audit
```

The synthetic audit uses the Rust forward and derivative APIs. It checks
Legacy ice export against the available mass, the paired water ledger through
a mixed-phase step, the saturated-cloud derivative against finite differences,
and rain export under equivalent number-coordinate representations. It prints
the discrepancies for review.

| Open finding | Observed behavior |
| --- | --- |
| Legacy ice flux | A cold column can export more ice than its initial inventory. |
| Paired water budget | Sequential donor limiting followed by positivity clipping can create water under mixed-phase conditions. |
| Saturated-cloud derivative | At exact saturation with cloud present, the saturation branch drops a derivative supported by both nearby directions. |
| Number coordinates | The same physical rain number can give different precipitation when expressed per volume and per dry mass. |

The [water-residual tracer](tools/trace_water_residual.py) uses Python's
standard library and isolated offline Rust builds to attribute a synthetic
column's residual by stage. It checks the traced state against the original
CLI result. Run it with `python3 rust/tools/trace_water_residual.py`.

Tests also cover analytic transport and derivative cases, ABI contracts and
archived synthetic Python-oracle fixtures. Those fixtures are ordinary text
inputs and expected values. This package is a research port. Its independent
checks describe column behavior, with operational host integration and
observational verification as separate validation scopes.
