//! Spec, topology and write-scope validation for a dag run.
//!
//! Pure: no I/O. A graph is node ids plus, per node, the ids it depends on.
//! A layer is a node's longest path from a parentless node; it orders work and
//! never gates it. Two nodes in the same layer can be started at once, so they
//! must not share a write scope.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Criterion {
    pub id: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeSpec {
    pub id: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub write_scope: Vec<String>,
    #[serde(default)]
    pub read_only: bool,
    /// `work` (default) or `verify`.
    #[serde(default = "default_kind")]
    pub kind: String,
}

fn default_kind() -> String {
    "work".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Spec {
    pub goal: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<Criterion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_repair_cycles: Option<u32>,
    pub nodes: Vec<NodeSpec>,
}

/// What `dag-run extend --spec FILE` reads: nodes to add to a finished run
/// and, optionally, goal criteria the run does not have yet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Extension {
    #[serde(default)]
    pub criteria: Vec<Criterion>,
    pub nodes: Vec<NodeSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Problem {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
}

impl Problem {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            nodes: Vec::new(),
        }
    }
    fn with_nodes(code: &str, message: impl Into<String>, nodes: Vec<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            nodes,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Validation {
    pub ok: bool,
    pub problems: Vec<Problem>,
    pub layers: Vec<Vec<String>>,
    pub order: Vec<String>,
}

impl Validation {
    pub fn codes(&self) -> Vec<&str> {
        self.problems.iter().map(|p| p.code.as_str()).collect()
    }
}

/// Longest-path layer per node and the nodes left unplaced (on or below a cycle).
pub fn layer_of(
    ids: &[String],
    parents: &BTreeMap<String, Vec<String>>,
) -> (BTreeMap<String, usize>, Vec<String>) {
    let known: BTreeSet<&String> = ids.iter().collect();
    let mut placed: BTreeMap<String, usize> = BTreeMap::new();
    let mut remaining: Vec<String> = ids.to_vec();
    let mut depth = 0usize;
    loop {
        if remaining.is_empty() {
            break;
        }
        let ready: Vec<String> = remaining
            .iter()
            .filter(|node| {
                parents
                    .get(*node)
                    .map(|ps| {
                        ps.iter()
                            .filter(|p| known.contains(p))
                            .all(|p| placed.contains_key(p) || p == *node)
                            && !ps.iter().any(|p| p == *node)
                    })
                    .unwrap_or(true)
            })
            .cloned()
            .collect();
        if ready.is_empty() {
            break;
        }
        for node in &ready {
            placed.insert(node.clone(), depth);
        }
        remaining.retain(|n| !placed.contains_key(n));
        depth += 1;
    }
    (placed, remaining)
}

pub fn layers(ids: &[String], parents: &BTreeMap<String, Vec<String>>) -> Option<Vec<Vec<String>>> {
    let (placed, stuck) = layer_of(ids, parents);
    if !stuck.is_empty() {
        return None;
    }
    let depth = placed.values().max().map(|m| m + 1).unwrap_or(0);
    let mut out = vec![Vec::new(); depth];
    for id in ids {
        if let Some(l) = placed.get(id) {
            out[*l].push(id.clone());
        }
    }
    Some(out)
}

/// Normalized scope entry. A glob entry is reduced to the directory prefix
/// before its first `*`, `?` or `[`; a literal stays a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeEntry {
    pub raw: String,
    pub prefix: String,
    pub glob: bool,
}

pub fn normalize_scope(raw: &str) -> ScopeEntry {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    let glob_at = s.find(['*', '?', '[']);
    match glob_at {
        Some(idx) => {
            let mut prefix = s[..idx].to_string();
            if let Some(stripped) = prefix.strip_suffix('/') {
                prefix = stripped.to_string();
            }
            ScopeEntry {
                raw: raw.to_string(),
                prefix,
                glob: true,
            }
        }
        None => {
            let prefix = if s == "." { String::new() } else { s.clone() };
            ScopeEntry {
                raw: raw.to_string(),
                prefix,
                glob: false,
            }
        }
    }
}

fn prefix_covers(dir: &str, path: &str) -> bool {
    if dir.is_empty() {
        return true;
    }
    path == dir || path.starts_with(&format!("{dir}/"))
}

/// True when two write-scope entries can name the same file or directory.
/// Conservative: a directory entry covers everything under it, and two glob
/// entries overlap when one prefix covers the other.
pub fn scope_entries_overlap(a: &ScopeEntry, b: &ScopeEntry) -> bool {
    match (a.glob, b.glob) {
        (false, false) => {
            prefix_covers(&a.prefix, &b.prefix) || prefix_covers(&b.prefix, &a.prefix)
        }
        // `src/**` overlaps `src/a.ts` and `src/**/*`; `src/a/*` does not overlap `src/b/*`.
        (true, _) => prefix_covers(&a.prefix, &b.prefix) || prefix_covers(&b.prefix, &a.prefix),
        (_, true) => prefix_covers(&a.prefix, &b.prefix) || prefix_covers(&b.prefix, &a.prefix),
    }
}

