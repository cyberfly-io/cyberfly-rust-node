#!/usr/bin/env bash
# Invoke only on a quiesced, private snapshot containing all release state.
set -euo pipefail
umask 077
src=$(realpath "${1:?snapshot directory required}")
dest=$(realpath "${2:?backup directory required}")
recipient=${3:?GPG recipient fingerprint required}
[[ -d "$src" && -d "$dest" && "$dest/" != "$src/"* ]]
[[ "$recipient" =~ ^[[:xdigit:]]{40}$ || "$recipient" =~ ^[[:xdigit:]]{64}$ ]]
tmp=$(mktemp "$dest/.cyberfly.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
tar -C "$src" -cf - . | gpg --batch --yes --encrypt --recipient "$recipient" --output "$tmp"
name="$dest/cyberfly-$(date -u +%Y%m%dT%H%M%SZ)-${tmp##*.}.tar.gpg"
ln "$tmp" "$name"
printf '%s\n' "$name"
