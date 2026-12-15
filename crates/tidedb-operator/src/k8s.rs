//! [`Kubernetes`] over the real API server, with `kube`.

use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kube::api::{Api, DeleteParams, ListParams, Patch, PatchParams};
use kube::runtime::events::{Event, EventType, Recorder, Reporter};
use kube::{Client, Resource};
use serde_json::json;

use crate::crd::{TideDBCluster, TideDBClusterStatus};
use crate::plan::{Claim, StatefulSetView};
use crate::reconcile::{Conflict, Kubernetes};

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

/// The StatefulSet's replica count, readiness, selector, version and claim templates.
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
    let claim_templates = spec
        .volume_claim_templates
        .unwrap_or_default()
        .into_iter()
        .filter_map(|t| t.metadata.name)
        .collect();
    StatefulSetView {
        replicas,
        ready_replicas: status.ready_replicas.unwrap_or(0),
        settled,
        selector,
        resource_version: sts.metadata.resource_version.clone().unwrap_or_default(),
        claim_templates,
    }
}

/// The ordinal of `claim` if it is `<template>-<statefulset>-<ordinal>` for one of the
/// StatefulSet's claim `templates`, with the ordinal written as Kubernetes writes it.
pub fn claim_ordinal(statefulset: &str, templates: &[String], claim: &str) -> Option<i32> {
    templates.iter().find_map(|template| {
        let n = claim
            .strip_prefix(template.as_str())?
            .strip_prefix('-')?
            .strip_prefix(statefulset)?
            .strip_prefix('-')?;
        let digits = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        if !digits || (n.len() > 1 && n.starts_with('0')) {
            return None;
        }
        n.parse().ok()
    })
}

/// The status patch: the new status, applied only if the resource still has `resource_version`.
/// A merge patch, so fields set to null (such as a cleared `decommissioning`) are removed.
pub fn status_patch(status: &TideDBClusterStatus, resource_version: &str) -> serde_json::Value {
    json!({ "metadata": { "resourceVersion": resource_version }, "status": status })
}

/// The scale patch: the new replica count, applied only if the StatefulSet still has
/// `resource_version` (the scale subresource carries the StatefulSet's version).
pub fn scale_patch(replicas: i32, resource_version: &str) -> serde_json::Value {
    json!({ "metadata": { "resourceVersion": resource_version }, "spec": { "replicas": replicas } })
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

/// A 409 from a write with a resourceVersion becomes [`Conflict`]; other errors stay.
fn conflict_or(e: kube::Error, object: &str) -> anyhow::Error {
    match &e {
        kube::Error::Api(status) if status.code == 409 => Conflict(object.to_string()).into(),
        _ => e.into(),
    }
}

impl Kubernetes for KubeApi {
    async fn cluster(&self) -> anyhow::Result<TideDBCluster> {
        Ok(self.clusters.get(&self.name).await?)
    }

    async fn stateful_set(&self, name: &str) -> anyhow::Result<StatefulSetView> {
        Ok(view(&self.statefulsets.get(name).await?))
    }

    async fn scale(&self, name: &str, replicas: i32, resource_version: &str) -> anyhow::Result<()> {
        let patch = scale_patch(replicas, resource_version);
        self.statefulsets
            .patch_scale(name, &params(), &Patch::Merge(&patch))
            .await
            .map_err(|e| conflict_or(e, &format!("the StatefulSet {name}")))?;
        Ok(())
    }

    async fn claims(&self, statefulset: &str, templates: &[String]) -> anyhow::Result<Vec<Claim>> {
        if templates.is_empty() {
            return Ok(Vec::new());
        }
        let list = self.claims.list(&ListParams::default()).await?;
        let mut claims: Vec<Claim> = list
            .items
            .into_iter()
            .filter_map(|pvc| {
                let name = pvc.metadata.name.clone()?;
                let ordinal = claim_ordinal(statefulset, templates, &name)?;
                Some(Claim {
                    name,
                    ordinal,
                    terminating: pvc.metadata.deletion_timestamp.is_some(),
                })
            })
            .collect();
        claims.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(claims)
    }

    async fn delete_claim(&self, name: &str) -> anyhow::Result<()> {
        match self.claims.delete(name, &DeleteParams::default()).await {
            Err(e) if !not_found(&e) => Err(e.into()),
            _ => Ok(()),
        }
    }

    async fn set_status(
        &self,
        status: &TideDBClusterStatus,
        resource_version: &str,
    ) -> anyhow::Result<String> {
        let patch = status_patch(status, resource_version);
        let written = self
            .clusters
            .patch_status(&self.name, &params(), &Patch::Merge(&patch))
            .await
            .map_err(|e| conflict_or(e, &format!("the TideDBCluster {}", self.name)))?;
        written
            .metadata
            .resource_version
            .ok_or_else(|| anyhow::anyhow!("the API server returned no resourceVersion"))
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
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};

    #[test]
    fn claim_names() {
        let data = ["data".to_string()];
        let ordinal = |claim| claim_ordinal("tidedb", &data, claim);
        assert_eq!(ordinal("data-tidedb-3"), Some(3));
        assert_eq!(ordinal("data-tidedb-12"), Some(12));
        assert_eq!(ordinal("data-tidedb-0"), Some(0));
        assert_eq!(ordinal("data-tidedb-x"), None);
        assert_eq!(ordinal("data-tidedb-"), None);
        assert_eq!(
            ordinal("data-tidedb-03"),
            None,
            "Kubernetes writes no leading zero"
        );
        assert_eq!(ordinal("data-tidedb2-1"), None);
        assert_eq!(ordinal("data-other-1"), None);
        assert_eq!(ordinal("logs-tidedb-1"), None);
        assert_eq!(ordinal("datatidedb-1"), None);
        // The templates decide: other names, several templates, none at all.
        let two = ["store".to_string(), "logs".to_string()];
        assert_eq!(claim_ordinal("tidedb", &two, "store-tidedb-3"), Some(3));
        assert_eq!(claim_ordinal("tidedb", &two, "logs-tidedb-4"), Some(4));
        assert_eq!(claim_ordinal("tidedb", &two, "data-tidedb-3"), None);
        assert_eq!(claim_ordinal("tidedb", &[], "data-tidedb-3"), None);
    }

    #[test]
    fn writes_carry_the_resource_version() {
        let status = TideDBClusterStatus {
            replicas: Some(4),
            ..Default::default()
        };
        let patch = status_patch(&status, "812");
        assert_eq!(patch["metadata"], json!({ "resourceVersion": "812" }));
        assert_eq!(patch["status"]["replicas"], 4);
        // A cleared field is sent as null, so the merge patch removes it.
        assert!(patch["status"]["decommissioning"].is_null());
        assert!(
            patch["status"]
                .as_object()
                .unwrap()
                .contains_key("decommissioning")
        );
        assert_eq!(
            scale_patch(3, "77"),
            json!({ "metadata": { "resourceVersion": "77" }, "spec": { "replicas": 3 } })
        );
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
                volume_claim_templates: Some(vec![
                    PersistentVolumeClaim {
                        metadata: ObjectMeta {
                            name: Some("store".into()),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    PersistentVolumeClaim {
                        metadata: ObjectMeta {
                            name: Some("logs".into()),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            }),
            status: Some(status),
            ..Default::default()
        };
        s.metadata.generation = Some(generation);
        s.metadata.resource_version = Some("4711".into());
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
                selector: "a=1,b=2".into(),
                resource_version: "4711".into(),
                claim_templates: vec!["store".into(), "logs".into()],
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
