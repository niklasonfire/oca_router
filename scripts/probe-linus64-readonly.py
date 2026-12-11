#!/usr/bin/env python3
"""Probe LINUS6.4 read-only fields directly over CODA UDP JSON.

The CODA get_readback command returns an aggregate. Make a separate request
for each field and inspect the corresponding key in that response.
https://linus-control-docs.pages.dev/third_party_linus64#get_readback
"""

import argparse
from collections import Counter
import json
import math
import socket


READBACK_FIELDS = [
    *(f"{stem}{channel}" for channel in range(1, 5) for stem in ("GR1DYN", "GR2DYN", "Zf")),
    "SMPS_RAIL",
    "SMPS_DCERR",
    "PILOTLEVEL",
    "PILOTPRESENT",
    "GPI0",
    "GPI1",
    "RLY",
    *(f"S{input_number}" for input_number in range(5, 9)),
    *(f"DANTEACTIVE{input_number}" for input_number in range(1, 5)),
    "AES3LOCK",
    "AES3FS",
    "AES4LOCK",
    "AES4FS",
]


def probe(endpoint, timeout, command, field):
    row = {"command": command, "field": field}
    try:
        # A fresh source port keeps a delayed reply out of the next probe.
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.settimeout(timeout)
            sock.connect(endpoint)
            sock.send(json.dumps({"command": command}).encode())
            reply = json.loads(sock.recv(65_535))
    except TimeoutError:
        return {**row, "result": "timeout"}
    except OSError as error:
        return {**row, "result": "socket_error", "error": error.strerror}
    except (UnicodeDecodeError, json.JSONDecodeError):
        return {**row, "result": "invalid_reply", "error": "response is not valid JSON"}

    if not isinstance(reply, dict) or reply.get("command") != command:
        return {**row, "result": "invalid_reply", "error": "response does not echo the command"}
    status = reply.get("status")
    if status != "OK":
        return {**row, "result": "command_error", "status": status, "response": reply.get("response")}
    if field not in reply:
        return {**row, "result": "missing_field", "status": status}
    return {**row, "result": "present", "status": status, "value": reply[field]}


def main():
    parser = argparse.ArgumentParser(
        description="Probe 32 LINUS6.4 fields sequentially and print one JSON line per request."
    )
    parser.add_argument("host", help="LINUS6.4 IPv4 address or hostname")
    parser.add_argument("--port", type=int, default=6791, help="UDP port (default: 6791)")
    parser.add_argument("--timeout", type=float, default=1.0, help="Seconds per reply (default: 1)")
    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        parser.error("--port must be between 1 and 65535")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be a positive, finite number")
    try:
        endpoint = (socket.gethostbyname(args.host), args.port)
    except OSError as error:
        parser.error(f"host lookup failed: {error.strerror}")

    control = probe(endpoint, args.timeout, "get_readback", "SMPS")
    print(json.dumps({"control": True, **control}), flush=True)

    counts = Counter()
    requests = [("get_readback", field) for field in READBACK_FIELDS]
    requests.append(("get_pilot_source", "pilot_source"))
    for command, field in requests:
        row = probe(endpoint, args.timeout, command, field)
        counts[row["result"]] += 1
        print(json.dumps(row), flush=True)
    print(json.dumps({"summary": dict(counts), "fields": len(requests)}), flush=True)
    return int(control["result"] != "present" or counts["present"] != len(requests))


if __name__ == "__main__":
    raise SystemExit(main())
