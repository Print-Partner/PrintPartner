#!/usr/bin/env bash
# Linux user service. Stopping the service discards only this session's lab data.
set -euo pipefail
base=$(cd -- "$(dirname -- "$0")" && pwd -P)
unit=printpartner-moonraker-lab
mode=()
case "${2:-}" in
  '') ;;
  practice) unit+=-practice; mode=(--practice) ;;
  mixed) unit+=-mixed; mode=(--mixed) ;;
  *) echo 'Usage: lab.sh [start|stop] [practice|mixed]' >&2; exit 2 ;;
esac
data="${XDG_RUNTIME_DIR:?Run from a Linux user session}/$unit/workshop"

case "${1:-start}" in
  start)
    if ! systemctl --user --quiet is-active "$unit.service"; then
      if [[ "${2:-}" == mixed ]] && ! command -v openssl >/dev/null; then
        echo 'Install OpenSSL for the mixed lab.' >&2
        exit 1
      fi
      binary="${PP_BINARY:-$base/bin/printpartner-next}"
      if [[ ! -x "$binary" || ! -f "$binary" ]]; then
        echo 'Set PP_BINARY to the Print Partner Next executable.' >&2
        exit 1
      fi
      node=$(command -v node) || { echo 'Install Node.js 24 or later.' >&2; exit 1; }
      "$node" -e 'if (parseInt(process.versions.node) < 24) process.exit(1)' ||
        { echo 'Install Node.js 24 or later.' >&2; exit 1; }
      systemd-run --user --collect --unit="$unit" \
        --property="RuntimeDirectory=$unit" --property=RuntimeDirectoryMode=0700 \
        --property=UMask=0077 --property=NoNewPrivileges=yes \
        --property=KillMode=mixed --property=TimeoutStopSec=8s \
        --setenv="PP_BINARY=$(realpath -- "$binary")" "$node" "$base/workshop.mjs" "${mode[@]}"
    fi
    for ((i=0;i<150;i++)); do
      if [[ -f "$data/ready" ]]; then
        if [[ -s "$data/ready" ]]; then
          cat "$data/ready"
        else
          printf 'Test workshop  http://127.0.0.2:17128/#farm\nControls       http://127.0.0.1:17124/\n'
        fi
        printf 'Password file  %s/login.txt\n' "$data"
        exit 0
      fi
      systemctl --user --quiet is-active "$unit.service" || break
      sleep 0.1
    done
    echo "Lab startup failed. Check journalctl --user -u $unit.service -n 20" >&2
    exit 1
    ;;
  stop)
    if systemctl --user --quiet is-active "$unit.service"; then
      systemctl --user stop "$unit.service"
    fi
    echo "Lab stopped."
    ;;
  *) echo 'Usage: lab.sh [start|stop] [practice|mixed]' >&2; exit 2 ;;
esac
