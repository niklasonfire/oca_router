"""Collect notices for the normal dependencies of a locked Rust binary."""

import json
from pathlib import Path
import re
import shutil
import subprocess


ROOT = Path(__file__).resolve().parents[1]
NOTICE_NAME = re.compile(r"^(?:LICENSE|LICENCE|COPYING|COPYRIGHT|NOTICE)(?:$|[-_.])", re.I)


def output(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True)


def runtime_packages(target, package_name, workspace=ROOT, features=()):
    feature_args = ("--features", ",".join(features)) if features else ()
    tree = output(
        "cargo", "tree", "--locked", "--target", target, "--package", package_name, *feature_args,
        "--edges", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}",
        "--color", "never", cwd=workspace,
    )
    metadata = json.loads(output(
        "cargo", "metadata", "--locked", "--filter-platform", target, "--format-version", "1", *feature_args, cwd=workspace,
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


def crate_notices(package, destination, supplemental=None):
    crate = Path(package["manifest_path"]).parent.resolve()
    files = {path for path in crate.iterdir() if path.is_file() and NOTICE_NAME.match(path.name)}
    if package["license_file"]:
        license_file = crate / package["license_file"]
        if not license_file.is_file():
            raise ValueError(f"missing declared license file: {license_file}")
        files.add(license_file)
    if not files:
        if supplemental is not None:
            copy_required(supplemental, destination / supplemental.name)
            return
        raise ValueError(f"no packaged license or copyright notices for {package['id']}")
    for path in sorted(files):
        if not path.resolve().is_relative_to(crate):
            raise ValueError(f"notice lies outside crate: {path}")
        copy_required(path, destination / path.relative_to(crate))
