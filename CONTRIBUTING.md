# Contributing

Pull requests, bug reports, and new model or platform fixes are welcome.

## Setup

You need a current stable Rust toolchain (Edition 2024). On macOS 14+, you also need Xcode Command Line Tools (`swiftc`, `sips`, `iconutil`) to compile the native AppKit wrapper.

## Running checks locally

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=4
cargo run --release --bin slipstream -- bench --suite all
```

On macOS, build the ad-hoc signed desktop app with:

```bash
bash scripts/build-macos-app.sh
```

Set `SLIPSTREAM_APPDATA_ROOT` if you want models, captures, and mission state stored in a custom directory.

## Adding a skill

Create `<appdata>/skills/<name>/SKILL.md` with `## Planning` and `## Verification` sections. The mission engine matches relevant skills against the user's goal at startup and passes the verification lines to the completion assessor.

## Before opening a PR

1. Make sure `cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings.
2. Run `cargo test --workspace -- --test-threads=4` and confirm all tests pass.
3. Keep personal paths, hostnames, API keys, and screenshots out of commits.
4. Keep single-step interactive latency low; put heavier verification work on the autonomous mission path.

Contributions are licensed under the [MIT License](LICENSE).
