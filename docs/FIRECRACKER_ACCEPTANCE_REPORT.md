# Firecracker acceptance

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Command: `wsl -d kiri -- ls -l /dev/kvm`. Output: `ls: /dev/kvm: No such file or directory`. Source review found a direct Firecracker process launch when Jailer was disabled. Launch now rejects this configuration before preparing a workspace. Guest readiness, jail-relative paths, cgroup limits, concurrent leases, accounting, orphan recovery and data preservation require a KVM run. Do not activate the compute worker.
The amended Windows storage-profile Jailer guard test passed (1 passed, 61 filtered).
