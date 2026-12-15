#!/usr/bin/env bash
# Renders the Helm chart and checks the output: plain with every optional feature, TLS with a
# generated Secret, and TLS with an existing Secret. `helm lint` checks syntax; this checks
# that the settings reach the manifests.
set -euo pipefail
cd "$(dirname "$0")/.."
chart=deploy/helm/tidedb
fail() { echo "FAIL: $*" >&2; exit 1; }
has() { grep -qF -- "$2" <<<"$1" || fail "$3: missing '$2'"; }
lacks() { if grep -qF -- "$2" <<<"$1"; then fail "$3: unexpected '$2'"; fi; }
count() { grep -cF -- "$2" <<<"$1" || true; }
render() { helm template tidedb "$chart" "$@"; }

plain=$(render --set serviceMonitor.enabled=true --set prometheusRule.enabled=true \
  --set networkPolicy.enabled=true --set grafanaDashboard.enabled=true)
for s in "runAsNonRoot: true" "readOnlyRootFilesystem: true" "allowPrivilegeEscalation: false" \
         "type: RuntimeDefault" "kind: ServiceMonitor" "kind: PrometheusRule" "kind: NetworkPolicy" \
         "kind: PodDisruptionBudget" "scheme: HTTP" "TIDEDB_NODE=http://tidedb:7070"; do
  has "$plain" "$s" "every feature"
done
for s in "TIDEDB_TLS" "scheme: HTTPS" "scheme: https" "kind: Secret" "/etc/tidedb/tls"; do
  lacks "$plain" "$s" "without TLS"
done
echo "ok: every optional feature, plain HTTP"

secret=$(render --set tls.enabled=true --show-only templates/tls-secret.yaml)
for s in "kind: Secret" "name: tidedb-tls" "helm.sh/resource-policy: keep" "tls.crt: " "tls.key: " "ca.crt: "; do
  has "$secret" "$s" "generated Secret"
done
sts=$(render --set tls.enabled=true --show-only templates/statefulset.yaml)
grep -A1 -- "- name: TIDEDB_TLS$" <<<"$sts" | grep -qF "value: all" || fail "statefulset: TIDEDB_TLS is not all"
for s in "value: /etc/tidedb/tls/tls.crt" "value: /etc/tidedb/tls/tls.key" "value: /etc/tidedb/tls/ca.crt" \
         "value: https://localhost:7070" "secretName: tidedb-tls" "mountPath: /etc/tidedb/tls" \
         "prometheus.io/scheme: https"; do
  has "$sts" "$s" "statefulset"
done
[[ $(count "$sts" "scheme: HTTPS") == 3 ]] || fail "statefulset: expected 3 HTTPS probes"
monitor=$(render --set tls.enabled=true --set serviceMonitor.enabled=true --show-only templates/monitoring.yaml)
for s in "scheme: https" "name: tidedb-tls" "key: ca.crt" "serverName: tidedb.default.svc"; do
  has "$monitor" "$s" "ServiceMonitor"
done
test=$(render --set tls.enabled=true --show-only templates/tests/test-roundtrip.yaml)
for s in "TIDEDB_NODE=https://tidedb:7070" "value: /etc/tidedb/tls/ca.crt" "secretName: tidedb-tls"; do
  has "$test" "$s" "helm test pod"
done
echo "ok: TLS with a generated Secret, HTTPS probes, ServiceMonitor and helm test"

existing=$(render --set tls.enabled=true --set tls.existingSecret=my-tls --set serviceMonitor.enabled=true)
lacks "$existing" "kind: Secret" "existing Secret"
[[ $(count "$existing" "secretName: my-tls") == 2 ]] || fail "existing Secret: expected the pods and the test pod to mount my-tls"
has "$existing" "name: my-tls" "existing Secret (ServiceMonitor)"
echo "ok: TLS with an existing Secret"
