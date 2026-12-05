# Production readiness tracker

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

| Subsystem | Current evidence | Release gate |
|---|---|---|
| Storage and database | Windows library baseline (**63** tests) + cold-restart `acceptance_storage` (`seed -> upgrade -> verify`) pass | Upgrade compatibility on populated production snapshot |
| AI | Native source and Mithi intake | Real execution and quality for each model |
| Distributed gateway | Source, legacy admin guard (`security_regression` **5/5**), and browser fixture coverage | Remote real-weight trace and replay across restart |
| Compute | Fail-closed Jailer guard & `host_ready` probe implemented | KVM isolation, readiness, cleanup |
| Mobile | `cyberfly-waft` (`cyberfly-node` 6/6 tests pass, `cyberfly-app` builds cleanly; replaces retired `mobile-node`) | Physical device policy and real inference |
| Website | Generated 30 routes, static and interaction checks passed | Frozen staging artifact and production review |
| Operations | Encrypted configuration fixture restored | Populated restore, alerts, rollback, measured capacity |
