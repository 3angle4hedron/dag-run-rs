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

/// Extend rounds one run may add (`extend`), across the whole run.
pub const MAX_EXTEND_ROUNDS: usize = 2;

/// Record format written by `define`: 2 adds `carry_base`, `carried_from`
/// and `extends`. Older records (1) load unchanged.
pub const SCHEMA: u32 = 2;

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
    /// Set on a `carried` node: the earlier run whose handoff stands in for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<CarriedFrom>,
}

/// Where a `carried` node's work lives: an accepted node of an earlier run of
/// the same goal and base, with an identical prompt, scope, deps and role.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CarriedFrom {
    pub run: String,
    pub handoff: String,
    #[serde(default)]
    pub reason: String,
}

/// What `define --carry-forward` carried and what it refused, with the reason.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CarryReport {
    pub base: String,
    pub from_run: String,
    pub carried: Vec<CarryItem>,
    pub not_carried: Vec<NotCarried>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CarryItem {
    pub id: String,
    pub from_run: String,
    pub reason: String,
    pub handoff: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotCarried {
    pub id: String,
    pub reason: String,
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
    /// The base revision this run was defined on (`define --carry-forward`):
    /// kept even when nothing was carried, so a later run can carry from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carry_base: Option<String>,
    /// The run some of this run's nodes were carried from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<String>,
    /// Node ids added by each `extend` round, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extends: Vec<Vec<String>>,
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
        .join(".lobotomy")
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
    define_with_carry(spec, run, None).map(|(rec, _)| rec)
}

/// A base revision: a commit sha or tag, at most 64 characters, no spaces.
pub fn valid_base(value: &str) -> Result<String> {
    let base = value.trim();
    let ok = !base.is_empty()
        && base.len() <= 64
        && base
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '@' | '-'));
    if !ok {
        return Err(
            "invalid_carry_forward: carry_forward is the base revision this run builds on (a commit sha or tag, at most 64 characters, no spaces)".to_string(),
        );
    }
    Ok(base.to_string())
}

fn goal_key(goal: &str) -> String {
    goal.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn workspace_root(workspace: &str) -> String {
    std::fs::canonicalize(workspace)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| workspace.trim().to_string())
}

/// What must be equal for a node to be the same work: prompt, write scope,
/// depends_on and role.
fn same_work(a: &NodeSpec, b: &NodeSpec) -> std::result::Result<(), &'static str> {
    if a.prompt != b.prompt {
        return Err("prompt_changed");
    }
    let mut a_scope = a.write_scope.clone();
    let mut b_scope = b.write_scope.clone();
    a_scope.sort();
    b_scope.sort();
    if a_scope != b_scope {
        return Err("write_scope_changed");
    }
    let mut a_deps = a.depends_on.clone();
    let mut b_deps = b.depends_on.clone();
    a_deps.sort();
    b_deps.sort();
    if a_deps != b_deps {
        return Err("depends_on_changed");
    }
    if a.role != b.role {
        return Err("role_changed");
    }
    if a.kind != b.kind {
        return Err("kind_changed");
    }
    Ok(())
}

/// Create a run, optionally carrying accepted nodes forward from an earlier
/// run of the same goal, workspace and base (`carry_forward`).
pub fn define_with_carry(
    spec: &Spec,
    run: Option<&str>,
    carry_forward: Option<&str>,
) -> Result<(RunRecord, CarryReport)> {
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
    let base = match carry_forward {
        Some(raw) => Some(valid_base(raw)?),
        None => None,
    };
    let nodes: Vec<NodeState> = spec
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
            carried_from: None,
        })
        .collect();
    let mut rec = RunRecord {
        schema: SCHEMA,
        run: run_id,
        goal: spec.goal.clone(),
        workspace,
        created_at: now(),
        criteria: spec.criteria.clone(),
        max_repair_cycles: cycles,
        nodes,
        closed: false,
        carry_base: base.clone(),
        carried_from: None,
        extends: Vec::new(),
    };
    let report = match base {
        Some(base) => carry_forward_into(&mut rec, &base),
        None => CarryReport::default(),
    };
    save(&rec)?;
    Ok((rec, report))
}

