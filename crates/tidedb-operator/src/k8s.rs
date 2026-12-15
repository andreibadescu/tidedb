//! [`Kubernetes`] over the real API server, with `kube`.

use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kube::api::{Api, DeleteParams, ListParams, Patch, PatchParams};
use kube::runtime::events::{Event, EventType, Recorder, Reporter};
use kube::{Client, Resource};
use serde_json::json;

use crate::crd::{TideDBCluster, TideDBClusterStatus};
use crate::plan::{Claim, StatefulSetView};
use crate::reconcile::Kubernetes;

/// The field manager the operator's changes are recorded under.
pub const MANAGER: &str = "tidedb-operator";

pub struct KubeApi {
    clusters: Api<TideDBCluster>,
    statefulsets: Api<StatefulSet>,
    claims: Api<PersistentVolumeClaim>,
    name: String,
    recorder: Recorder,
}

impl KubeApi {
    /// Manages the TideDBCluster `name` in `namespace`; `instance` (the pod name) identifies
    /// this operator in events.
    pub fn new(client: Client, namespace: &str, name: &str, instance: Option<String>) -> Self {
        let reporter = Reporter {
            controller: MANAGER.into(),
            instance,
        };
        Self {
            clusters: Api::namespaced(client.clone(), namespace),
            statefulsets: Api::namespaced(client.clone(), namespace),
            claims: Api::namespaced(client.clone(), namespace),
            name: name.into(),
            recorder: Recorder::new(client, reporter),
        }
    }
}

/// The StatefulSet's replica count, readiness and selector.
pub fn view(sts: &StatefulSet) -> StatefulSetView {
    let spec = sts.spec.clone().unwrap_or_default();
    let status = sts.status.clone().unwrap_or_default();
    let replicas = spec.replicas.unwrap_or(1);
    let settled = status.observed_generation.is_some()
        && status.observed_generation == sts.metadata.generation
        && status.replicas == replicas
        && status.updated_replicas.unwrap_or(0) == replicas
        && status.current_revision.is_some()
        && status.current_revision == status.update_revision;
    let selector = spec
        .selector
        .match_labels
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    StatefulSetView {
        replicas,
        ready_replicas: status.ready_replicas.unwrap_or(0),
        settled,
        selector,
    }
}

/// The ordinal of `claim` if it is `data-<statefulset>-<ordinal>`.
pub fn claim_ordinal(statefulset: &str, claim: &str) -> Option<i32> {
    let n = claim
        .strip_prefix("data-")?
        .strip_prefix(statefulset)?
        .strip_prefix('-')?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse().ok()
}

fn params() -> PatchParams {
    PatchParams {
        field_manager: Some(MANAGER.into()),
        ..Default::default()
    }
}

fn not_found(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(status) if status.code == 404)
}

impl Kubernetes for KubeApi {
    async fn cluster(&self) -> anyhow::Result<TideDBCluster> {
        Ok(self.clusters.get(&self.name).await?)
    }

    async fn stateful_set(&self, name: &str) -> anyhow::Result<StatefulSetView> {
        Ok(view(&self.statefulsets.get(name).await?))
    }

    async fn scale(&self, name: &str, replicas: i32) -> anyhow::Result<()> {
        let patch = json!({ "spec": { "replicas": replicas } });
        self.statefulsets
            .patch_scale(name, &params(), &Patch::Merge(&patch))
            .await?;
        Ok(())
    }

    async fn claims(&self, statefulset: &str) -> anyhow::Result<Vec<Claim>> {
        let list = self.claims.list(&ListParams::default()).await?;
        Ok(list
            .items
            .into_iter()
            .filter_map(|pvc| {
                let name = pvc.metadata.name.clone()?;
                let ordinal = claim_ordinal(statefulset, &name)?;
                Some(Claim {
                    name,
                    ordinal,
                    terminating: pvc.metadata.deletion_timestamp.is_some(),
                })
            })
            .collect())
    }

    async fn delete_claim(&self, name: &str) -> anyhow::Result<()> {
        match self.claims.delete(name, &DeleteParams::default()).await {
            Err(e) if !not_found(&e) => Err(e.into()),
            _ => Ok(()),
        }
    }

    async fn set_status(&self, status: &TideDBClusterStatus) -> anyhow::Result<()> {
        // A merge patch: fields set to null (such as a cleared `decommissioning`) are removed.
        let patch = json!({ "status": status });
        self.clusters
            .patch_status(&self.name, &params(), &Patch::Merge(&patch))
            .await?;
        Ok(())
    }

    async fn event(&self, warning: bool, reason: &str, note: &str) {
        let cluster = match self.clusters.get(&self.name).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, reason, "cannot record an event");
                return;
            }
        };
        let event = Event {
            type_: if warning {
                EventType::Warning
            } else {
                EventType::Normal
            },
            reason: reason.into(),
            note: Some(note.chars().take(1000).collect()),
            action: "Scale".into(),
            secondary: None,
        };
        if let Err(e) = self
            .recorder
            .publish(&event, &cluster.object_ref(&()))
            .await
        {
            tracing::warn!(error = %e, reason, "cannot record an event");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::apps::v1::{StatefulSetSpec, StatefulSetStatus};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;

    #[test]
    fn claim_names() {
        assert_eq!(claim_ordinal("tidedb", "data-tidedb-3"), Some(3));
        assert_eq!(claim_ordinal("tidedb", "data-tidedb-12"), Some(12));
        assert_eq!(claim_ordinal("tidedb", "data-tidedb-x"), None);
        assert_eq!(claim_ordinal("tidedb", "data-tidedb-"), None);
        assert_eq!(claim_ordinal("tidedb", "data-tidedb2-1"), None);
        assert_eq!(claim_ordinal("tidedb", "data-other-1"), None);
        assert_eq!(claim_ordinal("tidedb", "logs-tidedb-1"), None);
    }

    fn sts(generation: i64, status: StatefulSetStatus) -> StatefulSet {
        let mut s = StatefulSet {
            spec: Some(StatefulSetSpec {
                replicas: Some(3),
                selector: LabelSelector {
                    match_labels: Some(
                        [("b".to_string(), "2".to_string()), ("a".into(), "1".into())].into(),
                    ),
                    ..Default::default()
                },
                ..Default::default()
            }),
            status: Some(status),
            ..Default::default()
        };
        s.metadata.generation = Some(generation);
        s
    }

    fn settled_status() -> StatefulSetStatus {
        StatefulSetStatus {
            observed_generation: Some(4),
            replicas: 3,
            ready_replicas: Some(3),
            updated_replicas: Some(3),
            current_revision: Some("r1".into()),
            update_revision: Some("r1".into()),
            ..Default::default()
        }
    }

    #[test]
    fn statefulset_view() {
        let v = view(&sts(4, settled_status()));
        assert_eq!(
            v,
            StatefulSetView {
                replicas: 3,
                ready_replicas: 3,
                settled: true,
                selector: "a=1,b=2".into()
            }
        );
        assert!(
            !view(&sts(5, settled_status())).settled,
            "spec not observed yet"
        );
        let mut rollout = settled_status();
        rollout.update_revision = Some("r2".into());
        rollout.updated_replicas = Some(1);
        assert!(!view(&sts(4, rollout)).settled, "rollout in progress");
        let mut extra = settled_status();
        extra.replicas = 4;
        assert!(!view(&sts(4, extra)).settled, "a removed pod still exists");
    }
}
