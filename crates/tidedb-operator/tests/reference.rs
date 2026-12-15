//! docs/deployment.md lists the operator's flags; this keeps the table in step with the binary.

use std::collections::BTreeSet;
use std::process::Command;

/// The flags (without `--help` and `--version`) and environment variables in `run --help`.
fn from_help() -> (BTreeSet<String>, BTreeSet<String>) {
    let out = Command::new(env!("CARGO_BIN_EXE_tidedb-operator"))
        .args(["run", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();
    // Option lines start with `-x, --name` or `--name`; descriptions may mention other flags.
    let flags = help
        .lines()
        .map(str::trim_start)
        .filter(|l| l.starts_with('-'))
        .filter_map(|l| l.split_whitespace().find(|w| w.starts_with("--")))
        .map(|w| w.trim_end_matches(',').to_string())
        .filter(|f| f != "--help" && f != "--version")
        .collect();
    // `[env: NAME=...]`, possibly wrapped over two lines.
    let joined = help.split_whitespace().collect::<Vec<_>>().join(" ");
    let envs = joined
        .split("[env: ")
        .skip(1)
        .filter_map(|rest| rest.split('=').next())
        .map(str::to_string)
        .collect();
    (flags, envs)
}

/// The flags and environment variables in the operator's table in docs/deployment.md.
fn from_docs() -> (BTreeSet<String>, BTreeSet<String>) {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/deployment.md"
    ))
    .unwrap();
    let rows: Vec<&str> = doc
        .lines()
        .skip_while(|l| !l.starts_with("| Flag | Environment variable | Meaning |"))
        .skip(2)
        .take_while(|l| l.starts_with('|'))
        .collect();
    assert!(rows.len() > 5, "the operator's flag table is missing");
    let quoted = |cell: &str| -> Vec<String> {
        cell.split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    };
    let (mut flags, mut envs) = (BTreeSet::new(), BTreeSet::new());
    for row in rows {
        let cells: Vec<&str> = row.split('|').collect();
        flags.extend(quoted(cells[1]));
        envs.extend(quoted(cells[2]));
    }
    (flags, envs)
}

#[test]
fn operator_flags_match_the_docs() {
    let (help_flags, help_envs) = from_help();
    let (doc_flags, doc_envs) = from_docs();
    assert!(help_flags.contains("--health-listen"), "{help_flags:?}");
    assert_eq!(
        doc_flags, help_flags,
        "docs/deployment.md and `tidedb-operator run --help` list different flags"
    );
    assert_eq!(
        doc_envs, help_envs,
        "docs/deployment.md and `tidedb-operator run --help` list different environment variables"
    );
}
