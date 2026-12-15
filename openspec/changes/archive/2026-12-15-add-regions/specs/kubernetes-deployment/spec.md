## ADDED Requirements

### Requirement: Zones from node labels
With `topology.fromNodeLabels=true` the chart SHALL set each node's zone and region from the
pod labels `topology.kubernetes.io/zone` and `topology.kubernetes.io/region` (which Kubernetes
1.35 and later copies from the node) through the downward API, without extra permissions, and
SHALL spread pods across zones. It SHALL be off by default, so existing releases keep the empty
zones their data directories pin.

#### Scenario: Rendered topology settings
- **WHEN** the chart is rendered with `topology.fromNodeLabels=true`, and with default values
- **THEN** the first sets `TIDEDB_ZONE` and `TIDEDB_REGION` from those pod labels and spreads pods across zones, and the second sets neither

#### Scenario: Pods take their node's zone
- **WHEN** the chart is installed with `topology.fromNodeLabels=true` on a kind cluster whose node is labelled with zone `kind-a` and region `kind`
- **THEN** every member in `GET /v1/cluster` has zone `kind-a` and region `kind`