/// Two write scopes overlap when any entry pair overlaps. Empty scopes never
/// overlap (a node that declared nothing is not held).
pub fn scopes_overlap(a: &[String], b: &[String]) -> Option<(String, String)> {
    for x in a {
        let nx = normalize_scope(x);
        for y in b {
            let ny = normalize_scope(y);
            if scope_entries_overlap(&nx, &ny) {
                return Some((x.clone(), y.clone()));
            }
        }
    }
    None
}

/// Validate a spec. Returns every problem it can name, not only the first.
pub fn validate(spec: &Spec) -> Validation {
    let mut problems: Vec<Problem> = Vec::new();
    let ids: Vec<String> = spec.nodes.iter().map(|n| n.id.clone()).collect();

    if ids.is_empty() {
        problems.push(Problem::new("no_nodes", "a run needs at least one node"));
    }
    let mut seen: BTreeSet<&String> = BTreeSet::new();
    let mut dupes: Vec<String> = Vec::new();
    for id in &ids {
        if id.trim().is_empty() {
            problems.push(Problem::new("empty_id", "every node needs an id"));
        } else if !seen.insert(id) {
            dupes.push(id.clone());
        }
    }
    if !dupes.is_empty() {
        problems.push(Problem::with_nodes(
            "duplicate_id",
            "node ids must be unique",
            dupes,
        ));
    }
    let known: BTreeSet<&String> = ids.iter().collect();
    let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in &spec.nodes {
        let mut ps: Vec<String> = Vec::new();
        for dep in &node.depends_on {
            if dep == &node.id {
                problems.push(Problem::with_nodes(
                    "self_dependency",
                    format!("node `{}` depends on itself", node.id),
                    vec![node.id.clone()],
                ));
                continue;
            }
            if !known.contains(dep) {
                problems.push(Problem::with_nodes(
                    "unknown_dependency",
                    format!("node `{}` depends on unknown node `{dep}`", node.id),
                    vec![node.id.clone(), dep.clone()],
                ));
                continue;
            }
            if !ps.contains(dep) {
                ps.push(dep.clone());
            }
        }
        parents.insert(node.id.clone(), ps);
    }

    // Read-only nodes declare no write scope; empty prompt is a warning-level
    // smell kept as a problem only for verify nodes (they must be checkable).
    for node in &spec.nodes {
        if node.read_only && !node.write_scope.is_empty() {
            problems.push(Problem::with_nodes(
                "read_only_with_scope",
                format!("node `{}` is read_only and declares a write_scope", node.id),
                vec![node.id.clone()],
            ));
        }
        if node.kind != "work" && node.kind != "verify" {
            problems.push(Problem::with_nodes(
                "unknown_kind",
                format!(
                    "node `{}` has unknown kind `{}` (work|verify)",
                    node.id, node.kind
                ),
                vec![node.id.clone()],
            ));
        }
    }

    // Verify nodes: exactly one, and it depends on every other node so it runs last.
    let verifies: Vec<&NodeSpec> = spec.nodes.iter().filter(|n| n.kind == "verify").collect();
    if verifies.is_empty() {
        problems.push(Problem::new(
            "no_verify_node",
            "a run needs one node with kind `verify`",
        ));
    } else if verifies.len() > 1 {
        problems.push(Problem::with_nodes(
            "multiple_verify_nodes",
            "a run has exactly one verify node",
            verifies.iter().map(|n| n.id.clone()).collect(),
        ));
    } else {
        let v = verifies[0];
        let missing: Vec<String> = spec
            .nodes
            .iter()
            .filter(|n| n.id != v.id && !v.depends_on.contains(&n.id))
            .map(|n| n.id.clone())
            .collect();
        if !missing.is_empty() {
            let mut nodes = missing.clone();
            nodes.push(v.id.clone());
            problems.push(Problem::with_nodes(
                "verify_not_terminal",
                format!("verify node `{}` must depend on every other node", v.id),
                nodes,
            ));
        }
    }

    let (placed, stuck) = layer_of(&ids, &parents);
    let mut layer_list: Vec<Vec<String>> = Vec::new();
    if !stuck.is_empty() {
        problems.push(Problem::with_nodes(
            "cycle",
            "the graph has a cycle; these nodes can never start",
            stuck.clone(),
        ));
    } else {
        let depth = placed.values().max().map(|m| m + 1).unwrap_or(0);
        layer_list = vec![Vec::new(); depth];
        for id in &ids {
            if let Some(l) = placed.get(id) {
                layer_list[*l].push(id.clone());
            }
        }
        // Same layer = can start at the same time: write scopes must be disjoint.
        for layer in &layer_list {
            for (i, a_id) in layer.iter().enumerate() {
                let Some(a) = spec.nodes.iter().find(|n| &n.id == a_id) else {
                    continue;
                };
                for b_id in layer.iter().skip(i + 1) {
                    let Some(b) = spec.nodes.iter().find(|n| &n.id == b_id) else {
                        continue;
                    };
                    if a.read_only || b.read_only {
                        continue;
                    }
                    if let Some((x, y)) = scopes_overlap(&a.write_scope, &b.write_scope) {
                        problems.push(Problem::with_nodes(
                            "shared_write_scope",
                            format!(
                                "nodes `{}` and `{}` can run at the same time and share write scope (`{x}` vs `{y}`); add an edge or one owner",
                                a.id, b.id
                            ),
                            vec![a.id.clone(), b.id.clone()],
                        ));
                    }
                }
            }
        }
    }

    let order: Vec<String> = layer_list.iter().flatten().cloned().collect();
    Validation {
        ok: problems.is_empty(),
        problems,
        layers: layer_list,
        order,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, deps: &[&str], scope: &[&str]) -> NodeSpec {
        NodeSpec {
            id: id.into(),
            prompt: format!("do {id}"),
            category: Some("deep".into()),
            role: None,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            write_scope: scope.iter().map(|s| s.to_string()).collect(),
            read_only: false,
            kind: "work".into(),
        }
    }

    fn verify(deps: &[&str]) -> NodeSpec {
        NodeSpec {
            id: "verify".into(),
            prompt: "check the goal".into(),
            category: Some("deep".into()),
            role: Some("verify".into()),
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            write_scope: vec![],
            read_only: true,
            kind: "verify".into(),
        }
    }

    fn spec(nodes: Vec<NodeSpec>) -> Spec {
        Spec {
            goal: "g".into(),
            criteria: vec![],
            workspace: None,
            max_repair_cycles: None,
            nodes,
        }
    }

    #[test]
    fn layers_follow_longest_path() {
        let s = spec(vec![
            node("a", &[], &["src/a"]),
            node("b", &[], &["src/b"]),
            node("c", &["a"], &["src/c"]),
            node("d", &["a", "b"], &["src/d"]),
            verify(&["a", "b", "c", "d"]),
        ]);
        let v = validate(&s);
        assert!(v.ok, "{:?}", v.problems);
        assert_eq!(v.layers[0], vec!["a", "b"]);
        assert_eq!(v.layers[1], vec!["c", "d"]);
        assert_eq!(v.layers[2], vec!["verify"]);
    }

    #[test]
    fn same_layer_shared_write_scope_is_refused() {
        let s = spec(vec![
            node("a", &[], &["src/**"]),
            node("b", &[], &["src/a.ts"]),
            verify(&["a", "b"]),
        ]);
        let v = validate(&s);
        assert!(!v.ok);
        assert!(
            v.codes().contains(&"shared_write_scope"),
            "{:?}",
            v.problems
        );
    }

    #[test]
    fn shared_scope_is_fine_when_an_edge_orders_the_nodes() {
        let s = spec(vec![
            node("a", &[], &["src/x.rs"]),
            node("b", &["a"], &["src/x.rs"]),
            verify(&["a", "b"]),
        ]);
        let v = validate(&s);
        assert!(v.ok, "{:?}", v.problems);
    }

    #[test]
    fn disjoint_scopes_in_one_layer_are_fine() {
        let s = spec(vec![
            node("a", &[], &["src/a/**"]),
            node("b", &[], &["src/b/**"]),
            verify(&["a", "b"]),
        ]);
        assert!(validate(&s).ok);
    }

    #[test]
    fn cycles_unknown_edges_and_self_edges_are_named() {
        let s = spec(vec![
            node("a", &["b"], &["x"]),
            node("b", &["a"], &["y"]),
            node("c", &["zz"], &["z"]),
            NodeSpec {
                depends_on: vec!["c".into()],
                ..node("c2", &[], &["w"])
            },
            verify(&["a", "b", "c", "c2"]),
        ]);
        let v = validate(&s);
        let codes = v.codes();
        assert!(codes.contains(&"unknown_dependency"));
        assert!(codes.contains(&"cycle"));
        let selfy = spec(vec![node("a", &["a"], &["x"]), verify(&["a"])]);
        assert!(validate(&selfy).codes().contains(&"self_dependency"));
    }

    #[test]
    fn verify_must_be_one_and_last() {
        let none = spec(vec![node("a", &[], &["x"])]);
        assert!(validate(&none).codes().contains(&"no_verify_node"));
        let not_last = spec(vec![node("a", &[], &["x"]), verify(&[])]);
        assert!(validate(&not_last).codes().contains(&"verify_not_terminal"));
    }

    #[test]
    fn read_only_with_scope_is_refused() {
        let mut v = verify(&["a"]);
        v.write_scope = vec!["src/x".into()];
        let s = spec(vec![node("a", &[], &["x"]), v]);
        assert!(validate(&s).codes().contains(&"read_only_with_scope"));
    }

    #[test]
    fn glob_overlap_rules() {
        assert!(scopes_overlap(&["src/**".into()], &["src/a/b.ts".into()]).is_some());
        assert!(scopes_overlap(&["src".into()], &["src/a.rs".into()]).is_some());
        assert!(scopes_overlap(&["src/a/*".into()], &["src/a/b/*".into()]).is_some());
        assert!(scopes_overlap(&["src/a/**".into()], &["src/b/**".into()]).is_none());
        assert!(scopes_overlap(&["src/a.ts".into()], &["src/ab.ts".into()]).is_none());
        assert!(scopes_overlap(&["docs/*.md".into()], &["src/**".into()]).is_none());
    }
}
