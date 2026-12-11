## What and why

## How it was checked

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --workspace --exclude celliary-ui --all-targets -- -D warnings`
- [ ] `cargo clippy -p celliary-ui --target wasm32-unknown-unknown -- -D warnings`
- [ ] `cargo test --workspace --no-fail-fast`
- [ ] Ignored tests against real tools, if this change touches what they cover:
- [ ] Documents under `docs/` updated, if behaviour or configuration changed
