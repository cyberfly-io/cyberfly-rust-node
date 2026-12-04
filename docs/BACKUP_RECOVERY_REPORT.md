# Offline backup and recovery

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Tested scripts/backup-offline.sh and scripts/restore-offline.sh with a fresh GnuPG recipient, temporary private keyring and isolated configuration fixture. The command sequence encrypted the snapshot, decrypted to a fresh directory and ran cmp. Output: `Encrypted offline archive restore: byte comparison passed`.

The source must be a quiesced snapshot. Include identity, Iroh store, Sled, CRDT metadata, model registry, usage ledger, configuration and VM workspaces from the same recovery point. The GPG private key belongs outside the backup. Full service reopen and replay on restored application data, off-host retention, RTO and RPO are unverified.
