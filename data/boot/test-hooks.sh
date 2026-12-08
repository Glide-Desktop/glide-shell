#!/bin/bash
# Checks that mkinitcpio.conf puts plymouth in the right place: bash test-hooks.sh
set -eu
conf="$(dirname "$0")/mkinitcpio.conf"
check() {
    local want="$1"; shift
    HOOKS=("$@")
    # shellcheck source=/dev/null
    . "$conf"
    [[ "${HOOKS[*]}" == "$want" ]] || { echo "got '${HOOKS[*]}', want '$want'" >&2; exit 1; }
}
check "base plymouth udev autodetect kms block filesystems" base udev autodetect kms block filesystems
check "base systemd plymouth autodetect sd-encrypt filesystems" base systemd autodetect sd-encrypt filesystems
check "base plymouth udev encrypt filesystems" base udev encrypt filesystems
check "base udev plymouth encrypt" base udev plymouth encrypt
check "base filesystems" base filesystems
echo ok
