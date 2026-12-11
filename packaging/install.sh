#!/bin/sh
# Install locally supplied Raspberry Pi binaries on a systemd system.
set -eu

usage() {
    printf 'Usage: %s [--dry-run] [--no-start] BIN_DIR\n' "$0"
    printf 'BIN_DIR must contain ocagwd, ocagw, and ocagw-manager built for this Raspberry Pi OS.\n'
}

fail() {
    printf '%s: %s\n' "$0" "$1" >&2
    exit 1
}

dry_run=false
start_daemon=true
while [ "$#" -gt 0 ]; do
    case $1 in
        --dry-run) dry_run=true; shift ;;
        --no-start) start_daemon=false; shift ;;
        -h|--help) usage; exit 0 ;;
        *) break ;;
    esac
done
if [ "$#" -ne 1 ]; then
    usage >&2
    exit 2
fi

bin_dir=$1
unit_dir=$(dirname -- "$0")/systemd
for source in "$bin_dir/ocagwd" "$bin_dir/ocagw" "$bin_dir/ocagw-manager" \
    "$unit_dir/ocagwd.service" "$unit_dir/ocagw-manager.service" "$unit_dir/50-ocagw-manager.rules"; do
    if [ ! -f "$source" ] || [ ! -r "$source" ] || [ ! -s "$source" ]; then
        fail "missing, unreadable or empty file: $source"
    fi
done

if [ "$dry_run" = true ]; then
    printf 'Create the ocagwd system user if absent\n'
    printf 'Install %s -> /usr/local/bin/ocagwd (0755)\n' "$bin_dir/ocagwd"
    printf 'Install %s -> /usr/local/bin/ocagw (0755)\n' "$bin_dir/ocagw"
    printf 'Install %s -> /usr/local/bin/ocagw-manager (0755)\n' "$bin_dir/ocagw-manager"
    printf 'Install %s -> /etc/systemd/system/ocagwd.service (0644)\n' "$unit_dir/ocagwd.service"
    printf 'Install %s -> /etc/systemd/system/ocagw-manager.service (0644)\n' "$unit_dir/ocagw-manager.service"
    printf 'Install %s -> /etc/polkit-1/rules.d/50-ocagw-manager.rules (0644)\n' "$unit_dir/50-ocagw-manager.rules"
    printf 'Run systemctl daemon-reload\n'
    if [ "$start_daemon" = true ]; then
        printf 'Run systemctl enable ocagwd.service\n'
        printf 'Run systemctl restart ocagwd.service\n'
    fi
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
install -m 0755 -- "$bin_dir/ocagw-manager" /usr/local/bin/ocagw-manager
install -m 0644 -- "$unit_dir/ocagwd.service" /etc/systemd/system/ocagwd.service
install -m 0644 -- "$unit_dir/ocagw-manager.service" /etc/systemd/system/ocagw-manager.service
install -D -m 0644 -- "$unit_dir/50-ocagw-manager.rules" /etc/polkit-1/rules.d/50-ocagw-manager.rules
systemctl daemon-reload
if [ "$start_daemon" = true ]; then
    systemctl enable ocagwd.service
    systemctl restart ocagwd.service
fi
