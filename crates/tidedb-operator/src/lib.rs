//! The TideDB operator: scales a TideDB cluster on Kubernetes, decommissioning nodes before it
//! removes their pods.
//!
//! In plain words: an operator is a program that runs in the Kubernetes cluster, watches a
//! resource that says what the user wants (here a [`crd::TideDBCluster`] with the number of
//! nodes) and changes the cluster one step at a time until it matches. Each pass reads the
//! current state ([`reconcile`]) and picks one step ([`plan`]), so the operator can be
//! restarted at any point.

pub mod crd;
pub mod health;
pub mod k8s;
pub mod nodes;
pub mod plan;
pub mod reconcile;
