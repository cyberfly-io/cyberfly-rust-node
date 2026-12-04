# Security audit findings

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

The staging harness previously reused state, advertised broad default listeners, deleted configured paths and used a predictable test credential. The revised harness generates a secret, uses per-run directories and binds HTTP and the requested Iroh IPv4 address to loopback. Additional Iroh discovery and relay behavior still needs network isolation. Firecracker now requires Jailer on the launch path.

The shipped storage-only profile has require_auth=false. The HTTP readiness handler always returns READY. Neither is adequate evidence for public exposure. Audit scope still open: legacy GraphQL/blob authorization, node-reported usage reconciliation, DNS rebinding, PDF process limits, all dependency advisories and OS-level worker isolation.
Windows default profile: cargo test --locked --offline --test compute_ai_e2e --test security_regression -j 2 returned 6/6 and 4/4 passed. The amended test_vm_spec_digest_verification_and_quota_enforcement also passed on the storage profile. The latter verifies rejection before launch when Jailer is disabled.
