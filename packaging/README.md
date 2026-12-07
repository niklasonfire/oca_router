# Router binary packages

CI uploads one archive per Linux ARM target. Each archive contains
`ocagw` and `ocagwd` at its root, the project `LICENSE` and a
`THIRD_PARTY_NOTICES.md` index to the included third-party license files.
Keep the notices together with the executables when redistributing them.

To prepare a package locally, use the same Rust toolchain as the binaries
and run the release staging script against a fresh destination directory.
For example:

```sh
export RUSTUP_TOOLCHAIN=1.93.0
target=aarch64-unknown-linux-gnu
cargo build --locked --release --target "$target" -p gateway --bins
python3 scripts/package-gateway.py "$target" \
  "target/$target/release" "target/$target/package"
```

The staging script also supports `armv7-unknown-linux-gnueabihf` and
`x86_64-unknown-linux-gnu`. Its third-party files come from the locked
Cargo runtime dependencies, the Rust standard library, and the Stack
repository at the resolved revision. System glibc and GCC libraries
are supplied by the target operating system. The package includes
their license terms for reference.
