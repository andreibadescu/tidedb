#!/usr/bin/env bash
# Renders the Helm chart and checks the output: plain with every optional feature, TLS and
# authentication each with a generated and with an existing Secret, both together, zones and
# regions from node labels, and the operator. `helm lint` checks syntax; this checks that the
# settings reach the manifests.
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
for s in "TIDEDB_TLS" "scheme: HTTPS" "scheme: https" "kind: Secret" "/etc/tidedb/tls" \
         "TIDEDB_AUTH_TOKENS" "TIDEDB_TOKEN_FILE" "/etc/tidedb/auth" "authorization:"; do
  lacks "$plain" "$s" "without TLS and authentication"
done
for s in "kind: TideDBCluster" "kind: Role" "kind: RoleBinding" "kind: ServiceAccount" "kind: Deployment" \
         "tidedb-operator"; do
  lacks "$plain" "$s" "without the operator"
done
echo "ok: every optional feature, plain HTTP"
for s in "TIDEDB_ZONE" "TIDEDB_REGION" "topologySpreadConstraints"; do
  lacks "$plain" "$s" "without topology.fromNodeLabels"
done
topo=$(render --set topology.fromNodeLabels=true --show-only templates/statefulset.yaml)
for s in "name: TIDEDB_ZONE" "name: TIDEDB_REGION" "fieldPath: metadata.labels['topology.kubernetes.io/zone']" \
         "fieldPath: metadata.labels['topology.kubernetes.io/region']" "topologySpreadConstraints:" \
         "topologyKey: topology.kubernetes.io/zone" "whenUnsatisfiable: ScheduleAnyway"; do
  has "$topo" "$s" "topology.fromNodeLabels"
done
echo "ok: zones and regions from node labels"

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

# The value of KEY in the data of a rendered Secret, decoded.
secret_value() { awk -v k="  $2:" 'index($0, k) == 1 { print $2 }' <<<"$1" | base64 -d; }
secret=$(render --set auth.enabled=true --show-only templates/auth-secret.yaml)
for s in "kind: Secret" "name: tidedb-auth" "helm.sh/resource-policy: keep" "tokens: " "admin-token: " "monitor-token: "; do
  has "$secret" "$s" "generated token Secret"
done
tokens=$(secret_value "$secret" tokens)
for role in admin monitor; do
  token=$(secret_value "$secret" "$role-token")
  [[ $token =~ ^tdb_[A-Za-z0-9]{48}$ ]] || fail "generated $role token has an unexpected form"
  hash=$(printf %s "$token" | sha256sum | cut -d' ' -f1)
  grep -qx "$role $role sha256:$hash" <<<"$tokens" || fail "the token file does not list the $role token's hash"
done
[[ $(secret_value "$secret" admin-token) != $(secret_value "$secret" monitor-token) ]] || fail "admin and monitor tokens are equal"
sts=$(render --set auth.enabled=true --show-only templates/statefulset.yaml)
for s in "value: /etc/tidedb/auth/tokens" "value: /etc/tidedb/auth/admin-token" "secretName: tidedb-auth" \
         "mountPath: /etc/tidedb/auth"; do
  has "$sts" "$s" "statefulset with authentication"
done
grep -A1 -- "- name: TIDEDB_AUTH_TOKENS$" <<<"$sts" | grep -qF "value: /etc/tidedb/auth/tokens" || fail "statefulset: TIDEDB_AUTH_TOKENS"
lacks "$sts" "subPath:" "statefulset with authentication (the Secret must be a directory to be refreshed)"
monitor=$(render --set auth.enabled=true --set serviceMonitor.enabled=true --show-only templates/monitoring.yaml)
for s in "type: Bearer" "name: tidedb-auth" "key: monitor-token"; do
  has "$monitor" "$s" "ServiceMonitor with authentication"
done
test=$(render --set auth.enabled=true --show-only templates/tests/test-roundtrip.yaml)
for s in "value: /etc/tidedb/auth/admin-token" "secretName: tidedb-auth" "key: admin-token"; do
  has "$test" "$s" "helm test pod with authentication"
done
lacks "$test" "key: tokens" "helm test pod with authentication"
echo "ok: authentication with a generated Secret, ServiceMonitor and helm test"

existing=$(render --set auth.enabled=true --set auth.existingSecret=my-tokens --set serviceMonitor.enabled=true)
lacks "$existing" "kind: Secret" "existing token Secret"
[[ $(count "$existing" "secretName: my-tokens") == 2 ]] || fail "existing token Secret: expected the pods and the test pod to mount my-tokens"
has "$existing" "name: my-tokens" "existing token Secret (ServiceMonitor)"
echo "ok: authentication with an existing Secret"

both=$(render --set tls.enabled=true --set auth.enabled=true --set serviceMonitor.enabled=true)
for s in "kind: Secret" "name: tidedb-tls" "name: tidedb-auth" "type: Bearer" "scheme: https"; do
  has "$both" "$s" "TLS and authentication"
done
[[ $(count "$both" "secretName: tidedb-tls") == 2 && $(count "$both" "secretName: tidedb-auth") == 2 ]] ||
  fail "TLS and authentication: expected the pods and the test pod to mount both Secrets"
echo "ok: TLS and authentication together"

# The operator, with TLS, authentication and the NetworkPolicy.
op=$(render --set operator.enabled=true --set tls.enabled=true --set auth.enabled=true \
  --set networkPolicy.enabled=true --set replicaCount=5)
