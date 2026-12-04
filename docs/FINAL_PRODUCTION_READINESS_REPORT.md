# Production release decision

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

| Product or service | Decision for this release | Deciding evidence |
|---|---|---|
| AI | NO-GO | Real model and distributed quality gates open |
| Compute | NO-GO | No KVM guest isolation or cleanup result |
| Database | NO-GO | Upgrade, tenant isolation and populated restore open |
| Storage | NO-GO | Existing data path and blob persistence need upgrade rehearsal |
| Marketing website | CONDITIONAL GO for isolated staging only | 30 routes and fixture interactions pass |
| Documentation | CONDITIONAL GO for staging of static pages | Backend contract verification open |
| Developer console | CONDITIONAL GO for staging UI only | Gateway and authentication unverified end to end |
| API gateway | NO-GO | Live auth, scheduling, cancellation and receipts open |
| Network explorer | CONDITIONAL GO for staging UI only | Production data exposure review open |
| Mobile workers | NO-GO | Device acceptance open |
| Private worker fleet and monitoring | NO-GO | Linux release, alerts, recovery and capacity gates open |

This decision concerns the proposed release. Existing services were left running. No production approval requested.

## Native build verification

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Windows: `cargo test --locked --no-default-features --lib -j 2` returned 62 passed, 0 failed. `cargo check --locked --offline --no-default-features --bin cyberfly-rust-node -j 2` completed with warnings.

Linux attempt: in Alpine WSL, `CARGO_TARGET_DIR=/tmp/cyberfly-acceptance-target cargo build --locked --release --no-default-features -j 2` reached the vendored OpenSSL configure step and failed. Perl is absent and /usr/include/openssl/ssl.h is missing. CMake is also absent. The full native CI step now invokes the release link script. Green Linux release artifacts for the seven requested profiles remain outstanding.
Baseline CI logs identified NCNN_BATCH missing on SDK 20241226. The locked binding v0.4.1 requires SDK 20261020. Downloaded linux-x64-cpu archive, 9,099,497 bytes, SHA-256 1c660be983b801ae83a524a6e89f10a21fe144a187828d661e5583b15a1c1728. The release script now verifies the archive before extraction. Retain its shared libraries with the release.

## Distributed acceptance

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Source review found that the old smoke harness passed ignored port and data variables, reused one P2P port, removed its configured work directory recursively and attempted to parse the plain-text health response as JSON. The changes use fresh private run directories, DATA_DIR, API_PORT, distinct loopback Iroh binds and a per-run tenant credential. `bash -n scripts/run-3node-acceptance.sh` passed. The node also configures DHT and public bootstrap discovery. Run on an isolated network with controlled egress. A successful HTTP response cannot establish which worker executed it. No three-node real-weight trace, signed receipt replay across restart or physical multi-host run was captured.

## Firecracker acceptance

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Command: `wsl -d kiri -- ls -l /dev/kvm`. Output: `ls: /dev/kvm: No such file or directory`. Source review found a direct Firecracker process launch when Jailer was disabled. Launch now rejects this configuration before preparing a workspace. Guest readiness, jail-relative paths, cgroup limits, concurrent leases, accounting, orphan recovery and data preservation require a KVM run. Do not activate the compute worker.
The amended Windows storage-profile Jailer guard test passed (1 passed, 61 filtered).

## Mobile acceptance

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Repository inventory: mobile-node at 76ed3586415a191673fde8869eedbda85c50178b and cyberfly-waft at 8310e8c3a4402e3403f09a5130c6a72c97a1545c. The latter has local edits to application settings, core model definitions and the node inference module. Get-Command adb did not locate adb. No physical device acceptance or LiteRT execution was recorded. Keep mobile capacity disabled until signed advertisements reflect completed real inference and device policy checks.

## Website acceptance

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Local website HEAD 376c3dd88b905cee843747ab83831589b271e026 with pre-existing tracked and untracked edits. `git ls-remote --heads origin` listed main, dev and redesign/decentralized-cloud-platform. The requested feature ref was local only.

In an isolated copy, `node scripts/generate-all.mjs` reported 30 public routes. The static HTML/SEO/link audit passed all 30. JS and MJS files passed node --check. The Playwright developer tools and interaction suites passed against loopback, including SSE fixtures, error states, keyboard tabs, explorer pagination and console routing. Mocked gateway traffic verifies UI behavior. No authenticated staging gateway or production cutover was exercised.

Published feature commit 48e75e293477505cef5ee0bf241052ad14e08865 includes the verified source, browser scripts and desktop/mobile screenshots in verification/2026-12-04-release. Chrome 158.0.8127.89 passed 150 viewport-route checks, 30 accessibility route checks, 28 mobile light-theme checks and five keyboard/theme checks. Lighthouse scores from an earlier working tree were excluded.
