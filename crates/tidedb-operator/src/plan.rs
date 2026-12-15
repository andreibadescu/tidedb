//! The decision rules: from what the operator read, the one step to take next.
//!
//! This is a pure function, so every rule is unit-tested without Kubernetes or nodes. The rules,
//! in the order they are checked:
//!
//! 1. A pod recorded in `status.decommissioning` is still in the StatefulSet: follow its node
//!    (`left`: lower the replica count to the pod's ordinal; `leaving`: wait; `up`: send the
//!    decommission request, retry a failed one after a delay ([`RETRY_AFTER`]), or cancel the scale-in if
//!    `spec.replicas` went back up; anything else: wait and say why).
//! 2. The recorded pod is gone from the StatefulSet: delete its volume claims (one per claim
//!    template, one per pass), then clear the record.
//! 3. A claim above the replica count is still being deleted: wait.
//! 4. `spec.replicas` is above the replica count: raise it.
//! 5. `spec.replicas` is below it: if the gates hold, record the highest pod and its node.
//! 6. Otherwise the cluster is stable (or its pods are still starting).

use std::time::Duration;

use tidedb_types::api::MemberStatus;

use crate::crd::{Decommissioning, Phase};

/// How long the operator waits before it retries a decommission that failed.
pub const RETRY_AFTER: Duration = Duration::from_secs(30);

/// What the operator needs from the StatefulSet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatefulSetView {
    /// `spec.replicas`.
    pub replicas: i32,
    /// Pods that are ready.
    pub ready_replicas: i32,
    /// The StatefulSet controller has seen the latest spec, has exactly `replicas` pods, and no
    /// rollout is in progress.
    pub settled: bool,
    /// The pods' label selector, as `key=value,...`.
    pub selector: String,
    /// `metadata.resourceVersion`: a scale is refused if the StatefulSet changed since.
    pub resource_version: String,
    /// The names of `spec.volumeClaimTemplates`: a pod's claims are `<template>-<sts>-<ordinal>`.
    pub claim_templates: Vec<String>,
}

/// A volume claim of a StatefulSet pod (`<template>-<statefulset>-<ordinal>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub name: String,
    pub ordinal: i32,
    /// Deletion was requested; Kubernetes removes it once no pod uses it.
    pub terminating: bool,
}

/// The decommission request for the recorded node, as this operator process knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// No request sent by this process (or it succeeded).
    None,
    /// A request is open.
    Open,
    /// The last request failed `ago`.
    Failed { message: String, ago: Duration },
}

/// Everything the rules look at.
pub struct Observed<'a> {
    pub statefulset: &'a str,
    /// `spec.replicas` of the TideDBCluster.
    pub desired: i32,
    pub sts: &'a StatefulSetView,
    pub claims: &'a [Claim],
    /// The member list from `GET /v1/cluster`, or why it could not be read.
    pub members: Result<&'a [MemberStatus], &'a str>,
    /// `status.decommissioning` of the TideDBCluster.
    pub decommissioning: Option<&'a Decommissioning>,
    pub request: &'a Request,
    /// How long to wait before retrying a failed decommission ([`RETRY_AFTER`]).
    pub retry_after: Duration,
}

/// The one step to take next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Set the StatefulSet's replica count.
    Scale(i32),
    /// Record this pod and node in the status, then send the decommission request.
    Begin(Decommissioning),
    /// Send the decommission request for the recorded node (or join the one it is running).
    Send,
    /// Delete this volume claim.
    DeleteClaim(String),
    /// The recorded pod and its claims are gone: clear the record.
    Finish,
    /// `spec.replicas` went back up before the node started leaving: clear the record.
    Cancel,
    /// Nothing to do now: report the phase and why.
    Wait(Phase, String),
}