doc() { # the rendered document of kind $2 named $3 (top-level kind, metadata.name)
  awk -v k="kind: $2" -v n="metadata:\n  name: $3" \
    'BEGIN { RS = "\n---\n" } index("\n" $0 "\n", "\n" k "\n") && index($0 "\n", n "\n")' <<<"$1"
}
cluster=$(doc "$op" TideDBCluster tidedb)
for s in "apiVersion: tidedb.andreibadescu.com/v1alpha1" "replicas: 5" "statefulSet: tidedb"; do
  has "$cluster" "$s" "TideDBCluster"
done
grep -A3 '^spec:' <<<"$(doc "$op" StatefulSet tidedb)" | grep -qx '  replicas: 5' ||
  fail "statefulset: without a live StatefulSet the replica count should be replicaCount"
deploy=$(doc "$op" Deployment tidedb-operator)
for s in "replicas: 1" "type: Recreate" "serviceAccountName: tidedb-operator" "command: [tidedb-operator, run]" \
         "runAsNonRoot: true" "readOnlyRootFilesystem: true" "allowPrivilegeEscalation: false" \
         "type: RuntimeDefault" "value: \"https://tidedb.\$(POD_NAMESPACE).svc:7070\"" \
         "value: /etc/tidedb/tls/ca.crt" "value: /etc/tidedb/auth/admin-token" \
         "app.kubernetes.io/name: tidedb-operator"; do
  has "$deploy" "$s" "operator Deployment"
done
# Only ca.crt and admin-token from the Secrets.
[[ $(grep -c -- '- key: ' <<<"$deploy") == 2 ]] || fail "operator Deployment: expected exactly two Secret keys"
has "$deploy" "- key: ca.crt" "operator Deployment"
has "$deploy" "- key: admin-token" "operator Deployment"
for s in "tls.key" "key: tokens" "monitor-token" "subPath:"; do
  lacks "$deploy" "$s" "operator Deployment"
done
# Health checks: the port, the listen address and both probes on that port.
grep -A1 -- "- name: health$" <<<"$deploy" | grep -qF "containerPort: 8080" ||
  fail "operator Deployment: no health port 8080"
grep -A1 -- "- name: TIDEDB_OPERATOR_HEALTH_LISTEN$" <<<"$deploy" | grep -qF 'value: "0.0.0.0:8080"' ||
  fail "operator Deployment: the health endpoints do not listen on 0.0.0.0:8080"
for probe in "livenessProbe:/health/live" "readinessProbe:/health/ready"; do
  grep -A3 -- "^ *${probe%%:*}:$" <<<"$deploy" | tr -d ' ' | tr '\n' ' ' |
    grep -qF "${probe%%:*}: httpGet: path:${probe#*:} port:health" ||
    fail "operator Deployment: no ${probe%%:*} on ${probe#*:} (port health)"
done
if grep -qx ' *app.kubernetes.io/name: tidedb' <<<"$deploy"; then
  fail "operator Deployment: carries the nodes' name label (the Services would select it)"
fi
role=$(doc "$op" Role tidedb-operator)
rules=$(awk '/^rules:/ { on = 1; next } on && !/^ *#/' <<<"$role" | tr '\n' ' ' | tr -s ' ')
want="- apiGroups: [tidedb.andreibadescu.com] resources: [tidedbclusters] resourceNames: [tidedb] verbs: [get, list, watch] \
- apiGroups: [tidedb.andreibadescu.com] resources: [tidedbclusters/status] resourceNames: [tidedb] verbs: [get, patch] \
- apiGroups: [apps] resources: [statefulsets] resourceNames: [tidedb] verbs: [get, list, watch] \
- apiGroups: [apps] resources: [statefulsets/scale] resourceNames: [tidedb] verbs: [get, patch] \
- apiGroups: [\"\"] resources: [persistentvolumeclaims] verbs: [list, delete] \
- apiGroups: [events.k8s.io] resources: [events] verbs: [create, patch] "
[[ ${rules# } == "$want" ]] || fail "operator Role: unexpected rules: $rules"
binding=$(doc "$op" RoleBinding tidedb-operator)
for s in "kind: Role" "name: tidedb-operator" "kind: ServiceAccount" "namespace: default"; do
  has "$binding" "$s" "operator RoleBinding"
done
has "$(doc "$op" ServiceAccount tidedb-operator)" "kind: ServiceAccount" "operator ServiceAccount"
policy=$(doc "$op" NetworkPolicy tidedb)
grep -B1 -A6 'app.kubernetes.io/name: tidedb-operator' <<<"$policy" | grep -qF -- "- port: http" ||
  fail "NetworkPolicy: the operator is not admitted to the client port"
# The nodes' Services, PDB and NetworkPolicy select only TideDB pods, never the operator.
for kind in Service PodDisruptionBudget; do
  lacks "$(awk -v k="kind: $kind" 'BEGIN { RS = "\n---\n" } index("\n" $0 "\n", "\n" k "\n")' <<<"$op")" \
    "tidedb-operator" "$kind"
done
plainop=$(render --set operator.enabled=true --show-only templates/operator.yaml)
lacks "$plainop" "volumes:" "operator without TLS and authentication"
has "$plainop" "value: \"http://tidedb.\$(POD_NAMESPACE).svc:7070\"" "operator without TLS"
crds=$(helm show crds "$chart")
has "$crds" "name: tidedbclusters.tidedb.andreibadescu.com" "chart CRDs"
echo "ok: the operator with TLS, authentication and the NetworkPolicy, and the CRD"
