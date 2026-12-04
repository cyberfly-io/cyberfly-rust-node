# Distributed acceptance

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Source review found that the old smoke harness passed ignored port and data variables, reused one P2P port, removed its configured work directory recursively and attempted to parse the plain-text health response as JSON. The changes use fresh private run directories, DATA_DIR, API_PORT, distinct loopback Iroh binds and a per-run tenant credential. `bash -n scripts/run-3node-acceptance.sh` passed. The node also configures DHT and public bootstrap discovery. Run on an isolated network with controlled egress. A successful HTTP response cannot establish which worker executed it. No three-node real-weight trace, signed receipt replay across restart or physical multi-host run was captured.
