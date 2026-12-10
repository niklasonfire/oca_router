#!/usr/bin/env python3
"""Stage license notices for the Linux FOH Debian package."""

from pathlib import Path
import shutil
import tempfile

from runtime_notices import ROOT, copy_required, crate_notices, output, runtime_packages


DESKTOP = ROOT / "ui/desktop"
SUPPLEMENTAL = {
    "alloc-stdlib-0.3.0": "https://github.com/dropbox/rust-alloc-no-stdlib/blob/0a81fd6928ea3b33c8cd484aa4575d50ffb98012/LICENSE",
    "dlopen2-0.8.2": "https://github.com/OpenByteDev/dlopen2/blob/cc80e4a0a90d499b677fdf7743699b4b3a43a989/LICENSE",
}


def main():
    rust = DESKTOP / "src-tauri"
    target = output("rustc", "--print", "host-tuple").strip()
    packages = runtime_packages(target, "oca-router-desktop", rust, ("tauri/custom-protocol",))
    output_dir = rust / "gen"
    output_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output_dir) as temporary:
        stage = Path(temporary) / "notices"
        rows = []
        for package in packages:
            folder = f"{package['name']}-{package['version']}"
            supplemental = DESKTOP / "licenses" / folder / "LICENSE" if folder in SUPPLEMENTAL else None
            crate_notices(package, stage / folder, supplemental)
            source = SUPPLEMENTAL.get(folder) or package["repository"] or f"https://crates.io/crates/{package['name']}/{package['version']}"
            license_expression = package["license"] or "Refer to the supplied license file"
            rows.append(f"- [{folder}]({source}) · {license_expression}")

        sysroot = Path(output("rustc", "--print", "sysroot").strip())
        copy_required(sysroot / "share/doc/rust/COPYRIGHT-library.html", stage / "rust/COPYRIGHT-library.html")
        for filename in ("LGPL-2.1.txt", "GPL-3.0.txt", "GCC-exception-3.1.txt"):
            copy_required(ROOT / "packaging/licenses" / filename, stage / "system" / filename)
        (stage / "README.md").write_text(
            "# OCA Router FOH desktop release notices\n\n"
            f"Target `{target}`. Cargo runtime dependencies are listed below. License and "
            "copyright notices are included in each dependency's directory.\n\n"
            + "\n".join(rows)
            + "\n\n## Toolchain and system libraries\n\n"
            "- [Rust standard-library notices](rust/COPYRIGHT-library.html).\n"
            "- The app uses the system-provided, dynamically linked glibc. "
            "See the [LGPL](system/LGPL-2.1.txt) and [glibc source](https://www.gnu.org/software/libc/).\n"
            "- For the system GCC runtime, see [GPLv3](system/GPL-3.0.txt), "
            "the [GCC Runtime Library Exception](system/GCC-exception-3.1.txt) "
            "and [GCC source](https://gcc.gnu.org/git.html).\n",
            encoding="utf-8",
        )
        destination = output_dir / "notices"
        if destination.exists():
            shutil.rmtree(destination)
        stage.rename(destination)


if __name__ == "__main__":
    main()
