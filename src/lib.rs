//! dag-run: a goal becomes a graph of small nodes; ready nodes run in
//! parallel, failed nodes are repaired, a separate verify node checks the goal.

pub mod exec;
pub mod guard;
pub mod lane;
pub mod spec;
pub mod state;

pub use exec::{build_argv, parse_criteria, run_ready, RunSummary};
pub use lane::{resolve_lane, LaneView};
pub use spec::{layers, validate, Criterion, Extension, NodeSpec, Problem, Spec, Validation};
pub use state::{
    define, define_with_carry, dispatch_nodes, extend, load, ready, repair, settle, verdict,
    CarryReport, RunRecord, Verdict,
};

/// Render a status view as plain text.
pub fn render_status(rec: &RunRecord) -> String {
    let v = verdict(rec);
    let mut out = String::new();
    out.push_str(&format!("run {}  goal: {}\n", rec.run, rec.goal));
    out.push_str(&format!("verdict: {}\n", v.state));
    for n in &rec.nodes {
        let deps = if n.spec.depends_on.is_empty() {
            "-".to_string()
        } else {
            n.spec.depends_on.join(",")
        };
        let scope = if n.spec.read_only {
            "read_only".to_string()
        } else if n.spec.write_scope.is_empty() {
            "-".to_string()
        } else {
            n.spec.write_scope.join(",")
        };
        out.push_str(&format!(
            "  {:<22} {:<9} {:<9} deps={:<12} scope={:<24} origin={}\n",
            n.spec.id, n.spec.kind, n.status, deps, scope, n.origin
        ));
        if !n.note.is_empty() {
            out.push_str(&format!("      note: {}\n", n.note.replace('\n', " ")));
        }
    }
    let r: Vec<&str> = ready(rec).iter().map(|n| n.spec.id.as_str()).collect();
    if !r.is_empty() {
        out.push_str(&format!("ready: {}\n", r.join(", ")));
    }
    if !v.unmet_criteria.is_empty() {
        out.push_str(&format!(
            "unmet criteria: {}\n",
            v.unmet_criteria.join(", ")
        ));
    }
    out.push_str(&format!(
        "repair cycles: {} of {}\n",
        format_cycles(&v),
        rec.max_repair_cycles
    ));
    out
}

fn format_cycles(v: &Verdict) -> String {
    if v.repair_cycles.is_empty() {
        return "none used".to_string();
    }
    v.repair_cycles
        .iter()
        .map(|(k, n)| format!("{k}={n}"))
        .collect::<Vec<_>>()
        .join(" ")
}
