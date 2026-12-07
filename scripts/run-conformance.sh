#!/usr/bin/env bash
# Run the pinned AES70.js oracle against a Simulator-backed Proxy Device.
set -euo pipefail

device=${DEVICE:-coda}
sq_profile=${SQ_PROFILE:-SQ}
if [[ $device == sq && $sq_profile == SQ+ && -v SQ_FIRMWARE ]]; then
  echo "SQ_FIRMWARE applies only to profile SQ. Unset it when SQ_PROFILE=SQ+." >&2
  exit 2
fi

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
suite=${AES70JS_SUITE:-"$root/.reference/aes70js-testsuite"}
if [[ ! -f "$suite/tests/device.js" ]]; then
  echo "AES70.js suite missing at $suite. Run scripts/fetch-aes70js-suite.sh." >&2
  exit 1
fi
suite=$(cd -- "$suite" && pwd)
AES70JS_SUITE="$suite" "$root/scripts/fetch-aes70js-suite.sh"

cd -- "$root"
cargo build --locked --workspace --target-dir "$root/target"
bin="$root/target/debug"
work=$(mktemp -d "$root/target/conformance.XXXXXX")
pids=()
cleanup() {
  if ((${#pids[@]})); then
    kill "${pids[@]}" 2>/dev/null || true
    wait "${pids[@]}" 2>/dev/null || true
  fi
  rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

wait_for_endpoint() {
  local pid=$1 log=$2 prefix=$3 line attempt
  for ((attempt = 0; attempt < 100; attempt++)); do
    if [[ -f $log ]] && IFS= read -r line < "$log" && [[ $line == "$prefix"127.0.0.1:* ]]; then
      printf '%s\n' "${line#"$prefix"}"
      return
    fi
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  printf 'Process %s did not report its endpoint (%s)\n' "$pid" "$prefix" >&2
  cat "$log" >&2
  return 1
}

case "$device" in
  coda)
    mac=02:36:84:51:00:10
    simulator_args=(coda-legacy-sim --bind 127.0.0.1:0 --model LINUS14 --mac "$mac")
    ;;
  linus64)
    mac=02:36:84:51:6C:A0
    simulator_args=(coda-linus64-sim --bind 127.0.0.1:0 --mac "$mac")
    ;;
  sq)
    mac=02:00:00:00:18:10
    case "$sq_profile" in
      SQ)
        sq_firmware=${SQ_FIRMWARE:-1.6}
        if [[ $sq_firmware != 1.5 && $sq_firmware != 1.6 ]]; then
          echo "Unknown SQ_FIRMWARE '$sq_firmware'. Expected 1.5 or 1.6 for SQ." >&2
          exit 2
        fi
        ;;
      SQ+) sq_firmware=2 ;;
      *)
        echo "Unknown SQ_PROFILE '$sq_profile'. Expected SQ or SQ+." >&2
        exit 2
        ;;
    esac
    simulator_args=(allenheath-sq-sim --bind 127.0.0.1:0 --firmware "$sq_firmware")
    ;;
  *)
    echo "Unknown DEVICE '$device'. Expected coda, linus64 or sq." >&2
    exit 2
    ;;
esac
"$bin/${simulator_args[0]}" "${simulator_args[@]:1}" > "$work/simulator" &
pids+=("$!")
simulator=$(wait_for_endpoint "$!" "$work/simulator" 'Native Simulator listening on ')

mkdir -- "$work/config"
cat > "$work/config/config.yaml" <<'YAML'
proxy_advertise_mdns: false
proxy_port_min: 0
proxy_port_max: 0
YAML
if [[ $device == sq ]]; then
  cat > "$work/arp" <<EOF
IP address       HW type     Flags       HW address            Mask     Device
127.0.0.1        0x1         0x2         $mac                   *        lo
EOF
  gateway_args=(--neighbour-table "$work/arp")
  add_args=(--adapter allenheath-sq --endpoint "$simulator" --profile "$sq_profile")
  if [[ $sq_profile == SQ && $sq_firmware == 1.6 ]]; then
    add_args+=(--setting firmware=1.6)
  fi
elif [[ $device == linus64 ]]; then
  gateway_args=()
  add_args=(--adapter coda-linus64 --endpoint "$simulator")
else
  gateway_args=(--scan-target "$simulator")
  add_args=("$mac")
fi
"$bin/ocagwd" --port 0 --config-dir "$work/config" "${gateway_args[@]}" > "$work/gateway" &
pids+=("$!")
gateway=$(wait_for_endpoint "$!" "$work/gateway" 'Control API listening on ')

unset OCAGW_TOKEN
if [[ $device == coda ]]; then
  "$bin/ocagw" --address "$gateway" --json scan
fi
port=$("$bin/ocagw" --address "$gateway" --json device add "${add_args[@]}" |
  node -p 'JSON.parse(require("node:fs").readFileSync(0)).port')

# The oracle's TCP invocation runs both modes and can exit zero on failure.
status=0
oracle_start=$SECONDS
timeout 135s node "$suite/tests/device.js" "tcp:127.0.0.1:$port" 2>&1 | tee "$work/oracle" || status=$?
printf 'Oracle duration: %s s.\n' "$((SECONDS - oracle_start))"
# Even a check that only logs an assertion can be followed by an OK line.
# Anything outside the pinned oracle's success format fails the gate.
if LC_ALL=C grep -Eqv $'^(Testing device at .*:|  [[:alnum:]]+ +\tOK \\([0-9]+ ms\\)|DONE\\.|)$' "$work/oracle"; then
  status=1
fi

LC_ALL=C awk '
  BEGIN {
    count = split("CheckTree CheckPath CheckRoleMap Locking PropertyChanges CheckCallbackMethod", tests)
    for (i = 1; i <= count; i++) expected[tests[i]] = 1
  }
  /^Testing device at .*:$/ {
    mode++
    if ((mode == 2) != /\(with packet fragmentation\):$/) invalid = 1
    name = ""
    next
  }
  /^DONE\.$/ { done++; name = ""; next }
  /^$/ { next }
  /^  [[:alnum:]]+ +\t/ {
    name = $1
    if (!expected[name] || ++seen[mode, name] != 1 || done) invalid = 1
    if ($0 !~ /\tOK \([0-9]+ ms\)$/) failed[mode, name] = 1
    next
  }
  { if (name != "") failed[mode, name] = 1; else invalid = 1 }
  END {
    for (m = 1; m <= 2; m++) {
      label = (m == 1) ? "normal" : "fragmented"
      pass = fail = missing = 0
      for (i = 1; i <= count; i++) {
        test = tests[i]
        if (!seen[m, test]) missing++
        else if (failed[m, test]) {
          fail++
          printf "%s: %s failed\n", label, test
        } else pass++
      }
      printf "%s: %d passed, %d failed, %d missing\n", label, pass, fail, missing
      if (fail || missing) invalid = 1
    }
    if (mode != 2 || done != 1 || invalid) exit 1
  }
' "$work/oracle" || status=1
exit "$status"
