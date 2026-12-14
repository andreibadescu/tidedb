# Tasks

## 1. Metrics

- [x] 1.1 Add a `metrics` module (counters, labelled counters, fixed-bucket histograms, text exposition 0.0.4) with unit tests for rendering and bucket counting; verify `cargo test -p tidekv-node --lib metrics` passes
- [x] 1.2 Add `disk_bytes` to the storage engine stats; verify an engine unit test checks it grows after a flush
- [x] 1.3 Record request, replica, hint, read-repair, repair, gossip and clock-drift metrics and serve `GET /metrics` (gauges for members, ring share, readiness, storage and pending hints computed at scrape time); verify an integration test covers the "requests are counted by outcome", "hints are visible", "a down peer is visible", "flushes are counted" and "scrape during startup" scenarios
- [x] 1.4 Validate real `/metrics` output with `promtool check metrics` from the pinned Prometheus image; verify it reports no problems
- [ ] 1.5 Document the metrics in `docs/deployment.md`; verify every documented metric name appears in a real scrape

## 2. Decommissioned node and CLI health command

- [x] 2.1 Persist `decommissioned` in `node.json` on leave and keep a restarted decommissioned node idle (live 200, ready 503, warning logged, no join); verify an integration test for the "decommissioned node restarted" scenario
- [x] 2.2 Add `tidekv health` (prints `ready`/`not ready`, exit 0/1); verify CLI process tests for a ready node and an unreachable node

## 3. Container image

- [ ] 3.1 Add `Dockerfile` (multi-stage, digest-pinned bases, cache mounts, non-root UID 10001, env defaults, volume, health check, OCI labels) and `.dockerignore`; verify `docker build -t tidekv:local .` succeeds and the image is under 150 MB
- [ ] 3.2 Verify the image behaviour: starts as UID 10001 with `--read-only` and a volume, becomes `healthy`, fails clearly without `TIDEKV_ADVERTISE`, and keeps data across `docker stop` (exit 0) and a new container; record the commands and results in `docs/deployment.md`

## 4. Local stack and monitoring

- [ ] 4.1 Add Prometheus alert rules (`deploy/prometheus/alerts.yml`) with severity, summary and runbook links; verify `promtool check rules` passes
- [ ] 4.2 Add the Grafana dashboard JSON and provisioning files; verify every metric used in its queries appears in a real `/metrics` scrape
- [ ] 4.3 Add `deploy/compose/docker-compose.yml` (3 nodes, Prometheus, Grafana, named volumes, host ports 7070/7080/7090/9090/3000); verify `docker compose up -d --wait` gives 3 healthy nodes, 3 members up, 3 Prometheus targets up, rules loaded and the dashboard served by Grafana's API
- [ ] 4.4 Verify the failure demo: stop `tidekv-2`, write at quorum successfully, see the target down and `TideKVNodeDown` firing; then restart it and tear the stack down

## 5. Helm chart

- [ ] 5.1 Create the chart (`deploy/helm/tidekv`: StatefulSet, client Service, headless peer Service with `publishNotReadyAddresses`, PDB, optional NetworkPolicy, ServiceMonitor and PrometheusRule, NOTES, `helm test` pod) with documented values; verify `helm lint --strict` passes and rendering with all options enabled shows the hardened security context and optional resources
- [ ] 5.2 Add `scripts/k8s-scale-down.sh` (decommission highest pods, wait for `left`, scale the StatefulSet); verify it during the end-to-end test

## 6. Kubernetes end-to-end test

- [ ] 6.1 Add `scripts/k8s-e2e.sh` (kind cluster, image build and load, install, helm test, in-cluster client, pod deletion under writes, rolling restart under load, scale out and in, metrics scrape) and run it on kind; verify every step passes and record the results (including errors during the rolling restart) in `docs/deployment.md`

## 7. CI/CD pipeline

- [ ] 7.1 Add `.github/workflows/ci.yml` (check, image with Trivy and GHCR publishing, helm, e2e on kind, nightly chaos; SHA-pinned actions; least-privilege permissions); verify actionlint (pinned Docker image) reports no errors and every `uses:` is SHA-pinned
- [ ] 7.2 Run the Trivy scan locally on the built image (pinned Trivy image) with the pipeline's settings; verify the result and record it in `docs/deployment.md`

## 8. Documentation and wrap-up

- [ ] 8.1 Write `docs/deployment.md` (image, compose, Kubernetes install/upgrade/scale/uninstall, metrics reference, alert runbooks, CI/CD) and update `README.md` and `AGENTS.md`; verify the documented commands match the files and were run in the steps above
- [ ] 8.2 Run `scripts/verify.sh` and the full verification of this change; verify all pass and every new spec scenario maps to a test or a recorded verification step in `docs/testing.md`

## Workflow follow-up

- Archive the change with the OpenSpec archive workflow.
- Create a GitHub repository, push, and watch the first pipeline run.
