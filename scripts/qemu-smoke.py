#!/usr/bin/env python3
"""Verify that the ARM Gateway and CLI can scan a Native Simulator on loopback."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import tempfile


TARGETS = {
    "armv7-unknown-linux-gnueabihf": ("qemu-arm", "cortex-a7", "arm-linux-gnueabihf"),
    "aarch64-unknown-linux-gnu": ("qemu-aarch64", "cortex-a72", "aarch64-linux-gnu"),
}
MODEL = "LINUS14"
MAC = "02:36:84:51:12:34"
TIMEOUT = 10


@contextmanager
def start_server(command, announcement):
    with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE) as process:
        try:
            if not select.select([process.stdout], [], [], TIMEOUT)[0]:
                raise RuntimeError(f"{command[0]} did not start within {TIMEOUT} seconds")
            # Each server writes its loopback endpoint as a single short line once bound.
            line = os.read(process.stdout.fileno(), 4096).decode().strip()
            if not line.startswith(announcement + "127.0.0.1:"):
                raise RuntimeError(f"Expected {announcement!r} from {command}, got {line!r}")
            yield line.removeprefix(announcement)
        finally:
            process.terminate()
            try:
                process.wait(timeout=TIMEOUT)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("--sysroot", type=Path, help="override the QEMU guest library directory")
    parser.add_argument(
        "--target-dir", type=Path, default=Path("target"), help="Cargo output directory"
    )
    args = parser.parse_args()

    qemu_name, cpu, gnu_target = TARGETS[args.target]
    qemu = shutil.which(f"{qemu_name}-static") or shutil.which(qemu_name)
    if qemu is None:
        parser.error(f"install {qemu_name} or {qemu_name}-static")
    emulator = [qemu, "-cpu", cpu, "-L", str(args.sysroot or Path("/usr") / gnu_target)]
    target_dir = args.target_dir.resolve()
    release_dir = target_dir / args.target / "release"
    simulator = [
        target_dir / "debug" / "coda-legacy-sim",
        "--bind", "127.0.0.1:0", "--model", MODEL, "--mac", MAC,
    ]
    env = os.environ.copy()
    env.pop("OCAGW_TOKEN", None)
    with (
        tempfile.TemporaryDirectory(prefix="gateway-qemu-") as config_dir,
        start_server(simulator, "Native Simulator listening on ") as scan_target,
    ):
        daemon = [
            *emulator, release_dir / "ocagwd", "--config-dir", config_dir,
            "--port", "0", "--scan-target", scan_target,
        ]
        with start_server(daemon, "Control API listening on ") as address:
            result = subprocess.run(
                [*emulator, release_dir / "ocagw", "--address", address, "scan", "--json"],
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=TIMEOUT,
            )
            if result.returncode:
                raise RuntimeError(
                    f"ocagw scan exited with {result.returncode}: {result.stderr.strip()}"
                )
            expected = [{
                "model": MODEL, "mac": MAC, "address": "127.0.0.1", "status": "controllable",
            }]
            if json.loads(result.stdout) != expected:
                raise RuntimeError(f"Expected {expected!r}, got {result.stdout.strip()!r}")
            print(f"{args.target} ({cpu}) ocagw scan: {result.stdout.strip()}")


if __name__ == "__main__":
    main()
