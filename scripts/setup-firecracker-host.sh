#!/usr/bin/env bash
set -euo pipefail

# Verify Linux KVM availability, approved Firecracker/Jailer binaries,
# and generate SHA-256 catalog manifest for ComputeVmManager.

FC_DIR="${CYBERFLY_FC_DIR:-/opt/cyberfly-dev/firecracker}"
FC_VERSION="${FIRECRACKER_VERSION:-v1.10.1}"
ARCH="$(uname -m)"

mkdir -p "$FC_DIR"/{bin,images}

echo "[1/4] Checking /dev/kvm..."
if [[ ! -e /dev/kvm ]]; then
  echo "ERROR: /dev/kvm is missing on this host. Hardware KVM virtualization required."
  exit 1
fi
[[ -r /dev/kvm && -w /dev/kvm ]] || { echo "ERROR: Current user cannot read/write /dev/kvm."; exit 1; }

echo "[2/4] Downloading pinned Firecracker ${FC_VERSION} (${ARCH})..."
TARBALL="firecracker-${FC_VERSION}-${ARCH}.tgz"
if [[ ! -x "${FC_DIR}/bin/firecracker" || ! -x "${FC_DIR}/bin/jailer" ]]; then
  curl -fsSL "https://github.com/firecracker-microvm/firecracker/releases/download/${FC_VERSION}/${TARBALL}" -o "/tmp/${TARBALL}"
  tar -xzf "/tmp/${TARBALL}" -C /tmp
  cp "/tmp/release-${FC_VERSION}-${ARCH}/firecracker-${FC_VERSION}-${ARCH}" "${FC_DIR}/bin/firecracker"
  cp "/tmp/release-${FC_VERSION}-${ARCH}/jailer-${FC_VERSION}-${ARCH}" "${FC_DIR}/bin/jailer"
  chmod 0755 "${FC_DIR}/bin/firecracker" "${FC_DIR}/bin/jailer"
  rm -rf "/tmp/${TARBALL}" "/tmp/release-${FC_VERSION}-${ARCH}"
fi

echo "[3/4] Binary versions:"
"${FC_DIR}/bin/firecracker" --version
"${FC_DIR}/bin/jailer" --version

echo "[4/4] Generating checksum manifest for placed kernel/rootfs images..."
if compgen -G "${FC_DIR}/images/*" >/dev/null; then
  sha256sum "${FC_DIR}/images/"* > "${FC_DIR}/images/catalog.sha256"
  cat "${FC_DIR}/images/catalog.sha256"
else
  echo "Place approved vmlinux and rootfs.ext4 inside ${FC_DIR}/images/ before running ComputeVmManager."
fi