/// One candidate prior run with what it would carry and what it would refuse.
type CarryPick = (
    RunRecord,
    BTreeMap<String, String>,
    BTreeMap<String, String>,
);

/// Carry into `rec` (whose `carry_base` is already set) the nodes an earlier
/// run of the same goal, workspace and base accepted. Mutates `rec` in place
/// and returns what was carried and refused.
pub fn carry_forward_into(rec: &mut RunRecord, base: &str) -> CarryReport {
    let goal = goal_key(&rec.goal);
    let workspace = workspace_root(&rec.workspace);
    let mut candidates: Vec<RunRecord> = Vec::new();
    for other in list_runs() {
        if other == rec.run {
            continue;
        }
        let Ok(prior) = load(&other) else { continue };
        if prior.carry_base.as_deref() != Some(base) {
            continue;
        }
        if goal_key(&prior.goal) != goal || workspace_root(&prior.workspace) != workspace {
            continue;
        }
        candidates.push(prior);
    }
    // The run that carries the most nodes wins; the newest breaks a tie.
    let mut best: Option<CarryPick> = None;
    for prior in candidates {
        let (carried, refused) = carry_from(rec, &prior);
        let better = match &best {
            None => true,
            Some((p, c, _)) => {
                carried.len() > c.len()
                    || (carried.len() == c.len() && prior.created_at > p.created_at)
            }
        };
        if better {
            best = Some((prior, carried, refused));
        }
    }
    let Some((prior, carried, refused)) = best else {
        return CarryReport {
            base: base.to_string(),
            from_run: String::new(),
            carried: Vec::new(),
            not_carried: rec
                .nodes
                .iter()
                .map(|n| NotCarried {
                    id: n.spec.id.clone(),
                    reason: "no_prior_run".to_string(),
                })
                .collect(),
        };
    };
    let from_run = prior.run.clone();
    let reason = format!(
        "accepted in run {from_run} with the same prompt, write_scope, depends_on and base {base}"
    );
    let mut items: Vec<CarryItem> = Vec::new();
    for node in rec.nodes.iter_mut() {
        if let Some(handoff) = carried.get(&node.spec.id) {
            node.status = "carried".to_string();
            node.note = reason.clone();
            node.updated_at = now();
            node.carried_from = Some(CarriedFrom {
                run: from_run.clone(),
                handoff: handoff.clone(),
                reason: reason.clone(),
            });
            items.push(CarryItem {
                id: node.spec.id.clone(),
                from_run: from_run.clone(),
                reason: reason.clone(),
                handoff: handoff.clone(),
            });
        }
    }
    if !items.is_empty() {
        rec.carried_from = Some(from_run.clone());
    }
    CarryReport {
        base: base.to_string(),
        from_run,
        carried: items,
        not_carried: refused
            .into_iter()
            .map(|(id, reason)| NotCarried { id, reason })
            .collect(),
    }
}

