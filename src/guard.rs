//! Runtime write-scope guard: may the node bound to this child write `path`?
//!
//! The run record already refuses overlapping scopes at define time; this is
//! the enforcement half. A child is bound by the `DAG_RUN_BINDING=<run>/<node>`
//! variable the executor sets, and a `pre_tool_call` hook asks `dag-run
//! scope-check` before every `write_file` / `patch`.
//!
//! Fail closed inside the run workspace and the run state directory: a node
//! with no declared scope, or a `read_only` node, may write only its own
//! handoff file. Paths outside both are not this guard's business.

use std::path::{Component, Path, PathBuf};

use crate::spec::normalize_scope;
use crate::state::{self, Result, RunRecord};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub allowed: bool,
    pub reason: String,
}

impl Decision {
    fn allow(reason: impl Into<String>) -> Self {
        Decision {
            allowed: true,
            reason: reason.into(),
        }
    }
    fn deny(reason: impl Into<String>) -> Self {
        Decision {
            allowed: false,
            reason: reason.into(),
        }
    }
}

/// Resolve `.` and `..` without touching the filesystem.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Lexical normalisation, then the deepest existing ancestor is canonicalised
/// so a symlink inside the workspace cannot point a write outside its scope.
fn resolve(path: &Path) -> PathBuf {
    let norm = lexical(path);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = norm.as_path();
    loop {
        if let Ok(real) = cur.canonicalize() {
            let mut out = real;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => return norm,
        }
    }
}

/// Shell-style match over `/`-separated text: `**` crosses `/`, `*` and `?`
/// do not. `[` is not a class here, it only matches itself (fail closed).
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => {
            if let Some(rest) = rest.strip_prefix(b"*") {
                // `**/` also matches zero directories.
                let rest_no_slash = rest.strip_prefix(b"/").unwrap_or(rest);
                (0..=text.len()).any(|i| {
                    glob_match(rest, &text[i..])
                        || (rest_no_slash.len() != rest.len()
                            && glob_match(rest_no_slash, &text[i..]))
                })
            } else {
                let limit = text.iter().position(|b| *b == b'/').unwrap_or(text.len());
                (0..=limit).any(|i| glob_match(rest, &text[i..]))
            }
        }
        Some((b'?', rest)) => match text.split_first() {
            Some((b, tail)) if *b != b'/' => glob_match(rest, tail),
            _ => false,
        },
        Some((p, rest)) => match text.split_first() {
            Some((t, tail)) if t == p => glob_match(rest, tail),
            _ => false,
        },
    }
}

fn entry_covers(entry: &str, workspace: &Path, rel: &str) -> bool {
    let mut raw = entry.trim().replace('\\', "/");
    // An absolute entry inside the workspace is the same entry, relative.
    let ws = workspace.to_string_lossy().replace('\\', "/");
    if let Some(rest) = raw.strip_prefix(&format!("{ws}/")) {
        raw = rest.to_string();
    }
    let norm = normalize_scope(&raw);
    if norm.glob {
        let mut pat = raw.trim_start_matches("./").to_string();
        // A trailing `/` or bare directory glob covers the tree below it.
        if pat.ends_with('/') {
            pat.push_str("**");
        }
        glob_match(pat.as_bytes(), rel.as_bytes())
    } else if norm.prefix.is_empty() {
        true
    } else {
        rel == norm.prefix || rel.starts_with(&format!("{}/", norm.prefix))
    }
}

