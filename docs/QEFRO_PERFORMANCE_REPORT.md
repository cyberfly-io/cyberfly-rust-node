# Qefro capacity

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

No SSH destination was supplied for the authorized acceptance account. The Windows host and the Alpine WSL instance are distinct from Qefro. No Qefro percentiles, throughput or capacity limit have been measured. Source inspection of scripts/run-qefro-benchmarks.sh found that the loop continues after errors. The revised script requires an explicit concurrency ceiling, latency deadline and tenant secret and stops on failed requests. This change has passed Bash syntax checking only. Require operator headroom, error and latency thresholds before increasing concurrency.
