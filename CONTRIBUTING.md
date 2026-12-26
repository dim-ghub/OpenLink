# Contributing to OpenLink

Thanks for your interest in OpenLink. Bug reports, hardware test results, code and documentation are all
welcome.

## Reporting issues

Include your headset model and firmware version, distribution, GPU and driver, and SteamVR version. Add
the output of the failing command, run with `--log-level debug`.

Never post any of the following, in issues, pull requests or anywhere else in the repository:

- private keys, certificates or pairing codes;
- packet captures;
- headset serial numbers, IP addresses, Wi-Fi network names or host names;
- personal names, emails or home-directory paths.

## Development

### Building

See [Building and testing](README.md#building-and-testing) in the README. Every pull request must pass:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cmake --build build/driver && ctest --test-dir build/driver
bash scripts/privacy-scan.sh
```

### Code guidelines

- `unsafe` Rust is not allowed anywhere in the workspace.
- `openlink-proto` and `openlink-tls` stay free of I/O: no sockets, files, clocks or logging. Callers
  provide input, time and randomness.
- Logs go to stderr only, at the verbosity the user chooses. Error messages may include sizes and field
  names, but never payload bytes. Types that hold secrets must not print them in their `Debug` output.
- Pairing credentials are kept in the Secret Service. If it is unavailable, fail with a clear message
  rather than falling back silently.
- Tests must be deterministic. Use fakes for the network and the clock; never depend on a live device or
  a recorded capture.
- Comments explain intent and constraints, not history. Keep them short.

### Protocol work

Every protocol module states where its layout comes from and how far it has been verified. If a change
is based on observation rather than a specification, say so in the module documentation and in the pull
request.

### Hardware testing

CI cannot exercise a headset, a GPU or SteamVR. In the pull request, state what you tested by hand and on
what hardware. Never claim a frame rate, bit rate or latency figure without having measured it.

## Commits

Keep commits focused, with a message that explains what changed and why. Use your GitHub `noreply`
address as the commit email if you don't want your personal address published.

## License

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
