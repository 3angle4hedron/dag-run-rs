//! Run record: nodes, attempts, repair groups, ready set and derived verdict.
//!
//! State is derived on every read, never stored: a node counts only when it is
//! `accepted` (by settle) or failed and a repair group under it is all
//! accepted. One JSON file per run under `<state>/<run>/run.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::lane::{resolve_lane, LaneView};
use crate::spec::{validate, Criterion, NodeSpec, Spec};

pub const DEFAULT_REPAIR_CYCLES: u32 = 2;
pub const MAX_REPAIR_CYCLES_HARD: u32 = 10;

/// Cap on files recorded in a dispatch snapshot; a larger workspace is marked
/// `truncated` so the warning names its own blind spot.
pub const SNAPSHOT_LIMIT: usize = 20_000;

/// Build/VCS noise skipped by the workspace snapshot.
const SNAPSHOT_SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".venv", "__pycache__"];

pub type Result<T> = std::result::Result<T, String>;

/// Workspace file stamps (relative path -> mtime in ns since the epoch) taken
/// when a node is dispatched, so `settle --verify-workspace` can name what
/// changed since and whether the change sits outside the node's write_scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    #[serde(default)]
    pub taken_at: u64,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub files: BTreeMap<String, u64>,
}

impl WorkspaceSnapshot {
    pub fn is_taken(&self) -> bool {
        self.taken_at != 0
    }
}

/// Result of comparing the workspace with a node's dispatch snapshot.
/// Warning only: nothing here changes a node's status.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceDiff {
    /// Paths created, modified or deleted since the node's snapshot.
    pub changed: Vec<String>,
    /// Changed paths the node's write_scope does not cover.
    pub out_of_scope: Vec<String>,
    /// True when either snapshot hit `SNAPSHOT_LIMIT`.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeState {
    #[serde(flatten)]
    pub spec: NodeSpec,
    #[serde(default = "default_origin")]
    pub origin: String,
    /// For repair nodes: which repair cycle of the root this node belongs to.
    #[serde(default)]
    pub repair_cycle: u32,
    #[serde(default = "one")]
    pub attempt: u32,
    /// pending | reported | accepted | failed | blocked
    #[serde(default = "pending")]
    pub status: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub strategy: String,
    #[serde(default)]
    pub criteria: BTreeMap<String, String>,
    #[serde(default)]
    pub updated_at: u64,
    /// Workspace snapshot taken when this node was first ready for dispatch.
    #[serde(default)]
    pub snapshot: WorkspaceSnapshot,
}

fn default_origin() -> String {
    "define".to_string()
}
fn one() -> u32 {
    1
}
fn pending() -> String {
    "pending".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub schema: u32,
    pub run: String,
    pub goal: String,
    pub workspace: String,
    pub created_at: u64,
    #[serde(default)]
    pub criteria: Vec<Criterion>,
    pub max_repair_cycles: u32,
    pub nodes: Vec<NodeState>,
    #[serde(default)]
    pub closed: bool,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn state_dir() -> PathBuf {
    if let Some(p) = STATE_OVERRIDE.with(|s| s.borrow().clone()) {
        return p;
    }
    if let Ok(explicit) = std::env::var("DAG_RUN_STATE_DIR") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".hermes")
        .join("state")
        .join("dag")
}

