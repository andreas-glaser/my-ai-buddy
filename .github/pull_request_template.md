## What and why

## Checks

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --all-targets --locked -- -D warnings`
- [ ] `cargo test --locked`
- [ ] Packaging tests, if `packaging/` changed: `python3 -m unittest discover -s packaging/linux -p 'test_*.py'`
- [ ] Docs updated if behavior, settings, or hotkeys changed
- [ ] No API keys, audio, transcripts, or answers are logged or committed
