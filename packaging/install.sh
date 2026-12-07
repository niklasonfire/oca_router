#!/bin/sh
# Install locally supplied Raspberry Pi binaries on a systemd system.
set -eu

usage() {
    printf 'Usage: %s [--dry-run] BIN_DIR\n' "$0"
    printf 'BIN_DIR must contain ocagwd and ocagw built for this Raspberry Pi OS.\n'
}

fail() {
    printf '%s: %s\n' "$0" "$1" >&2
    exit 1
}

dry_run=false
case ${1-} in
    --dry-run) dry_run=true; shift ;;
    -h|--help) usage; exit 0 ;;
esac
if [ "$#" -ne 1 ]; then
    usage >&2
    exit 2
fi

bin_dir=$1
unit=$(dirname -- "$0")/systemd/ocagwd.service
for source in "$bin_dir/ocagwd" "$bin_dir/ocagw" "$unit"; do
    if [ ! -f "$source" ] || [ ! -r "$source" ] || [ ! -s "$source" ]; then
        fail "missing, unreadable or empty file: $source"
    fi
done

if [ "$dry_run" = true ]; then
    printf 'Create the ocagwd system user if absent\n'
    printf 'Install %s -> /usr/local/bin/ocagwd (0755)\n' "$bin_dir/ocagwd"
    printf 'Install %s -> /usr/local/bin/ocagw (0755)\n' "$bin_dir/ocagw"
    printf 'Install %s -> /etc/systemd/system/ocagwd.service (0644)\n' "$unit"
    printf 'Run systemctl daemon-reload\n'
    printf 'Run systemctl enable ocagwd.service\n'
    printf 'Run systemctl restart ocagwd.service\n'
    exit 0
fi

[ "$(id -u)" -eq 0 ] || fail 'run the installer as root or use --dry-run'
if service_uid=$(id -u ocagwd 2>/dev/null); then
    [ "$service_uid" -ne 0 ] || fail 'the existing ocagwd user has UID 0'
else
    useradd --system --user-group --home-dir /var/lib/gateway \
        --no-create-home --shell /usr/sbin/nologin ocagwd
fi

install -m 0755 -- "$bin_dir/ocagwd" /usr/local/bin/ocagwd
install -m 0755 -- "$bin_dir/ocagw" /usr/local/bin/ocagw
install -m 0644 -- "$unit" /etc/systemd/system/ocagwd.service
systemctl daemon-reload
systemctl enable ocagwd.service
systemctl restart ocagwd.service
