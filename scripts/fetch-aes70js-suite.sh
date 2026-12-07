#!/usr/bin/env bash
# Fetch the same AES70.js conformance oracle used by the OCA stack image.
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
suite=${AES70JS_SUITE:-"$root/.reference/aes70js-testsuite"}
pin=bb92bb16decea3d2c5eb090d9c5e69e0d8d23338

if [[ ! -e "$suite" ]]; then
  git clone --no-checkout https://github.com/DeutscheSoft/AES70.js.git "$suite"
  git -C "$suite" checkout --detach "$pin"
fi
if [[ ! -f "$suite/tests/device.js" || $(git -C "$suite" rev-parse --verify HEAD) != "$pin" ]]; then
  echo "Expected AES70.js at $pin in $suite. Choose a new destination with AES70JS_SUITE." >&2
  exit 1
fi
printf 'AES70.js %s at %s\n' "$pin" "$suite"
