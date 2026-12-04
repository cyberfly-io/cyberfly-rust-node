# Deployment preflight

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Candidate target topology: cyberfly.io marketing, docs.cyberfly.io documentation, console.cyberfly.io console, api.cyberfly.io gateway and network.cyberfly.io explorer. Workers, VM sockets, metrics and databases stay private. A resolver check returned addresses for the apex, docs and api. Console and network did not resolve from this workstation. Preserve existing API routing.

Build candidate: `JOBS=2 CYBERFLY_DEV_ROOT=$PWD/build-area bash scripts/build-linux-native.sh --release`. Require an isolated Linux account and an approved artifact inventory. Confirm the effective data path before upgrade: earlier binaries used ./data/iroh even when DATA_DIR or TOML selected another path. Set DATA_DIR to the absolute existing store before the first restart. Verify identity and inventory from a snapshot, keep per-release binaries separate from state.

The template deploy/systemd/cyberfly-node@.service still targets a development checkout. Stage A requires an authorized staging destination, private credentials and measured limits. Stages B–E remain gated. No DNS, firewall, service restart, privileged operation or production command is approved by this report.
