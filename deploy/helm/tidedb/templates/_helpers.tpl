{{- define "tidedb.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{- define "tidedb.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}

{{/* Headless service that gives every pod a stable DNS name. */}}
{{- define "tidedb.peerService" -}}
{{- printf "%s-peer" (include "tidedb.fullname" .) | trunc 63 | trimSuffix "-" }}
{{- end }}

{{- define "tidedb.selectorLabels" -}}
app.kubernetes.io/name: {{ include "tidedb.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "tidedb.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" }}
{{ include "tidedb.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/component: database
{{- end }}

{{- define "tidedb.image" -}}
{{- printf "%s:%s" .Values.image.repository (default .Chart.AppVersion .Values.image.tag) }}
{{- end }}

{{/* The Secret with tls.crt, tls.key and ca.crt. */}}
{{- define "tidedb.tlsSecret" -}}
{{- default (printf "%s-tls" (include "tidedb.fullname" .)) .Values.tls.existingSecret }}
{{- end }}

{{/* Where the TLS Secret is mounted in TideDB containers. */}}
{{- define "tidedb.tlsDir" -}}
/etc/tidedb/tls
{{- end }}

{{/* The Secret with the token file (tokens) and the admin-token and monitor-token. */}}
{{- define "tidedb.authSecret" -}}
{{- default (printf "%s-auth" (include "tidedb.fullname" .)) .Values.auth.existingSecret }}
{{- end }}

{{/* Where the token Secret is mounted in TideDB containers. */}}
{{- define "tidedb.authDir" -}}
/etc/tidedb/auth
{{- end }}

{{/* Client API scheme, for the CLI and probes. */}}
{{- define "tidedb.scheme" -}}
{{- if .Values.tls.enabled }}https{{ else }}http{{ end }}
{{- end }}

{{/* The operator's Deployment, ServiceAccount and Role. */}}
{{- define "tidedb.operatorName" -}}
{{- printf "%s-operator" (include "tidedb.fullname" .) | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/* Distinct from the nodes' labels, so the Services, the PDB and the NetworkPolicy never select the operator. */}}
{{- define "tidedb.operatorSelectorLabels" -}}
app.kubernetes.io/name: {{ include "tidedb.name" . }}-operator
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "tidedb.operatorLabels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" }}
{{ include "tidedb.operatorSelectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/component: operator
{{- end }}
