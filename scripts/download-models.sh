#!/usr/bin/env bash
set -euo pipefail
# Development intake only. Install blake3 in the tooling environment.
exec python3 "$(dirname "$0")/model_intake.py" "${CYBERFLY_MODEL_DIR:-/opt/cyberfly-dev/models}" "$@"
