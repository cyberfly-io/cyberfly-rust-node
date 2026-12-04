#!/usr/bin/env bash
# Decrypt only operator-controlled backups into a fresh private directory.
set -euo pipefail
umask 077
archive=$(realpath "${1:?encrypted archive required}")
parent=$(realpath "${2:?existing restore parent required}")
work=$(mktemp -d "$parent/restore.XXXXXXXX")
gpg --batch --output "$work/archive.tar" --decrypt "$archive"
mkdir "$work/state"
tar --no-same-owner -xf "$work/archive.tar" -C "$work/state"
rm "$work/archive.tar"
printf '%s\n' "$work/state"
