#!/usr/bin/env bash
set -euo pipefail

# Qefro Isolated Development Environment Bootstrap (/opt/cyberfly-dev)
# Run only on an explicitly authorized Linux server. Does not alter Immora/Qefro prod services.

DEV_ROOT="${CYBERFLY_DEV_ROOT:-/opt/cyberfly-dev}"
BUILD_USER="${CYBERFLY_BUILD_USER:-cyberfly-dev}"

echo "[1/5] Checking host resources and KVM availability..."
nproc
free -h
df -h /opt || df -h /
ls -l /dev/kvm 2>/dev/null || echo "WARN: /dev/kvm not accessible (Firecracker MicroVMs will be skipped)"

echo "[2/5] Installing isolated build packages (no service restarts)..."
if command -v apt-get >/dev/null 2>&1; then
  sudo apt-get update -qq
  sudo apt-get install -y --no-install-recommends \
    build-essential cmake ninja-build pkg-config clang libclang-dev \
    libssl-dev poppler-utils git curl ca-certificates jq python3-pip
fi

echo "[3/5] Preparing $DEV_ROOT workspace..."
if id "$BUILD_USER" >/dev/null 2>&1; then
  echo "User $BUILD_USER already exists."
else
  sudo useradd --system --create-home --home-dir "$DEV_ROOT" --shell /bin/bash "$BUILD_USER" || true
fi

sudo mkdir -p "$DEV_ROOT"/{src,build,models,firecracker,data,logs}
if getent group kvm >/dev/null 2>&1 && id "$BUILD_USER" >/dev/null 2>&1; then
  sudo usermod -aG kvm "$BUILD_USER" || true
fi
sudo chown -R "$BUILD_USER:$BUILD_USER" "$DEV_ROOT" 2>/dev/null || true

echo "[4/5] Verifying hf-hub / curl downloader..."
python3 -m pip install --user -q huggingface_hub || true

echo "[5/5] Ready. Next steps as $BUILD_USER:"
echo "  export CYBERFLY_DEV_ROOT=$DEV_ROOT"
echo "  ./scripts/build-linux-native.sh --release"
echo "  ./scripts/download-models.sh"