/// `(carried: node id -> earlier handoff, refused: node id -> reason)` for
/// carrying `rec`'s nodes from one earlier run.
fn carry_from(
    rec: &RunRecord,
    prior: &RunRecord,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut carried: BTreeMap<String, String> = BTreeMap::new();
    let mut refused: BTreeMap<String, String> = BTreeMap::new();
    for node in &rec.nodes {
        let id = &node.spec.id;
        let old = prior.nodes.iter().find(|n| &n.spec.id == id);
        let refusal = if node.spec.kind == "verify" {
            Some("verify_runs_again")
        } else {
            match old {
                None => Some("not_in_prior_run"),
                Some(old) if old.origin != "define" => Some("not_in_prior_run"),
                Some(old) => match same_work(&node.spec, &old.spec) {
                    Err(why) => Some(why),
                    Ok(()) if !satisfied(prior, id) => Some(match old.status.as_str() {
                        "failed" => "prior_failed",
                        "blocked" => "prior_blocked",
                        _ => "prior_not_accepted",
                    }),
                    Ok(()) if !handoff_path(&prior.run, id).is_file() => {
                        Some("prior_handoff_missing")
                    }
                    Ok(()) => None,
                },
            }
        };
        match refusal {
            Some(why) => {
                refused.insert(id.clone(), why.to_string());
            }
            None => {
                carried.insert(
                    id.clone(),
                    handoff_path(&prior.run, id).to_string_lossy().to_string(),
                );
            }
        }
    }
    // A node whose parent runs again builds on new work, so it runs again too.
    let mut moved = true;
    while moved {
        moved = false;
        for node in &rec.nodes {
            let id = &node.spec.id;
            if !carried.contains_key(id) {
                continue;
            }
            if node
                .spec
                .depends_on
                .iter()
                .any(|p| !carried.contains_key(p))
            {
                carried.remove(id);
                refused.insert(id.clone(), "parent_runs_again".to_string());
                moved = true;
            }
        }
    }
    (carried, refused)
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
    if node.status == "accepted" || node.status == "carried" {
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
    if rec.nodes[idx].status == "carried" {
        let from = rec.nodes[idx]
            .carried_from
            .as_ref()
            .map(|c| c.run.clone())
            .unwrap_or_else(|| "an earlier run".to_string());
        return Err(format!(
            "node `{node_id}` is carried from run {from}; it was not run in this run"
        ));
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
        carried_from: None,
    };
    rec.nodes.push(node);
    Ok(new_id)
}

/// Add one round of nodes to a run whose every node is satisfied, because the
/// goal check found work missing. The verify node is re-opened to check the
/// new work: it depends on the new nodes and runs again. `criteria` adds new
/// goal criteria (new ids only). Returns the new node ids.
pub fn extend(
    rec: &mut RunRecord,
    added: &[NodeSpec],
    criteria: &[Criterion],
    found_by: Option<&str>,
) -> Result<Vec<String>> {
    let round = rec.extends.len() + 1;
    if rec.extends.len() >= MAX_EXTEND_ROUNDS {
        return Err(format!(
            "extend_limit_reached: this run has had {MAX_EXTEND_ROUNDS} extend rounds; report what is still open"
        ));
    }
    if let Some(open) = rec.nodes.iter().find(|n| !satisfied(rec, &n.spec.id)) {
        return Err(format!(
            "run_not_done: node `{}` is {}; finish the run or repair it before extending",
            open.spec.id, open.status
        ));
    }
    if added.is_empty() {
        return Err("empty_graph: an extend round needs at least one node".to_string());
    }
    let verify_idx = rec
        .nodes
        .iter()
        .position(|n| n.spec.kind == "verify")
        .ok_or_else(|| "no_verify_node: a run needs one node with kind `verify`".to_string())?;
    if let Some(found) = found_by.filter(|f| !f.trim().is_empty()) {
        if !rec.nodes.iter().any(|n| n.spec.id == found) {
            return Err(format!(
                "unknown_node: found_by `{found}` is not in run `{}`",
                rec.run
            ));
        }
    }
    let existing: BTreeSet<String> = rec.nodes.iter().map(|n| n.spec.id.clone()).collect();
    let mut group: BTreeSet<String> = BTreeSet::new();
    for node in added {
        if node.id.trim().is_empty() {
            return Err("empty_id: every node needs an id".to_string());
        }
        if existing.contains(&node.id) || !group.insert(node.id.clone()) {
            return Err(format!("duplicate_id: node `{}` already exists", node.id));
        }
        if node.kind != "work" {
            return Err(format!(
                "multiple_verify_nodes: node `{}` is {}; the run already has verify node `{}`",
                node.id, node.kind, rec.nodes[verify_idx].spec.id
            ));
        }
        if node.read_only && !node.write_scope.is_empty() {
            return Err(format!(
                "read_only_with_scope: node `{}` is read_only and declares a write_scope",
                node.id
            ));
        }
    }
    for node in added {
        for dep in &node.depends_on {
            if dep == &node.id {
                return Err(format!(
                    "self_dependency: node `{}` depends on itself",
                    node.id
                ));
            }
            if !existing.contains(dep) && !group.contains(dep) {
                return Err(format!(
                    "unknown_dependency: node `{}` depends on unknown node `{dep}`",
                    node.id
                ));
            }
            if !group.contains(dep) && !satisfied(rec, dep) {
                return Err(format!(
                    "extend_depends_on_open_node: node `{}` may depend only on satisfied nodes or on this round's own, not `{dep}`",
                    node.id
                ));
            }
        }
    }
    // Whole-graph checks: no cycle, and same-layer write scopes stay disjoint.
    let mut ids: Vec<String> = rec.nodes.iter().map(|n| n.spec.id.clone()).collect();
    ids.extend(added.iter().map(|n| n.id.clone()));
    let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in &rec.nodes {
        parents.insert(n.spec.id.clone(), n.spec.depends_on.clone());
    }
    for n in added {
        parents.insert(n.id.clone(), n.depends_on.clone());
    }
    let (placed, stuck) = crate::spec::layer_of(&ids, &parents);
    if !stuck.is_empty() {
        return Err(format!(
            "cycle: the graph has a cycle; these nodes can never start: {}",
            stuck.join(", ")
        ));
    }
    let depth = placed.values().max().map(|m| m + 1).unwrap_or(0);
    let mut layers: Vec<Vec<&NodeSpec>> = vec![Vec::new(); depth];
    let all: Vec<&NodeSpec> = rec
        .nodes
        .iter()
        .map(|n| &n.spec)
        .chain(added.iter())
        .collect();
    for spec in &all {
        if let Some(l) = placed.get(&spec.id) {
            layers[*l].push(spec);
        }
    }
    for layer in &layers {
        for (i, a) in layer.iter().enumerate() {
            if a.read_only {
                continue;
            }
            for b in layer.iter().skip(i + 1) {
                if b.read_only || (!group.contains(&a.id) && !group.contains(&b.id)) {
                    continue;
                }
                if let Some((x, y)) = crate::spec::scopes_overlap(&a.write_scope, &b.write_scope) {
                    return Err(format!(
                        "shared_write_scope: nodes `{}` and `{}` can run at the same time and share write scope (`{x}` vs `{y}`); add an edge or one owner",
                        a.id, b.id
                    ));
                }
            }
        }
    }
    // New criteria only: nothing rewrites or removes one already in the run.
    let known: BTreeSet<String> = rec.criteria.iter().map(|c| c.id.clone()).collect();
    let mut more: Vec<Criterion> = Vec::new();
    for c in criteria {
        if known.contains(&c.id) || more.iter().any(|m| m.id == c.id) {
            return Err(format!(
                "duplicate_criterion: criterion `{}` is already in the run",
                c.id
            ));
        }
        more.push(c.clone());
    }
    let origin = format!("extend:{round}");
    let new_ids: Vec<String> = added.iter().map(|n| n.id.clone()).collect();
    for spec in added {
        rec.nodes.push(NodeState {
            spec: spec.clone(),
            origin: origin.clone(),
            repair_cycle: 0,
            attempt: 1,
            status: "pending".to_string(),
            note: String::new(),
            strategy: String::new(),
            criteria: BTreeMap::new(),
            updated_at: now(),
            snapshot: WorkspaceSnapshot::default(),
            carried_from: None,
        });
    }
    rec.extends.push(new_ids.clone());
    rec.criteria.extend(more);
    // The verify node checks the new work: depend on it, and run again.
    let v = &mut rec.nodes[verify_idx];
    for id in &new_ids {
        if !v.spec.depends_on.contains(id) {
            v.spec.depends_on.push(id.clone());
        }
    }
    v.status = "pending".to_string();
    v.note.clear();
    v.criteria.clear();
    v.snapshot = WorkspaceSnapshot::default();
    v.updated_at = now();
    rec.closed = false;
    Ok(new_ids)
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

    fn accept_with_handoff(rec: &mut RunRecord, id: &str, criteria: &[(String, String)]) {
        let path = handoff_path(&rec.run, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{id} done")).unwrap();
        settle(rec, id, "accepted", None, criteria).unwrap();
    }

    fn both_met() -> Vec<(String, String)> {
        vec![
            ("c1".to_string(), "met".to_string()),
            ("c2".to_string(), "met".to_string()),
        ]
    }

    fn carry_workspace(dir: &tempfile::TempDir) -> Spec {
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let mut spec = base_spec();
        spec.workspace = Some(ws.to_string_lossy().to_string());
        spec
    }

    fn work(id: &str, deps: &[&str], scope: &str) -> NodeSpec {
        NodeSpec {
            id: id.into(),
            prompt: format!("do {id}"),
            category: None,
            role: None,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            write_scope: vec![scope.into()],
            read_only: false,
            kind: "work".into(),
        }
    }

    #[test]
    fn carry_forward_carries_unchanged_accepted_nodes_and_never_verify() {
        let dir = tempfile::tempdir().unwrap();
        set_state_dir_for_test(&dir.path().join("state"));
        let spec = carry_workspace(&dir);
        let (mut first, _) = define_with_carry(&spec, Some("feat1"), Some("base123")).unwrap();
        accept_with_handoff(&mut first, "a", &[]);
        accept_with_handoff(&mut first, "b", &[]);
        accept_with_handoff(&mut first, "verify", &both_met());
        save(&first).unwrap();
        assert_eq!(verdict(&first).state, "verified");

        let (mut second, report) =
            define_with_carry(&spec, Some("feat2"), Some("base123")).unwrap();
        assert_eq!(report.from_run, "feat1");
        let carried: Vec<&str> = report.carried.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(carried, vec!["a", "b"]);
        assert_eq!(
            report
                .not_carried
                .iter()
                .map(|n| (n.id.as_str(), n.reason.as_str()))
                .collect::<Vec<_>>(),
            vec![("verify", "verify_runs_again")]
        );
        assert_eq!(second.schema, SCHEMA);
        assert_eq!(second.carry_base.as_deref(), Some("base123"));
        assert_eq!(second.carried_from.as_deref(), Some("feat1"));
        let a = second.nodes.iter().find(|n| n.spec.id == "a").unwrap();
        assert_eq!(a.status, "carried");
        let from = a.carried_from.clone().unwrap();
        assert_eq!(from.run, "feat1");
        assert!(
            from.handoff
                .replace('\\', "/")
                .ends_with("feat1/handoff/a.md"),
            "{}",
            from.handoff
        );
        let ready_ids: Vec<&str> = ready(&second).iter().map(|n| n.spec.id.as_str()).collect();
        assert_eq!(ready_ids, vec!["verify"], "only verify runs again");
        assert_eq!(verdict(&second).state, "unverified");
        // a carried node is not settled in this run
        let err = settle(&mut second, "a", "accepted", None, &[]).unwrap_err();
        assert!(err.contains("carried"), "{err}");
        // verify passing over the carried work is what verifies the run
        accept_with_handoff(&mut second, "verify", &both_met());
        assert_eq!(verdict(&second).state, "verified");
    }

    #[test]
    fn carry_forward_refuses_changed_work_and_its_dependents() {
        let dir = tempfile::tempdir().unwrap();
        set_state_dir_for_test(&dir.path().join("state"));
        let mut spec = carry_workspace(&dir);
        spec.nodes[1].depends_on = vec!["a".into()];
        spec.nodes[2].depends_on = vec!["a".into(), "b".into()];
        let (mut first, _) = define_with_carry(&spec, Some("feat1"), Some("base123")).unwrap();
        for id in ["a", "b"] {
            accept_with_handoff(&mut first, id, &[]);
        }
        accept_with_handoff(&mut first, "verify", &both_met());
        save(&first).unwrap();

        let mut changed = spec.clone();
        changed.nodes[0].prompt = "build a, also JSON".into();
        let (_second, report) =
            define_with_carry(&changed, Some("feat2"), Some("base123")).unwrap();
        assert!(report.carried.is_empty(), "{:?}", report.carried);
        let refused: BTreeMap<&str, &str> = report
            .not_carried
            .iter()
            .map(|n| (n.id.as_str(), n.reason.as_str()))
            .collect();
        assert_eq!(refused.get("a"), Some(&"prompt_changed"));
        assert_eq!(refused.get("b"), Some(&"parent_runs_again"));
        assert_eq!(refused.get("verify"), Some(&"verify_runs_again"));

        let mut scope_changed = spec.clone();
        scope_changed.nodes[1].write_scope = vec!["src/b/other/**".into()];
        let (_third, report) =
            define_with_carry(&scope_changed, Some("feat3"), Some("base123")).unwrap();
        let carried: Vec<&str> = report.carried.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(carried, vec!["a"], "b changed scope; verify never carried");
    }

    #[test]
    fn carry_forward_without_a_matching_prior_run_carries_nothing_and_keeps_base() {
        let dir = tempfile::tempdir().unwrap();
        set_state_dir_for_test(&dir.path().join("state"));
        let spec = carry_workspace(&dir);
        let (first, _) = define_with_carry(&spec, Some("feat1"), Some("base123")).unwrap();
        let (second, report) = define_with_carry(&spec, Some("feat2"), Some("otherbase")).unwrap();
        assert!(report.carried.is_empty());
        assert!(report
            .not_carried
            .iter()
            .all(|n| n.reason == "no_prior_run"));
        assert_eq!(second.carry_base.as_deref(), Some("otherbase"));
        // a run defined without a base is never carried from
        let _ = define(&spec, Some("feat3")).unwrap();
        let (fourth, report) = define_with_carry(&spec, Some("feat4"), Some("otherbase")).unwrap();
        assert!(report.carried.is_empty(), "feat3 has no carry_base");
        assert_eq!(first.carry_base.as_deref(), Some("base123"));
        let ready_ids: Vec<&str> = ready(&fourth).iter().map(|n| n.spec.id.as_str()).collect();
        assert_eq!(ready_ids, vec!["a", "b"]);
        // an invalid base is refused before anything is written
        for bad in ["", "has space", &"x".repeat(65)] {
            let err = define_with_carry(&spec, Some("feat5"), Some(bad)).unwrap_err();
            assert!(err.contains("invalid_carry_forward"), "{err}");
            assert!(!run_dir("feat5").join("run.json").exists());
        }
    }

    #[test]
    fn carry_forward_refuses_a_missing_prior_handoff_and_a_failed_node() {
        let dir = tempfile::tempdir().unwrap();
        set_state_dir_for_test(&dir.path().join("state"));
        let spec = carry_workspace(&dir);
        let (mut first, _) = define_with_carry(&spec, Some("feat1"), Some("base123")).unwrap();
        accept_with_handoff(&mut first, "a", &[]);
        std::fs::create_dir_all(handoff_path("feat1", "b").parent().unwrap()).unwrap();
        std::fs::write(handoff_path("feat1", "b"), "b done").unwrap();
        settle(&mut first, "b", "failed", Some("boom"), &[]).unwrap();
        std::fs::remove_file(handoff_path("feat1", "a")).unwrap();
        save(&first).unwrap();
        let (_second, report) = define_with_carry(&spec, Some("feat2"), Some("base123")).unwrap();
        let refused: BTreeMap<&str, &str> = report
            .not_carried
            .iter()
            .map(|n| (n.id.as_str(), n.reason.as_str()))
            .collect();
        assert_eq!(refused.get("a"), Some(&"prior_handoff_missing"));
        assert_eq!(refused.get("b"), Some(&"prior_failed"));
        assert!(report.carried.is_empty());
    }

    #[test]
    fn extend_adds_a_round_reopens_verify_and_is_capped() {
        let (_d, mut rec) = fresh();
        // not finished yet: extend is refused
        let err = extend(&mut rec, &[work("c", &["a"], "src/c/**")], &[], None).unwrap_err();
        assert!(err.contains("run_not_done"), "{err}");
        accept_with_handoff(&mut rec, "a", &[]);
        accept_with_handoff(&mut rec, "b", &[]);
        accept_with_handoff(&mut rec, "verify", &both_met());
        assert_eq!(verdict(&rec).state, "verified");
        assert!(rec.closed);

        let extra = Criterion {
            id: "c3".into(),
            text: "extra done".into(),
        };
        let ids = extend(&mut rec, &[work("c", &["a"], "src/c/**")], &[extra], None).unwrap();
        assert_eq!(ids, vec!["c"]);
        assert_eq!(rec.extends, vec![vec!["c".to_string()]]);
        assert!(!rec.closed);
        let c = rec.nodes.iter().find(|n| n.spec.id == "c").unwrap();
        assert_eq!(c.origin, "extend:1");
        assert_eq!(c.status, "pending");
        let v = rec.nodes.iter().find(|n| n.spec.id == "verify").unwrap();
        assert_eq!(v.status, "pending", "verify re-opened over the new work");
        assert!(v.spec.depends_on.contains(&"c".to_string()));
        assert!(v.criteria.is_empty());
        assert_eq!(verdict(&rec).state, "unverified");
        let ready_ids: Vec<&str> = ready(&rec).iter().map(|n| n.spec.id.as_str()).collect();
        assert_eq!(ready_ids, vec!["c"], "verify waits for the new node");

        accept_with_handoff(&mut rec, "c", &[]);
        let all_met = vec![
            ("c1".to_string(), "met".to_string()),
            ("c2".to_string(), "met".to_string()),
            ("c3".to_string(), "met".to_string()),
        ];
        accept_with_handoff(&mut rec, "verify", &all_met);
        assert_eq!(verdict(&rec).state, "verified");

        // round 2, then the cap
        let ids = extend(&mut rec, &[work("d", &["c"], "src/d/**")], &[], None).unwrap();
        assert_eq!(ids, vec!["d"]);
        assert_eq!(
            rec.nodes.iter().find(|n| n.spec.id == "d").unwrap().origin,
            "extend:2"
        );
        accept_with_handoff(&mut rec, "d", &[]);
        accept_with_handoff(&mut rec, "verify", &all_met);
        let err = extend(&mut rec, &[work("e", &["d"], "src/e/**")], &[], None).unwrap_err();
        assert!(err.contains("extend_limit_reached"), "{err}");
    }

    #[test]
    fn extend_refuses_bad_rounds_without_changing_the_record() {
        let (_d, mut rec) = fresh();
        accept_with_handoff(&mut rec, "a", &[]);
        accept_with_handoff(&mut rec, "b", &[]);
        accept_with_handoff(&mut rec, "verify", &both_met());
        let before = serde_json::to_string(&rec).unwrap();

        // empty round
        assert!(extend(&mut rec, &[], &[], None)
            .unwrap_err()
            .contains("empty_graph"));
        // existing id, a new verify node, unknown dep, self dep
        assert!(extend(&mut rec, &[work("a", &[], "src/x/**")], &[], None)
            .unwrap_err()
            .contains("duplicate_id"));
        let mut v = work("verify2", &["a"], "src/v/**");
        v.kind = "verify".into();
        assert!(extend(&mut rec, &[v], &[], None)
            .unwrap_err()
            .contains("multiple_verify_nodes"));
        assert!(
            extend(&mut rec, &[work("c", &["ghost"], "src/c/**")], &[], None)
                .unwrap_err()
                .contains("unknown_dependency")
        );
        assert!(
            extend(&mut rec, &[work("c", &["c"], "src/c/**")], &[], None)
                .unwrap_err()
                .contains("self_dependency")
        );
        // same layer as `a` (no edge) and overlapping scope
        assert!(extend(&mut rec, &[work("c", &[], "src/a/x.rs")], &[], None)
            .unwrap_err()
            .contains("shared_write_scope"));
        // duplicate criterion id
        let dup = Criterion {
            id: "c1".into(),
            text: "again".into(),
        };
        assert!(
            extend(&mut rec, &[work("c", &["a"], "src/c/**")], &[dup], None)
                .unwrap_err()
                .contains("duplicate_criterion")
        );
        // found_by must name a node in the run
        assert!(extend(
            &mut rec,
            &[work("c", &["a"], "src/c/**")],
            &[],
            Some("ghost")
        )
        .unwrap_err()
        .contains("unknown_node"));
        assert_eq!(serde_json::to_string(&rec).unwrap(), before);
    }

    #[test]
    fn a_schema_1_record_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        set_state_dir_for_test(dir.path());
        let run_dir = run_dir("old");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(
            run_dir.join("run.json"),
            r#"{"schema":1,"run":"old","goal":"g","workspace":"/tmp","created_at":1,
                "max_repair_cycles":2,"nodes":[{"id":"a","prompt":"p","kind":"work","status":"pending"}]}"#,
        )
        .unwrap();
        let rec = load("old").unwrap();
        assert_eq!(rec.schema, 1);
        assert!(rec.carry_base.is_none());
        assert!(rec.extends.is_empty());
        assert!(rec.nodes[0].carried_from.is_none());
    }

    #[test]
    fn default_run_id_is_stable_and_readable() {
        let a = default_run_id("Ship the thing!");
        let b = default_run_id("Ship the thing!");
        assert_eq!(a, b);
        assert!(a.starts_with("ship-the-thing-"));
    }
}
