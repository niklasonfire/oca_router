#!/usr/bin/env python3
"""Stage two release binaries with the licenses of their runtime graph."""

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
LINUX_TARGETS = ("x86_64-unknown-linux-gnu", "armv7-unknown-linux-gnueabihf", "aarch64-unknown-linux-gnu")
STACK_CRATES = {"oca-device", "oca-factory", "oca-net", "oca-classes", "oca-codec", "oca-core", "oca-types"}
NOTICE_NAME = re.compile(r"^(?:LICENSE|LICENCE|COPYING|COPYRIGHT|NOTICE)(?:$|[-_.])", re.I)


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True)


def runtime_packages(target):
    tree = output(
        "cargo", "tree", "--locked", "--target", target, "--package", "gateway",
        "--edges", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}",
        "--color", "never",
    )
    metadata = json.loads(output(
        "cargo", "metadata", "--locked", "--filter-platform", target, "--format-version", "1",
    ))
    packages = {}
    for package in metadata["packages"]:
        name = f"{package['name']} v{package['version']}"
        packages.setdefault(name, []).append(package)

    workspace = set(metadata["workspace_members"])
    selected = {}
    for line in tree.splitlines():
        # The display string can end in a source location and/or a repeated-node marker.
        name = " ".join(line.split()[:2])
        matches = packages.get(name, [])
        if len(matches) != 1:
            raise ValueError(f"cannot identify a unique locked package for {line!r}")
        package = matches[0]
        if package["id"] not in workspace:
            selected[name] = package
    return [selected[name] for name in sorted(selected)]


def copy_required(source, destination):
    if not source.is_file() or source.stat().st_size == 0:
        raise ValueError(f"missing or empty file: {source}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, destination)


def crate_notices(package, destination):
    crate = Path(package["manifest_path"]).parent.resolve()
    files = {path for path in crate.iterdir() if path.is_file() and NOTICE_NAME.match(path.name)}
    if package["license_file"]:
        license_file = crate / package["license_file"]
        if not license_file.is_file():
            raise ValueError(f"missing declared license file: {license_file}")
        files.add(license_file)
    if not files:
        raise ValueError(f"no packaged license or copyright notices for {package['id']}")
    for path in sorted(files):
        if not path.resolve().is_relative_to(crate):
            raise ValueError(f"notice lies outside crate: {path}")
        copy_required(path, destination / path.relative_to(crate))


def stage_release(target, binaries, destination):
    packages = runtime_packages(target)
    runtime = Path(output("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
    rustc = output("rustc", "--version").strip()
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists() or destination.is_symlink():
        raise ValueError(f"choose a new output directory: {destination}")

    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        stage = Path(temp) / "bundle"
        for name in ("ocagw", "ocagwd"):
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
    parser.add_argument("binaries", type=Path, help="directory containing ocagw and ocagwd")
    parser.add_argument("destination", type=Path, help="new directory to create for the release")
    args = parser.parse_args()
    stage_release(args.target, args.binaries, args.destination)


if __name__ == "__main__":
    main()
