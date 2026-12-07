# Third-party notices

## OCA Stack

The Router links to OCA Stack at the revision pinned in `Cargo.lock`.
See [OCA Stack](https://github.com/niklasonfire/oca_rust_opus) at that revision
for its license and the retained AES70py notice for legacy model aliases.

## Controller testing

The optional [JavaScript controller test](tests/controller/proxy-devices.test.js)
is licensed under [GPL-2.0-only](LICENSES/GPL-2.0-only.txt). It loads the
[AES70.js](https://github.com/DeutscheSoft/AES70.js#license) library from its
own npm package. The TCP conformance script fetches and runs a separate
AES70.js checkout. Both downloads carry their own GPL version 2 terms.
The test lockfile lists the other Node dependencies and pins their versions.
The Rust gateway communicates with the test controller over OCP.1.

## Interfaces and release artifacts

The Router implements published AES70, CODA and Allen & Heath interfaces.
Protocol references are listed in the [command reference](docs/gateway-reference.md),
[LINUS6.4 command matrix](docs/linus64-command-matrix.md) and
[SQ research notes](docs/research/allenheath-sq.md). Those sources retain
their publishers' rights.

Cargo dependencies retain their upstream licenses. Keep the notices supplied
with a binary archive together with the executables when redistributing it.
