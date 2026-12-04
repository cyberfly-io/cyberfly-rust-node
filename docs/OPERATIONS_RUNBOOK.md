# Operations runbook

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Review the service account, effective unit and paths with `systemctl cat cyberfly-node@PROFILE` and `systemctl show cyberfly-node@PROFILE -p User -p MemoryMax -p CPUQuotaPerSecUSec`. Inspect listeners with `ss -lntu`, available storage with `df -h` and retention with `journalctl --disk-usage`.

The current health handler returns OK and readiness returns READY without probing dependencies. Before admitting traffic, verify a signed test request, known blob download and database read after restart. Track queue depth, model health, VM count, storage growth, memory pressure and repeated worker exits privately. Dashboard provisioning and alert delivery are unverified.
Import deploy/monitoring/dashboard.json with the private Prometheus datasource selected as default. Load deploy/monitoring/alerts.yml into Prometheus. Use job names cyberfly and cyberfly-host for the node and node_exporter. Verify scrape reachability and notification routing in staging. Current metrics are served on the relay HTTP listener. Bind RELAY_HTTP_BIND privately and verify reverse proxy path restrictions. Queue and loaded-model gauges still require instrumentation.