/// Decide whether `node` of `rec` may write `path` (absolute, or relative to
/// the run workspace).
pub fn check(rec: &RunRecord, node_id: &str, path: &str) -> Result<Decision> {
    let node = rec
        .nodes
        .iter()
        .find(|n| n.spec.id == node_id)
        .ok_or_else(|| format!("run `{}` has no node `{node_id}`", rec.run))?;
    if path.trim().is_empty() || path.contains('\0') {
        return Ok(Decision::deny("empty or malformed path"));
    }
    let workspace = resolve(Path::new(&rec.workspace));
    let raw = Path::new(path);
    let target = resolve(&if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        workspace.join(raw)
    });

    let handoff = resolve(&state::handoff_path(&rec.run, node_id));
    if target == handoff {
        return Ok(Decision::allow("own handoff file"));
    }
    let run_dir = resolve(&state::run_dir(&rec.run));
    if target.starts_with(&run_dir) {
        return Ok(Decision::deny(
            "inside the run state directory; only the node's own handoff file is writable there",
        ));
    }
    let Ok(rel) = target.strip_prefix(&workspace) else {
        return Ok(Decision::allow("outside the run workspace"));
    };
    if node.spec.read_only {
        return Ok(Decision::deny(format!(
            "node `{node_id}` is read_only; it may write only its handoff file"
        )));
    }
    if node.spec.write_scope.is_empty() {
        return Ok(Decision::deny(format!(
            "node `{node_id}` declares no write_scope; it may write only its handoff file"
        )));
    }
    let rel = rel.to_string_lossy().replace('\\', "/");
    for entry in &node.spec.write_scope {
        if entry_covers(entry, &workspace, &rel) {
            return Ok(Decision::allow(format!("covered by write_scope `{entry}`")));
        }
    }
    Ok(Decision::deny(format!(
        "`{rel}` is outside the write_scope of node `{node_id}` ({})",
        node.spec.write_scope.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::NodeSpec;
    use crate::state::NodeState;

    fn node(id: &str, scope: &[&str], read_only: bool) -> NodeState {
        NodeState {
            spec: NodeSpec {
                id: id.into(),
                prompt: "p".into(),
                category: None,
                role: None,
                depends_on: vec![],
                write_scope: scope.iter().map(|s| s.to_string()).collect(),
                read_only,
                kind: "work".into(),
            },
            origin: "define".into(),
            repair_cycle: 0,
            attempt: 1,
            status: "pending".into(),
            note: String::new(),
            strategy: String::new(),
            criteria: Default::default(),
            updated_at: 0,
            snapshot: Default::default(),
            carried_from: None,
        }
    }

    fn rec(ws: &Path) -> RunRecord {
        RunRecord {
            schema: 2,
            run: "guard-test".into(),
            goal: "g".into(),
            workspace: ws.to_string_lossy().to_string(),
            created_at: 0,
            criteria: vec![],
            max_repair_cycles: 2,
            nodes: vec![
                node("a", &["src/a/**", "docs/a.md"], false),
                node("none", &[], false),
                node("ro", &[], true),
                node("star", &["src/*.rs"], false),
                node("dir", &["pkg"], false),
            ],
            closed: false,
            carry_base: None,
            carried_from: None,
            extends: Vec::new(),
        }
    }

    fn allowed(r: &RunRecord, n: &str, p: &str) -> bool {
        check(r, n, p).unwrap().allowed
    }

    #[test]
    fn glob_scope_allows_inside_and_blocks_outside() {
        let d = tempfile::tempdir().unwrap();
        let r = rec(d.path());
        assert!(allowed(&r, "a", "src/a/x.rs"));
        assert!(allowed(&r, "a", "src/a/deep/er/x.rs"));
        assert!(allowed(&r, "a", "docs/a.md"));
        assert!(!allowed(&r, "a", "src/b/x.rs"));
        assert!(!allowed(&r, "a", "docs/b.md"));
        assert!(!allowed(&r, "a", "README.md"));
    }

    #[test]
    fn single_star_does_not_cross_directories_and_prefix_is_not_a_sibling_match() {
        let d = tempfile::tempdir().unwrap();
        let r = rec(d.path());
        assert!(allowed(&r, "star", "src/lib.rs"));
        assert!(!allowed(&r, "star", "src/sub/lib.rs"));
        assert!(!allowed(&r, "star", "src/lib.txt"));
        assert!(allowed(&r, "dir", "pkg/a/b.txt"));
        assert!(!allowed(&r, "dir", "pkg2/a.txt"));
        assert!(!allowed(&r, "a", "src/ab/x.rs"));
    }

    #[test]
    fn dotdot_and_absolute_paths_cannot_escape_the_scope() {
        let d = tempfile::tempdir().unwrap();
        let r = rec(d.path());
        assert!(!allowed(&r, "a", "src/a/../b/x.rs"));
        assert!(!allowed(&r, "a", "src/a/../../README.md"));
        let abs = d.path().join("src/a/ok.rs");
        assert!(allowed(&r, "a", abs.to_str().unwrap()));
        let abs_bad = d.path().join("src/b/no.rs");
        assert!(!allowed(&r, "a", abs_bad.to_str().unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_inside_scope_cannot_point_a_write_outside_it() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src/a")).unwrap();
        std::fs::create_dir_all(d.path().join("secret")).unwrap();
        std::os::unix::fs::symlink(d.path().join("secret"), d.path().join("src/a/link")).unwrap();
        let r = rec(d.path());
        assert!(!allowed(&r, "a", "src/a/link/key.txt"));
    }

    #[test]
    fn empty_scope_and_read_only_nodes_write_nothing_in_the_workspace() {
        let d = tempfile::tempdir().unwrap();
        let r = rec(d.path());
        assert!(!allowed(&r, "none", "src/a/x.rs"));
        assert!(!allowed(&r, "ro", "src/a/x.rs"));
    }

    #[test]
    fn own_handoff_is_always_writable_but_other_state_files_are_not() {
        let d = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        state::set_state_dir_for_test(state.path());
        let r = rec(d.path());
        let own = state::handoff_path("guard-test", "ro");
        assert!(allowed(&r, "ro", own.to_str().unwrap()));
        let other = state::handoff_path("guard-test", "a");
        assert!(!allowed(&r, "ro", other.to_str().unwrap()));
        let rec_json = state::run_dir("guard-test").join("run.json");
        assert!(!allowed(&r, "a", rec_json.to_str().unwrap()));
    }

    #[test]
    fn paths_outside_the_workspace_are_not_guarded() {
        let d = tempfile::tempdir().unwrap();
        let r = rec(d.path());
        assert!(allowed(&r, "a", "/tmp/unrelated-dag-run-test-file"));
    }

    #[test]
    fn unknown_node_and_malformed_paths_fail_closed() {
        let d = tempfile::tempdir().unwrap();
        let r = rec(d.path());
        assert!(check(&r, "ghost", "src/a/x").is_err());
        assert!(!allowed(&r, "a", ""));
        assert!(!allowed(&r, "a", "src/a/x\0.rs"));
    }

    #[test]
    fn double_star_matches_zero_directories() {
        assert!(glob_match(b"src/**/x.rs", b"src/x.rs"));
        assert!(glob_match(b"src/**/x.rs", b"src/a/b/x.rs"));
        assert!(!glob_match(b"src/**/x.rs", b"src/a/y.rs"));
    }
}