thread_local! {
    static STATE_OVERRIDE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Test-only: pin the state root for the current thread so parallel tests do
/// not race on one process-wide environment variable.
pub fn set_state_dir_for_test(path: &Path) {
    STATE_OVERRIDE.with(|s| *s.borrow_mut() = Some(path.to_path_buf()));
}

pub fn run_dir(run: &str) -> PathBuf {
    state_dir().join(run)
}

pub fn handoff_path(run: &str, node: &str) -> PathBuf {
    run_dir(run).join("handoff").join(format!("{node}.md"))
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in data {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// `slug-<hash6>` from a goal: readable, stable, collision-resistant enough.
pub fn default_run_id(goal: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in goal.chars().flat_map(|c| c.to_lowercase()) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    let prefix = if slug.is_empty() {
        "run".to_string()
    } else {
        slug
    };
    format!("{prefix}-{:06x}", fnv1a(goal.as_bytes()) & 0xffffff)
}

fn acquire_lock(dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let lock = dir.join(".lock");
    for _ in 0..150 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
        {
            Ok(mut f) => {
                use std::io::Write;
                let _ = write!(f, "{} {}", std::process::id(), now());
                return Ok(lock);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Break a stale lock older than 60 seconds.
                if let Ok(meta) = std::fs::metadata(&lock) {
                    if let Ok(modified) = meta.modified() {
                        if let Ok(age) = SystemTime::now().duration_since(modified) {
                            if age.as_secs() > 60 {
                                let _ = std::fs::remove_file(&lock);
                                continue;
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => return Err(format!("lock {}: {e}", lock.display())),
        }
    }
    Err(format!("run is locked: {}", lock.display()))
}

/// Run `f` while holding the run's lock file.
pub fn with_lock<T>(run: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let dir = run_dir(run);
    let lock = acquire_lock(&dir)?;
    let result = f();
    let _ = std::fs::remove_file(&lock);
    result
}

pub fn load(run: &str) -> Result<RunRecord> {
    let path = run_dir(run).join("run.json");
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("no run `{run}` ({}): {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
}

pub fn save(rec: &RunRecord) -> Result<()> {
    let dir = run_dir(&rec.run);
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let path = dir.join("run.json");
    let tmp = dir.join("run.json.tmp");
    let body = serde_json::to_string_pretty(rec).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, format!("{body}\n"))
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename {}: {e}", path.display()))
}

pub fn list_runs() -> Vec<String> {
    let dir = state_dir();
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if entry.path().join("run.json").is_file() {
                if let Some(name) = entry.file_name().to_str() {
                    out.push(name.to_string());
                }
            }
        }
    }
    out.sort();
    out
}

/// Create a run from a validated spec. Refuses an invalid spec and a run id
/// that already exists.
pub fn define(spec: &Spec, run: Option<&str>) -> Result<RunRecord> {
    let validation = validate(spec);
    if !validation.ok {
        let lines: Vec<String> = validation
            .problems
            .iter()
            .map(|p| format!("{}: {}", p.code, p.message))
            .collect();
        return Err(format!("invalid spec:\n  {}", lines.join("\n  ")));
    }
    let run_id = match run.filter(|r| !r.trim().is_empty()) {
        Some(r) => r.trim().to_string(),
        None => default_run_id(&spec.goal),
    };
    if run_dir(&run_id).join("run.json").exists() {
        return Err(format!("run `{run_id}` already exists"));
    }
    let workspace = spec
        .workspace
        .clone()
        .filter(|w| !w.trim().is_empty())
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| ".".to_string());
    let cycles = spec
        .max_repair_cycles
        .unwrap_or(DEFAULT_REPAIR_CYCLES)
        .clamp(1, MAX_REPAIR_CYCLES_HARD);
    let nodes = spec
        .nodes
        .iter()
        .map(|n| NodeState {
            spec: n.clone(),
            origin: "define".to_string(),
            repair_cycle: 0,
            attempt: 1,
            status: "pending".to_string(),
            note: String::new(),
            strategy: String::new(),
            criteria: BTreeMap::new(),
            updated_at: now(),
            snapshot: WorkspaceSnapshot::default(),
        })
        .collect();
    let rec = RunRecord {
        schema: 1,
        run: run_id,
        goal: spec.goal.clone(),
        workspace,
        created_at: now(),
        criteria: spec.criteria.clone(),
        max_repair_cycles: cycles,
        nodes,
        closed: false,
    };
    save(&rec)?;
    Ok(rec)
}

fn find(rec: &RunRecord, node_id: &str) -> Result<usize> {
    rec.nodes
        .iter()
        .position(|n| n.spec.id == node_id)
        .ok_or_else(|| format!("no node `{node_id}` in run `{}`", rec.run))
}

/// A node counts when it is accepted, or failed and one repair group under it
/// is entirely accepted.
pub fn satisfied(rec: &RunRecord, node_id: &str) -> bool {
    let Some(node) = rec.nodes.iter().find(|n| n.spec.id == node_id) else {
        return false;
    };
    if node.status == "accepted" {
        return true;
    }
    if node.status == "failed" || node.status == "blocked" {
        let origin = format!("repair:{node_id}");
        let cycles: BTreeSet<u32> = rec
            .nodes
            .iter()
            .filter(|n| n.origin == origin)
            .map(|n| n.repair_cycle)
            .collect();
        for cycle in cycles {
            let group: Vec<&NodeState> = rec
                .nodes
                .iter()
                .filter(|n| n.origin == origin && n.repair_cycle == cycle)
                .collect();
            if !group.is_empty() && group.iter().all(|g| g.status == "accepted") {
                return true;
            }
        }
    }
    false
}

/// Nodes that may start now: pending, with every dependency satisfied.
pub fn ready(rec: &RunRecord) -> Vec<&NodeState> {
    rec.nodes
        .iter()
        .filter(|n| n.status == "pending")
        .filter(|n| n.spec.depends_on.iter().all(|d| satisfied(rec, d)))
        .collect()
}

/// Snapshot the workspace now: relative path -> mtime (ns). Skips VCS/build
/// noise and stops at `SNAPSHOT_LIMIT` files, marking the result truncated.
pub fn snapshot_workspace(workspace: &str) -> WorkspaceSnapshot {
    let mut snap = WorkspaceSnapshot {
        taken_at: now(),
        truncated: false,
        files: BTreeMap::new(),
    };
    let root = Path::new(workspace);
    walk_workspace(root, root, &mut snap);
    snap
}

fn walk_workspace(root: &Path, dir: &Path, snap: &mut WorkspaceSnapshot) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if snap.files.len() >= SNAPSHOT_LIMIT {
            snap.truncated = true;
            return;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            if SNAPSHOT_SKIP_DIRS.contains(&name) {
                continue;
            }
            walk_workspace(root, &p, snap);
        } else if let Ok(rel) = p.strip_prefix(root) {
            let stamp = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            snap.files
                .insert(rel.to_string_lossy().replace('\\', "/"), stamp);
        }
    }
}

/// Record the workspace snapshot on every ready node that has none yet.
/// Called at dispatch: CLI `ready` and `run` before spawning a batch.
pub fn snapshot_ready(rec: &mut RunRecord) -> Result<usize> {
    let ids: Vec<String> = ready(rec)
        .into_iter()
        .filter(|n| !n.snapshot.is_taken())
        .map(|n| n.spec.id.clone())
        .collect();
    if ids.is_empty() {
        return Ok(0);
    }
    let snap = snapshot_workspace(&rec.workspace);
    for id in &ids {
        if let Some(n) = rec.nodes.iter_mut().find(|n| &n.spec.id == id) {
            n.snapshot = snap.clone();
        }
    }
    Ok(ids.len())
}

/// Compare the workspace now with the snapshot taken when `node_id` was
/// dispatched. `out_of_scope` names changed paths the node's write_scope does
/// not cover. Warning only: the caller prints it, no status changes.
pub fn verify_workspace(rec: &RunRecord, node_id: &str) -> Result<WorkspaceDiff> {
    let node = rec
        .nodes
        .iter()
        .find(|n| n.spec.id == node_id)
        .ok_or_else(|| format!("run `{}` has no node `{node_id}`", rec.run))?;
    if !node.snapshot.is_taken() {
        return Err(format!(
            "node `{node_id}` has no dispatch snapshot; run `ready` or `run` first"
        ));
    }
    let current = snapshot_workspace(&rec.workspace);
    let mut changed: BTreeSet<String> = BTreeSet::new();
    for (path, stamp) in &current.files {
        match node.snapshot.files.get(path) {
            Some(old) if old == stamp => {}
            _ => {
                changed.insert(path.clone());
            }
        }
    }
    for path in node.snapshot.files.keys() {
        if !current.files.contains_key(path) {
            changed.insert(path.clone());
        }
    }
    let changed: Vec<String> = changed.into_iter().collect();
    let mut out_of_scope: Vec<String> = Vec::new();
    for rel in &changed {
        let abs = Path::new(&rec.workspace).join(rel);
        let decision = crate::guard::check(rec, node_id, &abs.to_string_lossy())?;
        if !decision.allowed {
            out_of_scope.push(rel.clone());
        }
    }
    Ok(WorkspaceDiff {
        changed,
        out_of_scope,
        truncated: node.snapshot.truncated || current.truncated,
    })
}

/// Nodes whose dependencies succeeded but that are waiting on a non-satisfied
/// node's repair: useful for the status view.
pub fn blocked(rec: &RunRecord) -> Vec<String> {
    rec.nodes
        .iter()
        .filter(|n| n.status == "pending")
        .filter(|n| !n.spec.depends_on.iter().all(|d| satisfied(rec, d)))
        .map(|n| n.spec.id.clone())
        .collect()
}

const OUTCOMES: &[&str] = &["accepted", "failed", "blocked"];

/// Settle a node with the parent's judgement. `accepted` on the verify node
/// records criterion statuses (`met`, `unmet`, `blocked`, `not_checked`).
pub fn settle(
    rec: &mut RunRecord,
    node_id: &str,
    outcome: &str,
    note: Option<&str>,
    criteria: &[(String, String)],
) -> Result<()> {
    if !OUTCOMES.contains(&outcome) {
        return Err(format!("outcome must be one of {}", OUTCOMES.join("|")));
    }
    let idx = find(rec, node_id)?;
    if rec.nodes[idx].status == "accepted" {
        return Err(format!("node `{node_id}` is already accepted"));
    }
    let is_verify = rec.nodes[idx].spec.kind == "verify";
    if !criteria.is_empty() && !is_verify {
        return Err("criteria statuses apply only to the verify node".to_string());
    }
    if outconflict(rec, idx, outcome) {
        return Err(format!(
            "node `{node_id}` has an accepted child repair group; settle the repair, not the root"
        ));
    }
    if outcome == "accepted" && is_verify {
        let known: BTreeSet<String> = rec.criteria.iter().map(|c| c.id.clone()).collect();
        for (id, status) in criteria {
            if !known.contains(id) {
                return Err(format!("unknown criterion `{id}`"));
            }
            if !["met", "unmet", "blocked", "not_checked"].contains(&status.as_str()) {
                return Err(format!(
                    "criterion `{id}` status must be met|unmet|blocked|not_checked"
                ));
            }
        }
        let mut map: BTreeMap<String, String> = BTreeMap::new();
        for c in &rec.criteria {
            let status = criteria
                .iter()
                .find(|(id, _)| id == &c.id)
                .map(|(_, s)| s.clone())
                .unwrap_or_else(|| "not_checked".to_string());
            map.insert(c.id.clone(), status);
        }
        rec.nodes[idx].criteria = map;
    }
    rec.nodes[idx].status = outcome.to_string();
    if let Some(n) = note {
        rec.nodes[idx].note = n.to_string();
    }
    rec.nodes[idx].updated_at = now();
    let v = verdict(rec);
    rec.closed = v.state == "verified";
    Ok(())
}

fn outconflict(rec: &RunRecord, idx: usize, outcome: &str) -> bool {
    if outcome == "accepted" {
        return false;
    }
    let id = &rec.nodes[idx].spec.id;
    let origin = format!("repair:{id}");
    let any_accepted_repair = rec
        .nodes
        .iter()
        .any(|n| n.origin == origin && n.status == "accepted");
    any_accepted_repair && rec.nodes[idx].status == "accepted"
}

/// A child returned: record the report without accepting it.
pub fn mark_reported(rec: &mut RunRecord, node_id: &str, note: Option<&str>) -> Result<()> {
    let idx = find(rec, node_id)?;
    if rec.nodes[idx].status == "reported" || rec.nodes[idx].status == "pending" {
        rec.nodes[idx].status = "reported".to_string();
        if let Some(n) = note {
            rec.nodes[idx].note = n.to_string();
        }
        rec.nodes[idx].updated_at = now();
        Ok(())
    } else {
        Err(format!(
            "node `{node_id}` is {}, not pending/reported",
            rec.nodes[idx].status
        ))
    }
}

/// Add one repair node for a failed or blocked node. Returns the new node id.
pub fn repair(
    rec: &mut RunRecord,
    node_id: &str,
    strategy: Option<&str>,
    prompt: Option<&str>,
) -> Result<String> {
    let idx = find(rec, node_id)?;
    let status = rec.nodes[idx].status.clone();
    if status != "failed" && status != "blocked" {
        return Err(format!(
            "node `{node_id}` is {status}; only a failed or blocked node can be repaired"
        ));
    }
    let origin = format!("repair:{node_id}");
    let cycles: Vec<u32> = rec
        .nodes
        .iter()
        .filter(|n| n.origin == origin)
        .map(|n| n.repair_cycle)
        .collect();
    if let Some(current) = cycles.iter().max() {
        let group_open = rec.nodes.iter().any(|n| {
            n.origin == origin
                && n.repair_cycle == *current
                && (n.status == "pending" || n.status == "reported")
        });
        if group_open {
            return Err(format!(
                "repair cycle {current} for `{node_id}` is still open; settle it first"
            ));
        }
    }
    let cycle = cycles.iter().max().copied().unwrap_or(0) + 1;
    if cycle > rec.max_repair_cycles {
        return Err(format!(
            "repair_cap_reached: `{node_id}` used {} of {} repair cycles",
            cycle - 1,
            rec.max_repair_cycles
        ));
    }
    let new_id = format!("repair-{node_id}-{cycle}");
    if rec.nodes.iter().any(|n| n.spec.id == new_id) {
        return Err(format!("node `{new_id}` already exists"));
    }
    let root = rec.nodes[idx].clone();
    let strategy_text = strategy.unwrap_or("").trim().to_string();
    let generated = prompt.map(str::to_string).unwrap_or_else(|| {
        format!(
            "Repair failed node `{node_id}` for the goal: {}\nStrategy: {}\nFailure note: {}\nOriginal node prompt:\n{}",
            rec.goal,
            if strategy_text.is_empty() { "(none named; re-read the failure note and change approach)" } else { &strategy_text },
            if root.note.is_empty() { "(no note recorded)" } else { &root.note },
            root.spec.prompt,
        )
    });
    let node = NodeState {
        spec: NodeSpec {
            id: new_id.clone(),
            prompt: generated,
            category: root.spec.category.clone(),
            role: root.spec.role.clone(),
            depends_on: root.spec.depends_on.clone(),
            write_scope: root.spec.write_scope.clone(),
            read_only: false,
            kind: "work".to_string(),
        },
        origin,
        repair_cycle: cycle,
        attempt: cycle,
        status: "pending".to_string(),
        note: String::new(),
        strategy: strategy_text,
        criteria: BTreeMap::new(),
        updated_at: now(),
        snapshot: WorkspaceSnapshot::default(),
    };
    rec.nodes.push(node);
    Ok(new_id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verdict {
    /// verified | needs_repair | blocked | unverified
    pub state: String,
    pub open: Vec<String>,
    pub unmet_criteria: Vec<String>,
    pub repair_cycles: BTreeMap<String, u32>,
    pub summary: String,
}

pub fn verdict(rec: &RunRecord) -> Verdict {
    let open: Vec<String> = rec
        .nodes
        .iter()
        .filter(|n| !satisfied(rec, &n.spec.id))
        .map(|n| format!("{} [{}]", n.spec.id, n.status))
        .collect();
    let mut unmet: Vec<String> = Vec::new();
    let verify = rec.nodes.iter().find(|n| n.spec.kind == "verify");
    let mut verify_ok = false;
    if let Some(v) = verify {
        if v.status == "accepted" {
            for c in &rec.criteria {
                let status = v
                    .criteria
                    .get(&c.id)
                    .cloned()
                    .unwrap_or_else(|| "not_checked".to_string());
                if status != "met" {
                    unmet.push(format!("{}={}", c.id, status));
                }
            }
            verify_ok = unmet.is_empty();
        }
    }
    let mut repair_cycles: BTreeMap<String, u32> = BTreeMap::new();
    for n in &rec.nodes {
        if let Some(root) = n.origin.strip_prefix("repair:") {
            let e = repair_cycles.entry(root.to_string()).or_insert(0);
            *e = (*e).max(n.repair_cycle);
        }
    }
    let exhausted: Vec<&NodeState> = rec
        .nodes
        .iter()
        .filter(|n| n.status == "failed" || n.status == "blocked")
        .filter(|n| !satisfied(rec, &n.spec.id))
        .filter(|n| repair_cycles.get(&n.spec.id).copied().unwrap_or(0) >= rec.max_repair_cycles)
        .collect();

    let (state, summary) = if open.is_empty() && verify_ok {
        (
            "verified".to_string(),
            "all nodes accepted and the verify node met every criterion".to_string(),
        )
    } else if !exhausted.is_empty() {
        (
            "blocked".to_string(),
            format!(
                "{} node(s) failed and used all {} repair cycle(s): {}",
                exhausted.len(),
                rec.max_repair_cycles,
                exhausted
                    .iter()
                    .map(|n| n.spec.id.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
    } else {
        let any_failed = rec.nodes.iter().any(|n| {
            (n.status == "failed" || n.status == "blocked") && !satisfied(rec, &n.spec.id)
        });
        let verify_accepted_unmet =
            verify.map(|v| v.status == "accepted").unwrap_or(false) && !verify_ok;
        if any_failed || verify_accepted_unmet {
            (
                "needs_repair".to_string(),
                format!("{} open node(s); repair or settle them", open.len()),
            )
        } else {
            (
                "unverified".to_string(),
                format!("{} node(s) not accepted yet", open.len()),
            )
        }
    };
    Verdict {
        state,
        open,
        unmet_criteria: unmet,
        repair_cycles,
        summary,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchNode {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub prompt: String,
    pub write_scope: Vec<String>,
    pub read_only: bool,
    pub attempt: u32,
    pub handoff: String,
    pub lane: LaneView,
}

/// Ready nodes, each with its lane (resolved when `lane-router` is installed)
/// and the handoff file path its child writes.
pub fn dispatch_nodes(rec: &RunRecord) -> Vec<DispatchNode> {
    ready(rec)
        .into_iter()
        .map(|n| {
            let lane = resolve_lane(n.spec.category.as_deref(), n.spec.role.as_deref());
            DispatchNode {
                id: n.spec.id.clone(),
                kind: n.spec.kind.clone(),
                category: n.spec.category.clone(),
                role: n.spec.role.clone(),
                prompt: n.spec.prompt.clone(),
                write_scope: n.spec.write_scope.clone(),
                read_only: n.spec.read_only,
                attempt: n.attempt,
                handoff: handoff_path(&rec.run, &n.spec.id)
                    .to_string_lossy()
                    .to_string(),
                lane,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_spec() -> Spec {
        Spec {
            goal: "ship the thing".into(),
            criteria: vec![
                Criterion {
                    id: "c1".into(),
                    text: "tests pass".into(),
                },
                Criterion {
                    id: "c2".into(),
                    text: "docs updated".into(),
                },
            ],
            workspace: None,
            max_repair_cycles: Some(2),
            nodes: vec![
                NodeSpec {
                    id: "a".into(),
                    prompt: "build a".into(),
                    category: Some("deep".into()),
                    role: None,
                    depends_on: vec![],
                    write_scope: vec!["src/a/**".into()],
                    read_only: false,
                    kind: "work".into(),
                },
                NodeSpec {
                    id: "b".into(),
                    prompt: "build b".into(),
                    category: Some("quick".into()),
                    role: None,
                    depends_on: vec![],
                    write_scope: vec!["src/b/**".into()],
                    read_only: false,
                    kind: "work".into(),
                },
                NodeSpec {
                    id: "verify".into(),
                    prompt: "verify".into(),
                    category: Some("deep".into()),
                    role: Some("verify".into()),
                    depends_on: vec!["a".into(), "b".into()],
                    write_scope: vec![],
                    read_only: true,
                    kind: "verify".into(),
                },
            ],
        }
    }

    fn fresh() -> (tempfile::TempDir, RunRecord) {
        let dir = tempfile::tempdir().unwrap();
        set_state_dir_for_test(dir.path());
        let rec = define(&base_spec(), Some("t1")).unwrap();
        (dir, rec)
    }

    #[test]
    fn define_sets_pending_nodes_and_ready_layer() {
        let (_d, rec) = fresh();
        let r: Vec<&str> = ready(&rec).iter().map(|n| n.spec.id.as_str()).collect();
        assert_eq!(r, vec!["a", "b"]);
        assert!(blocked(&rec).contains(&"verify".to_string()));
        assert_eq!(verdict(&rec).state, "unverified");
    }

    #[test]
    fn settle_accepts_and_unlocks_dependents() {
        let (_d, mut rec) = fresh();
        settle(&mut rec, "a", "accepted", None, &[]).unwrap();
        settle(&mut rec, "b", "accepted", None, &[]).unwrap();
        let r: Vec<&str> = ready(&rec).iter().map(|n| n.spec.id.as_str()).collect();
        assert_eq!(r, vec!["verify"]);
        settle(
            &mut rec,
            "verify",
            "accepted",
            None,
            &[("c1".into(), "met".into()), ("c2".into(), "met".into())],
        )
        .unwrap();
        let v = verdict(&rec);
        assert_eq!(v.state, "verified", "{}", v.summary);
        assert!(rec.closed);
        assert!(settle(&mut rec, "verify", "accepted", None, &[]).is_err());
    }

    #[test]
    fn unmet_criterion_needs_repair_then_passes() {
        let (_d, mut rec) = fresh();
        settle(&mut rec, "a", "accepted", None, &[]).unwrap();
        settle(&mut rec, "b", "accepted", None, &[]).unwrap();
        settle(
            &mut rec,
            "verify",
            "accepted",
            None,
            &[("c1".into(), "met".into()), ("c2".into(), "unmet".into())],
        )
        .unwrap();
        assert_eq!(verdict(&rec).state, "needs_repair");
        let v = verdict(&rec);
        assert_eq!(v.unmet_criteria, vec!["c2=unmet"]);
    }

    #[test]
    fn failed_node_blocks_dependents_until_repair_is_accepted() {
        let (_d, mut rec) = fresh();
        settle(&mut rec, "a", "failed", Some("test failed"), &[]).unwrap();
        settle(&mut rec, "b", "accepted", None, &[]).unwrap();
        assert!(ready(&rec).is_empty());
        assert_eq!(verdict(&rec).state, "needs_repair");
        let rid = repair(&mut rec, "a", Some("change approach"), None).unwrap();
        assert_eq!(rid, "repair-a-1");
        let ready_ids: Vec<&str> = ready(&rec).iter().map(|n| n.spec.id.as_str()).collect();
        assert_eq!(ready_ids, vec!["repair-a-1"]);
        // second repair before settling the first is refused
        assert!(repair(&mut rec, "a", None, None)
            .unwrap_err()
            .contains("still open"));
        settle(&mut rec, "repair-a-1", "accepted", None, &[]).unwrap();
        assert!(satisfied(&rec, "a"));
        let ready_ids: Vec<&str> = ready(&rec).iter().map(|n| n.spec.id.as_str()).collect();
        assert_eq!(ready_ids, vec!["verify"]);
    }

    #[test]
    fn repair_cap_is_enforced() {
        let (_d, mut rec) = fresh();
        settle(&mut rec, "a", "failed", None, &[]).unwrap();
        for cycle in 1..=2 {
            let rid = repair(&mut rec, "a", None, None).unwrap();
            assert_eq!(rid, format!("repair-a-{cycle}"));
            settle(&mut rec, &rid, "failed", None, &[]).unwrap();
        }
        let err = repair(&mut rec, "a", None, None).unwrap_err();
        assert!(err.contains("repair_cap_reached"), "{err}");
        assert_eq!(verdict(&rec).state, "blocked");
    }

    #[test]
    fn repair_requires_failed_or_blocked() {
        let (_d, mut rec) = fresh();
        assert!(repair(&mut rec, "a", None, None).is_err());
        settle(&mut rec, "a", "blocked", Some("waiting"), &[]).unwrap();
        assert!(repair(&mut rec, "a", None, None).is_ok());
    }

    #[test]
    fn reported_node_is_not_ready_again() {
        let (_d, mut rec) = fresh();
        mark_reported(&mut rec, "a", Some("returned")).unwrap();
        let r: Vec<&str> = ready(&rec).iter().map(|n| n.spec.id.as_str()).collect();
        assert_eq!(r, vec!["b"]);
        assert!(mark_reported(&mut rec, "a", None).is_ok());
    }

    #[test]
    fn settle_rejects_unknown_criteria_and_bad_outcome() {
        let (_d, mut rec) = fresh();
        settle(&mut rec, "a", "accepted", None, &[]).unwrap();
        settle(&mut rec, "b", "accepted", None, &[]).unwrap();
        assert!(settle(
            &mut rec,
            "verify",
            "accepted",
            None,
            &[("zz".into(), "met".into())]
        )
        .is_err());
        assert!(settle(&mut rec, "verify", "wat", None, &[]).is_err());
    }

    #[test]
    fn missing_criteria_status_is_not_checked() {
        let (_d, mut rec) = fresh();
        settle(&mut rec, "a", "accepted", None, &[]).unwrap();
        settle(&mut rec, "b", "accepted", None, &[]).unwrap();
        settle(
            &mut rec,
            "verify",
            "accepted",
            None,
            &[("c1".into(), "met".into())],
        )
        .unwrap();
        let v = verdict(&rec);
        assert!(v.unmet_criteria.contains(&"c2=not_checked".to_string()));
        assert_eq!(v.state, "needs_repair");
    }

    fn ws_record(dir: &tempfile::TempDir, run: &str) -> (RunRecord, PathBuf) {
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join("src/a")).unwrap();
        std::fs::create_dir_all(ws.join("src/b")).unwrap();
        std::fs::create_dir_all(ws.join("target")).unwrap();
        std::fs::create_dir_all(ws.join(".git")).unwrap();
        std::fs::write(ws.join("src/a/old.txt"), "old").unwrap();
        std::fs::write(ws.join("src/b/keep.txt"), "keep").unwrap();
        std::fs::write(ws.join("README.md"), "readme").unwrap();
        std::fs::write(ws.join("target/noise.bin"), "noise").unwrap();
        std::fs::write(ws.join(".git/HEAD"), "ref").unwrap();
        let mut spec = base_spec();
        spec.workspace = Some(ws.to_string_lossy().to_string());
        let rec = define(&spec, Some(run)).unwrap();
        (rec, ws)
    }

    #[test]
    fn verify_workspace_names_changes_and_out_of_scope_paths_since_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        set_state_dir_for_test(dir.path());
        let (mut rec, ws) = ws_record(&dir, "ws1");
        assert_eq!(snapshot_ready(&mut rec).unwrap(), 2);
        assert_eq!(
            snapshot_ready(&mut rec).unwrap(),
            0,
            "snapshot is taken once"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(ws.join("src/a/old.txt"), "changed").unwrap();
        std::fs::write(ws.join("src/a/new.txt"), "new").unwrap();
        std::fs::write(ws.join("README.md"), "edited").unwrap();
        std::fs::remove_file(ws.join("src/b/keep.txt")).unwrap();
        // build/VCS noise is skipped by the snapshot, so it never warns
        std::fs::write(ws.join("target/noise.bin"), "other").unwrap();
        std::fs::write(ws.join(".git/HEAD"), "moved").unwrap();

        let d = verify_workspace(&rec, "a").unwrap();
        assert_eq!(
            d.changed,
            vec![
                "README.md".to_string(),
                "src/a/new.txt".to_string(),
                "src/a/old.txt".to_string(),
                "src/b/keep.txt".to_string()
            ]
        );
        assert_eq!(
            d.out_of_scope,
            vec!["README.md".to_string(), "src/b/keep.txt".to_string()]
        );
        assert!(!d.truncated);
        // warning only: the record is untouched
        assert_eq!(
            rec.nodes.iter().find(|n| n.spec.id == "a").unwrap().status,
            "pending"
        );
    }

    #[test]
    fn verify_workspace_without_a_snapshot_or_node_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        set_state_dir_for_test(dir.path());
        let (rec, _ws) = ws_record(&dir, "ws2");
        let err = verify_workspace(&rec, "a").unwrap_err();
        assert!(err.contains("no dispatch snapshot"), "{err}");
        assert!(verify_workspace(&rec, "ghost").is_err());
    }

    #[test]
    fn read_only_node_flags_every_workspace_change_and_truncation_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        set_state_dir_for_test(dir.path());
        let (mut rec, ws) = ws_record(&dir, "ws3");
        settle(&mut rec, "a", "accepted", None, &[]).unwrap();
        settle(&mut rec, "b", "accepted", None, &[]).unwrap();
        assert_eq!(
            snapshot_ready(&mut rec).unwrap(),
            1,
            "verify node snapshotted when ready"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(ws.join("src/a/old.txt"), "late edit").unwrap();
        let d = verify_workspace(&rec, "verify").unwrap();
        assert_eq!(d.out_of_scope, vec!["src/a/old.txt".to_string()]);
        rec.nodes
            .iter_mut()
            .find(|n| n.spec.id == "verify")
            .unwrap()
            .snapshot
            .truncated = true;
        assert!(verify_workspace(&rec, "verify").unwrap().truncated);
    }

    #[test]
    fn default_run_id_is_stable_and_readable() {
        let a = default_run_id("Ship the thing!");
        let b = default_run_id("Ship the thing!");
        assert_eq!(a, b);
        assert!(a.starts_with("ship-the-thing-"));
    }
}
