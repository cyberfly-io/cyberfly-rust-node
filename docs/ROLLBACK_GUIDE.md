# Rollback and state compatibility

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Record active release, configuration, model revisions, image digests, identity and data paths before staging. Retain the previous binary, assets and proxy configuration. Test rollback in an isolated copy of a consistent snapshot. Confirm the old binary can reopen the post-upgrade schema, find the same identity, read existing blobs and verify signed CRDT and usage records. If schema compatibility fails, retain the live data and reconcile writes before any snapshot restoration.

Keep previous model directories and guest images until their leases drain. Revert website assets as a versioned set and test legacy routes. Plane-specific recovery times and rollback with existing user data remain unmeasured.