/// True if `member` is the node of `pod`: pods advertise `<pod>.<service>...:port`.
pub fn belongs_to(member: &MemberStatus, pod: &str) -> bool {
    member
        .address
        .strip_prefix(pod)
        .is_some_and(|rest| rest.starts_with('.'))
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

pub fn decide(o: &Observed) -> Step {
    if let Some(d) = o.decommissioning {
        return follow(o, d);
    }
    if let Some(c) = o
        .claims
        .iter()
        .find(|c| c.ordinal >= o.sts.replicas && c.terminating)
    {
        return Step::Wait(
            Phase::Waiting,
            format!("waiting until the volume claim {} is deleted", c.name),
        );
    }
    if o.desired > o.sts.replicas {
        return Step::Scale(o.desired);
    }
    if o.desired < o.sts.replicas {
        return match choose(o) {
            Ok(d) => Step::Begin(d),
            Err(why) => Step::Wait(
                Phase::Waiting,
                format!(
                    "scaling in from {} to {} replicas: {why}",
                    o.sts.replicas, o.desired
                ),
            ),
        };
    }
    if o.sts.ready_replicas < o.sts.replicas {
        return Step::Wait(
            Phase::ScalingOut,
            format!("{} of {} pods ready", o.sts.ready_replicas, o.sts.replicas),
        );
    }
    Step::Wait(
        Phase::Stable,
        format!("{} replicas, all ready", o.sts.replicas),
    )
}

/// Rules 1 and 2: a recorded pod.
fn follow(o: &Observed, d: &Decommissioning) -> Step {
    let pod = &d.pod;
    if d.ordinal >= o.sts.replicas {
        // Every claim of the removed pod, one per pass; claims already being deleted go on
        // their own once the pod is gone.
        return match o
            .claims
            .iter()
            .find(|c| c.ordinal == d.ordinal && !c.terminating)
        {
            Some(c) => Step::DeleteClaim(c.name.clone()),
            None => Step::Finish,
        };
    }
    let node = short(&d.node_id);
    if d.ordinal != o.sts.replicas - 1 {
        return Step::Wait(
            Phase::Waiting,
            format!(
                "{pod} was chosen for removal but the StatefulSet now has {} replicas; scale it \
                 back to {}",
                o.sts.replicas,
                d.ordinal + 1
            ),
        );
    }
    let members = match o.members {
        Ok(m) => m,
        Err(e) => {
            return Step::Wait(
                Phase::ScalingIn,
                format!("decommissioning {pod}: cannot read the member list: {e}"),
            );
        }
    };
    let status = members
        .iter()
        .find(|m| m.node_id == d.node_id)
        .map(|m| m.status.as_str());
    match (status, o.request) {
        (Some("left"), _) => Step::Scale(d.ordinal),
        (Some("leaving"), Request::Open) => Step::Wait(
            Phase::ScalingIn,
            format!("decommissioning {pod} (node {node}): handing its data over"),
        ),
        // A failed request is newer news than a member list that may lag a gossip round.
        (Some("leaving" | "up"), Request::Failed { message, ago })
            if *ago < o.retry_after && !(status == Some("up") && o.desired >= o.sts.replicas) =>
        {
            Step::Wait(
                Phase::ScalingIn,
                format!(
                    "decommissioning {pod} (node {node}) failed: {message}; retrying in {} s",
                    (o.retry_after - *ago).as_secs().max(1)
                ),
            )
        }
        (Some("leaving"), _) => Step::Send,
        (Some("up"), Request::Open) => Step::Wait(
            Phase::ScalingIn,
            format!("decommissioning {pod} (node {node}): request sent"),
        ),
        (Some("up"), _) if o.desired >= o.sts.replicas => Step::Cancel,
        (Some("up"), _) => Step::Send,
        (Some(other), _) => Step::Wait(
            Phase::Waiting,
            format!(
                "cannot decommission {pod}: its node {node} is {other}; bring it back, or remove \
                 it with `tidedb cluster remove` if it is gone for good"
            ),
        ),
        (None, _) => Step::Wait(
            Phase::Waiting,
            format!("cannot decommission {pod}: node {node} is not in the member list"),
        ),
    }
}

/// Rule 5: the gates for starting a decommission, and the pod to remove.
fn choose(o: &Observed) -> Result<Decommissioning, String> {
    let sts = o.sts;
    if !sts.settled {
        return Err(
            "waiting until the StatefulSet has settled (a rollout or update is in progress)".into(),
        );
    }
    let members = o
        .members
        .map_err(|e| format!("cannot read the member list: {e}"))?;
    let active: Vec<&MemberStatus> = members.iter().filter(|m| m.status != "left").collect();
    if let Some(m) = active.iter().find(|m| m.status != "up") {
        return Err(format!(
            "waiting until node {} ({}) is up; it is {}",
            short(&m.node_id),
            m.address,
            m.status
        ));
    }
    if active.len() != sts.replicas as usize {
        return Err(format!(
            "the member list has {} nodes that have not left, the StatefulSet {} pods",
            active.len(),
            sts.replicas
        ));
    }
    // After the member list, so that a down node is named rather than its pod's readiness.
    if sts.ready_replicas < sts.replicas {
        return Err(format!(
            "waiting until every pod is ready ({} of {})",
            sts.ready_replicas, sts.replicas
        ));
    }
    let mut victim = None;
    for ordinal in 0..sts.replicas {
        let pod = format!("{}-{ordinal}", o.statefulset);
        let nodes: Vec<&&MemberStatus> = active.iter().filter(|m| belongs_to(m, &pod)).collect();
        if nodes.len() != 1 {
            return Err(format!(
                "pod {pod} matches {} nodes in the member list",
                nodes.len()
            ));
        }
        victim = Some(Decommissioning {
            pod,
            ordinal,
            node_id: nodes[0].node_id.clone(),
        });
    }
    victim.ok_or_else(|| "the StatefulSet has no pods".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STS: &str = "tidedb";

    fn member(ordinal: i32, status: &str) -> MemberStatus {
        member_id(ordinal, status, &format!("node{ordinal}-0000"))
    }

    fn member_id(ordinal: i32, status: &str, id: &str) -> MemberStatus {
        MemberStatus {
            node_id: id.into(),
            address: format!("{STS}-{ordinal}.{STS}-peer.ns.svc.cluster.local:7070"),
            peer_address: String::new(),
            zone: String::new(),
            region: String::new(),
            status: status.into(),
            generation: 1,
            positions: 128,
            ring_share: 0.0,
        }
    }

    fn sts(replicas: i32, ready: i32) -> StatefulSetView {
        StatefulSetView {
            replicas,
            ready_replicas: ready,
            settled: true,
            selector: "app=tidedb".into(),
            resource_version: "1".into(),
            claim_templates: vec!["data".into()],
        }
    }

    fn claim(ordinal: i32, terminating: bool) -> Claim {
        named_claim("data", ordinal, terminating)
    }

    fn named_claim(template: &str, ordinal: i32, terminating: bool) -> Claim {
        Claim {
            name: format!("{template}-{STS}-{ordinal}"),
            ordinal,
            terminating,
        }
    }

    fn up(n: i32) -> Vec<MemberStatus> {
        (0..n).map(|i| member(i, "up")).collect()
    }

    fn record(ordinal: i32) -> Decommissioning {
        Decommissioning {
            pod: format!("{STS}-{ordinal}"),
            ordinal,
            node_id: format!("node{ordinal}-0000"),
        }
    }

    struct Case {
        desired: i32,
        sts: StatefulSetView,
        claims: Vec<Claim>,
        members: Result<Vec<MemberStatus>, String>,
        record: Option<Decommissioning>,
        request: Request,
    }

    impl Case {
        fn new(desired: i32, sts: StatefulSetView, members: Vec<MemberStatus>) -> Self {
            Case {
                desired,
                sts,
                claims: Vec::new(),
                members: Ok(members),
                record: None,
                request: Request::None,
            }
        }

        fn decide(&self) -> Step {
            decide(&Observed {
                statefulset: STS,
                desired: self.desired,
                sts: &self.sts,
                claims: &self.claims,
                members: match &self.members {
                    Ok(m) => Ok(m),
                    Err(e) => Err(e),
                },
                decommissioning: self.record.as_ref(),
                request: &self.request,
                retry_after: RETRY_AFTER,
            })
        }
    }

    fn waits(step: Step, phase: Phase, text: &str) {
        match step {
            Step::Wait(p, msg) => {
                assert_eq!(p, phase, "{msg}");
                assert!(msg.contains(text), "{msg:?} should contain {text:?}");
            }
            other => panic!("expected to wait ({text}), got {other:?}"),
        }
    }

    #[test]
    fn stable_and_starting() {
        waits(
            Case::new(3, sts(3, 3), up(3)).decide(),
            Phase::Stable,
            "3 replicas, all ready",
        );
        waits(
            Case::new(3, sts(3, 2), up(3)).decide(),
            Phase::ScalingOut,
            "2 of 3 pods ready",
        );
        // A stable cluster needs no member list.
        let mut c = Case::new(3, sts(3, 3), vec![]);
        c.members = Err("connection refused".into());
        waits(c.decide(), Phase::Stable, "all ready");
    }

    #[test]
    fn scale_out_raises_the_replica_count_without_the_member_list() {
        let mut c = Case::new(5, sts(3, 3), vec![]);
        c.members = Err("no endpoints".into());
        assert_eq!(c.decide(), Step::Scale(5));
    }

    #[test]
    fn scale_in_records_the_highest_pod_and_its_node() {
        assert_eq!(
            Case::new(3, sts(4, 4), up(4)).decide(),
            Step::Begin(record(3))
        );
        // By two: still the highest pod first, one at a time.
        assert_eq!(
            Case::new(3, sts(5, 5), up(5)).decide(),
            Step::Begin(record(4))
        );
    }

    #[test]
    fn scale_in_gates() {
        let mut down = up(4);
        down[1].status = "down".into();
        waits(
            Case::new(3, sts(4, 4), down).decide(),
            Phase::Waiting,
            "node node1-00",
        );
        let mut joining = up(4);
        joining[2].status = "joining".into();
        waits(
            Case::new(3, sts(4, 4), joining).decide(),
            Phase::Waiting,
            "it is joining",
        );
        let mut leaving = up(4);
        leaving[0].status = "leaving".into();
        waits(
            Case::new(3, sts(4, 4), leaving).decide(),
            Phase::Waiting,
            "it is leaving",
        );
        waits(
            Case::new(3, sts(4, 3), up(4)).decide(),
            Phase::Waiting,
            "every pod is ready (3 of 4)",
        );
        let mut rollout = sts(4, 4);
        rollout.settled = false;
        waits(
            Case::new(3, rollout, up(4)).decide(),
            Phase::Waiting,
            "settled",
        );
        // A member list that does not know every pod (a node that just restarted).
        waits(
            Case::new(3, sts(4, 4), up(3)).decide(),
            Phase::Waiting,
            "3 nodes that have not left",
        );
        let mut c = Case::new(3, sts(4, 4), vec![]);
        c.members = Err("timed out".into());
        waits(
            c.decide(),
            Phase::Waiting,
            "cannot read the member list: timed out",
        );
        // Two members claim the same pod.
        let mut twice = up(3);
        twice.push(member_id(2, "up", "other-0000"));
        waits(
            Case::new(3, sts(4, 4), twice).decide(),
            Phase::Waiting,
            "matches 2 nodes",
        );
    }

    #[test]
    fn a_left_member_with_the_same_address_is_ignored() {
        // tidedb-3 was removed once (its old node is remembered as left) and scaled out again.
        let mut members = up(4);
        members.push(member_id(3, "left", "old3-0000"));
        assert_eq!(
            Case::new(3, sts(4, 4), members.clone()).decide(),
            Step::Begin(record(3))
        );
        // While the new tidedb-3 has not joined, the old left node never makes it look gone.
        members.remove(3);
        waits(
            Case::new(4, sts(4, 3), members.clone()).decide(),
            Phase::ScalingOut,
            "3 of 4",
        );
        waits(
            Case::new(3, sts(4, 4), members).decide(),
            Phase::Waiting,
            "3 nodes",
        );
    }

    #[test]
    fn follows_the_recorded_node() {
        let mut c = Case::new(3, sts(4, 4), up(4));
        c.record = Some(record(3));
        // up, nothing sent yet: send.
        assert_eq!(c.decide(), Step::Send);
        c.request = Request::Open;
        waits(c.decide(), Phase::ScalingIn, "request sent");
        // leaving: wait while the request is open, send (join) it otherwise.
        c.members.as_mut().unwrap()[3].status = "leaving".into();
        waits(c.decide(), Phase::ScalingIn, "handing its data over");
        c.request = Request::None;
        assert_eq!(c.decide(), Step::Send);
        // left: lower the replica count to its ordinal.
        c.members.as_mut().unwrap()[3].status = "left".into();
        assert_eq!(c.decide(), Step::Scale(3));
        c.desired = 4;
        assert_eq!(
            c.decide(),
            Step::Scale(3),
            "a node that left is removed anyway"
        );
    }

    #[test]
    fn failed_decommission_waits_then_retries() {
        let mut c = Case::new(3, sts(4, 4), up(4));
        c.record = Some(record(3));
        c.request = Request::Failed {
            message: "decommission aborted: 2 ranges could not be handed over".into(),
            ago: Duration::from_secs(10),
        };
        waits(
            c.decide(),
            Phase::ScalingIn,
            "2 ranges could not be handed over; retrying in 20 s",
        );
        c.request = Request::Failed {
            message: "x".into(),
            ago: RETRY_AFTER,
        };
        assert_eq!(c.decide(), Step::Send);
        // The member list may still show the node leaving right after it went back up: wait,
        // do not send again, until the retry delay has passed.
        c.members.as_mut().unwrap()[3].status = "leaving".into();
        c.request = Request::Failed {
            message: "aborted".into(),
            ago: Duration::from_secs(1),
        };
        waits(c.decide(), Phase::ScalingIn, "failed: aborted");
        c.desired = 4;
        waits(c.decide(), Phase::ScalingIn, "failed: aborted");
    }

    #[test]
    fn raising_replicas_cancels_a_scale_in_that_has_not_started() {
        let mut c = Case::new(4, sts(4, 4), up(4));
        c.record = Some(record(3));
        assert_eq!(c.decide(), Step::Cancel);
        c.request = Request::Failed {
            message: "x".into(),
            ago: Duration::from_secs(1),
        };
        assert_eq!(c.decide(), Step::Cancel);
        c.request = Request::Open;
        waits(c.decide(), Phase::ScalingIn, "request sent");
        c.request = Request::None;
        c.members.as_mut().unwrap()[3].status = "leaving".into();
        assert_eq!(
            c.decide(),
            Step::Send,
            "a node that started leaving is not cancelled"
        );
    }

    #[test]
    fn a_recorded_node_that_is_down_or_missing_blocks() {
        let mut c = Case::new(3, sts(4, 4), up(4));
        c.record = Some(record(3));
        c.members.as_mut().unwrap()[3].status = "down".into();
        waits(c.decide(), Phase::Waiting, "is down");
        c.members.as_mut().unwrap().pop();
        waits(c.decide(), Phase::Waiting, "not in the member list");
        c.members = Err("refused".into());
        waits(
            c.decide(),
            Phase::ScalingIn,
            "cannot read the member list: refused",
        );
        // Someone scaled the StatefulSet up meanwhile: never remove a pod that was not chosen.
        let mut c = Case::new(3, sts(5, 5), up(5));
        c.record = Some(record(3));
        c.members.as_mut().unwrap()[3].status = "left".into();
        waits(c.decide(), Phase::Waiting, "scale it back to 4");
    }

    #[test]
    fn after_removal_the_claim_is_deleted_then_the_record_cleared() {
        let mut c = Case::new(3, sts(3, 3), up(3));
        c.record = Some(record(3));
        c.claims = vec![claim(0, false), claim(3, false)];
        assert_eq!(c.decide(), Step::DeleteClaim("data-tidedb-3".into()));
        c.claims = vec![claim(0, false), claim(3, true)];
        assert_eq!(c.decide(), Step::Finish);
        c.claims = vec![claim(0, false)];
        assert_eq!(c.decide(), Step::Finish);
        // The member list is not needed for this.
        c.members = Err("refused".into());
        assert_eq!(c.decide(), Step::Finish);
    }

    #[test]
    fn every_claim_of_the_removed_pod_is_deleted() {
        // Two claim templates: both claims of tidedb-3 go, one per pass, and no other claim.
        let mut c = Case::new(3, sts(3, 3), up(3));
        c.record = Some(record(3));
        c.claims = vec![
            named_claim("logs", 2, false),
            named_claim("logs", 3, false),
            named_claim("store", 2, false),
            named_claim("store", 3, false),
        ];
        assert_eq!(c.decide(), Step::DeleteClaim("logs-tidedb-3".into()));
        c.claims[1].terminating = true;
        assert_eq!(c.decide(), Step::DeleteClaim("store-tidedb-3".into()));
        c.claims[3].terminating = true;
        assert_eq!(c.decide(), Step::Finish);
        // No claim templates (no persistent volumes): nothing to delete.
        c.claims.clear();
        assert_eq!(c.decide(), Step::Finish);
    }

    #[test]
    fn claims_being_deleted_hold_back_the_next_step() {
        let mut c = Case::new(4, sts(3, 3), up(3));
        c.claims = vec![claim(3, true)];
        waits(c.decide(), Phase::Waiting, "data-tidedb-3 is deleted");
        // Claims of other projects' pods or of running pods do not matter.
        c.claims = vec![claim(2, true)];
        assert_eq!(c.decide(), Step::Scale(4));
    }

    #[test]
    fn pods_are_matched_by_address_prefix() {
        let m = member(1, "up");
        assert!(belongs_to(&m, "tidedb-1"));
        assert!(!belongs_to(&m, "tidedb-"));
        let mut m10 = member(1, "up");
        m10.address = "tidedb-10.peer:7070".into();
        assert!(!belongs_to(&m10, "tidedb-1"));
        assert!(belongs_to(&m10, "tidedb-10"));
    }
}
