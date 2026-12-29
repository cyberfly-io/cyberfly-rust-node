# Production readiness tracker

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

| Subsystem | Current evidence | Release gate |
|---|---|---|
| Storage and database | Windows library baseline (**63** tests) + cold-restart `acceptance_storage` (`seed -> upgrade -> verify`) pass | Upgrade compatibility on populated production snapshot |
| AI | Six real Mithi clips, upstream waveform comparison, one Supertonic clip and two OCR crop recognizers (see [real model results](REAL_MODEL_ACCEPTANCE_REPORT.md)) | Gateway execution and multilingual quality review |
| Distributed gateway | Source, legacy admin guard (`security_regression` **5/5**), and browser fixture coverage | Remote real-weight trace and replay across restart |
| Compute | Fail-closed Jailer guard & `host_ready` probe implemented | KVM isolation, readiness, cleanup |
| Mobile | `cyberfly-waft` (`cyberfly-node` 6/6 tests pass, `cyberfly-app` builds cleanly; replaces retired `mobile-node`) | Physical device policy and real inference |
| Website | Generated 30 routes, static and interaction checks passed | Frozen staging artifact and production review |
| Operations | Encrypted configuration fixture restored | Populated restore, alerts, rollback, measured capacity |

GitHub Actions passed the full native Linux build and all three profile checks at backend commit `cad5ca4`. [Build run](https://github.com/cyberfly-io/cyberfly-rust-node/actions/runs/47481642667). The dashboard image build and push passed at `3eb151c`. [Dashboard run](https://github.com/cyberfly-io/cyberfly-node-web-dashboard/actions/runs/47384237707). On 2026-12-05 the live dashboard JavaScript matched the locally tested bundle by SHA-256. The live model catalog listed seven models, all unloaded. The running backend commit remains unverified.
