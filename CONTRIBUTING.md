# Contributing to Celliary

Thank you for your interest. Bug reports, fixes, documentation and tests are all welcome.

## Before you start

- For a bug, open an issue with the version, what you ran, what happened and what you expected.
- For a larger change (a new block, a change to the journal, a new third-party tool), open an issue first, so the design can be agreed before you write the code.
- Report security problems privately, as [SECURITY.md](SECURITY.md) describes.

## Build

You need Rust 1.96 or newer from [rustup](https://rustup.rs).

```sh
cargo build
```

The panel is compiled to WebAssembly by `bash crates/celliary-ui/build.sh`. On its first run it adds the `wasm32-unknown-unknown` target, installs the matching `wasm-bindgen-cli`, and downloads MapLibre GL (with npm) and the Natural Earth outlines (with curl). The [README](README.md#try-it-on-one-machine) shows how to run a local demo comb.

## Checks

Every pull request must pass the same checks as CI:

```sh
cargo fmt --all --check
cargo clippy --workspace --exclude celliary-ui --all-targets -- -D warnings
cargo clippy -p celliary-ui --target wasm32-unknown-unknown -- -D warnings
cargo test --workspace --no-fail-fast
cargo deny check
```

Without `--no-fail-fast`, cargo stops at the first failing test binary and hides the rest.

Tests that need GreptimeDB, Envoy, Podman, OpenZiti, OpenBao or another real tool are marked `ignore`. [docs/operations.md](docs/operations.md#checks-against-real-tools) says how to run them, and [deploy/harness](deploy/harness/README.md) runs a whole comb of real agents in containers. If your change touches what such a test covers, run it and say so in the pull request.

## Conventions

- **English** everywhere: code, documents, commit messages.
- **No comments in code.** Names, types and tests carry the meaning; reasons belong in the documents under `docs/` and in commit messages.
- **HTTP endpoints** of the panel, the agent and the SDK come with their OpenAPI description (`crates/*/openapi/*.json`) and are covered by the route tests that compare the router with it.
- **The journal is shared across versions.** During upgrade waves and network splits, versions N and N−1 run together. A new action type must be safe for an older agent to store and pass on without understanding it; a change to the entry itself needs a new signing prefix. See [docs/specification.md](docs/specification.md).
- **Third-party tools are used as they are.** Celliary calls its tools (OpenZiti, Envoy, etcd, PostgreSQL with Patroni, OpenBao, GreptimeDB and others) and does not fork or patch them. Proposing a new tool starts with an issue.
- **No Kubernetes.** Celliary does not build on Kubernetes, now or later; [docs/whitepaper.md](docs/whitepaper.md) explains why.

## Pull requests

- Keep a pull request to one change, with tests for what it fixes or adds.
- Say in the description what changed, why, and how you checked it.
- Update the documents under `docs/` when behaviour, configuration or the panel changes.

## Licence of contributions

Celliary is licensed under the [Apache License, Version 2.0](LICENSE). Unless you state otherwise, any contribution you submit for inclusion is licensed under the same terms, as section 5 of the licence says, without additional terms or conditions.
