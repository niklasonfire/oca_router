#!/usr/bin/env python3
"""Stage Gateway release binaries with the licenses of their runtime graph."""

import argparse
from pathlib import Path
import tempfile

from runtime_notices import copy_required, crate_notices, output, runtime_packages


ROOT = Path(__file__).resolve().parents[1]
LINUX_TARGETS = ("x86_64-unknown-linux-gnu", "armv7-unknown-linux-gnueabihf", "aarch64-unknown-linux-gnu")
STACK_CRATES = {"oca-device", "oca-factory", "oca-net", "oca-classes", "oca-codec", "oca-core", "oca-types"}


def stage_release(target, binaries, destination):
    packages = runtime_packages(target, "gateway")
    runtime = Path(output("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
    rustc = output("rustc", "--version").strip()
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists() or destination.is_symlink():
        raise ValueError(f"choose a new output directory: {destination}")

    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        stage = Path(temp) / "bundle"
        for name in ("ocagw", "ocagwd", "ocagw-manager"):
            copy_required(binaries / name, stage / name)
        copy_required(ROOT / "LICENSE", stage / "LICENSE")

        notices = stage / "third-party"
        copy_required(ROOT / "ui/dist/LICENSE-PREACT.txt", notices / "preact/LICENSE")
        stack_roots = set()
        rows = []
        for package in packages:
            name = package["name"]
            version = package["version"]
            license_expression = package["license"] or "Refer to the supplied license file"
            source = package["source"] or ""
            manifest = Path(package["manifest_path"])
            if name in STACK_CRATES and not source.startswith("registry+"):
                stack_roots.add(manifest.parents[2])
                pinned = f" ({source.rsplit('#', 1)[1]})" if "#" in source else ""
                rows.append(f"- {name} {version}{pinned} — {license_expression}, [Stack notices](third-party/oca-stack/)")
                continue
            folder = f"{name}-{version}"
            crate_notices(package, notices / folder)
            rows.append(f"- {name} {version} — {license_expression}, [notices](third-party/{folder}/)")

        if len(stack_roots) != 1:
            raise ValueError("the runtime must use exactly one OCA Stack source tree")
        stack_root = stack_roots.pop()
        copy_required(stack_root / "LICENSE", notices / "oca-stack/LICENSE")
        copy_required(stack_root / "docs/spec/LICENSE.AES70py", notices / "oca-stack/LICENSE.AES70py")
        copy_required(runtime / "COPYRIGHT-library.html", notices / "rust/COPYRIGHT-library.html")
        for name in ("LGPL-2.1.txt", "GPL-3.0.txt", "GCC-exception-3.1.txt"):
            copy_required(ROOT / "packaging/licenses" / name, notices / "system" / name)

        (stage / "THIRD_PARTY_NOTICES.md").write_text(
            "# OCA Router release notices\n\n"
            f"Target `{target}` built with `{rustc}`. The [project license](LICENSE) is MIT.\n\n"
            "## Rust runtime dependencies\n\n"
            "The archive includes the license and copyright files supplied by these locked "
            "dependencies. The license expressions describe each dependency's own terms, "
            "including any additional obligations joined by `AND`.\n\n"
            + "\n".join(rows)
            + "\n\n## WebUI runtime\n\n"
            "- [Preact](https://github.com/preactjs/preact) — MIT. "
            "[Bundled license](third-party/preact/LICENSE).\n"
            "\n## Toolchain and system libraries\n\n"
            "- [Rust standard-library copyright and licenses](third-party/rust/COPYRIGHT-library.html).\n"
            "- The executables use the system-provided, dynamically linked glibc. "
            "A compatible modified library can be used to debug its modifications. "
            "See the [LGPL terms](third-party/system/LGPL-2.1.txt) and "
            "[glibc source](https://www.gnu.org/software/libc/).\n"
            "- The system provides the dynamically linked GCC runtime where needed. "
            "See the [GCC Runtime Library Exception](third-party/system/GCC-exception-3.1.txt), "
            "[GPLv3](third-party/system/GPL-3.0.txt) and "
            "[GCC source](https://gcc.gnu.org/git.html).\n",
            encoding="utf-8",
        )
        stage.rename(destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=LINUX_TARGETS, help="Cargo build target")
    parser.add_argument("binaries", type=Path, help="directory containing ocagw, ocagwd, and ocagw-manager")
    parser.add_argument("destination", type=Path, help="new directory to create for the release")
    args = parser.parse_args()
    stage_release(args.target, args.binaries, args.destination)


if __name__ == "__main__":
    main()
