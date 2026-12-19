use std::io::Read;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::json;

use dag_run::{
    define, define_with_carry, dispatch_nodes, extend, load, ready, render_status, repair,
    run_ready, settle, spec::validate, state, verdict, Extension, RunRecord, Spec,
};

#[derive(Parser)]
#[command(
    name = "dag-run",
    version,
    about = "Run a goal as a graph of small nodes: parallel ready nodes, write-scope isolation, repair, verify"
)]
struct Cli {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate a spec: edges, cycles, verify node, same-layer write-scope conflicts.
    Validate {
        #[arg(long)]
        spec: String,
    },
    /// Create a run from a spec.
    Define {
        #[arg(long)]
        spec: String,
        #[arg(long)]
        run: Option<String>,
        /// Base revision (commit sha or tag): carry accepted nodes forward
        /// from an earlier run of the same goal, workspace and base.
        #[arg(long)]
        carry_forward: Option<String>,
    },
    /// Add a round of nodes to a run whose every node passed (at most 2).
    Extend {
        #[arg(long)]
        run: String,
        /// JSON file: {nodes:[...], criteria:[...]} (criteria optional, new ids only).
        #[arg(long)]
        spec: String,
        /// The node whose check found the missing work (default: the verify node).
        #[arg(long)]
        found_by: Option<String>,
    },
    /// Show the run: nodes, statuses, ready set and verdict.
    Status {
        #[arg(long)]
        run: Option<String>,
    },
    /// Print the ready nodes with their lane and handoff path.
    Ready {
        #[arg(long)]
        run: Option<String>,
    },
    /// Record that a node's child returned (report, not accepted).
    Report {
        #[arg(long)]
        run: String,
        #[arg(long)]
        node: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Settle a node: accepted, failed or blocked.
    Settle {
        #[arg(long)]
        run: String,
        #[arg(long)]
        node: String,
        #[arg(long)]
        outcome: String,
        #[arg(long)]
        note: Option<String>,
        /// `id=met,id2=unmet` for the verify node's criteria.
        #[arg(long)]
        criteria: Option<String>,
        /// Warn when the workspace changed outside this node's write_scope since dispatch.
        #[arg(long)]
        verify_workspace: bool,
    },
    /// Add a repair node for a failed or blocked node.
    Repair {
        #[arg(long)]
        run: String,
        #[arg(long)]
        node: String,
        #[arg(long)]
        strategy: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
    },
    /// The derived verdict: verified, needs_repair, blocked or unverified.
    Verdict {
        #[arg(long)]
        run: Option<String>,
    },
    /// Ask whether a node may write a path (exit 0 allowed, 2 denied, 1 error).
    ScopeCheck {
        #[arg(long)]
        run: String,
        #[arg(long)]
        node: String,
        #[arg(long)]
        path: String,
    },
    /// List runs.
    Runs,
    /// Execute ready nodes in parallel until nothing more can start.
    Run {
        #[arg(long)]
        spec: Option<String>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long, default_value = "4")]
        max_parallel: usize,
        /// Executor argv template: {prompt} {model} {provider} {effort} {handoff} {node} {goal}.
        #[arg(long = "exec")]
        exec_template: Option<String>,
        #[arg(long)]
        auto_accept: bool,
    },
}

fn read_spec(path: &str) -> Result<Spec, String> {
    let raw = if path == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("stdin: {e}"))?;
        buf
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?
    };
    serde_json::from_str(&raw).map_err(|e| format!("parse spec: {e}"))
}

fn parse_criteria_arg(raw: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let Some(raw) = raw else { return Ok(out) };
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (id, status) = part
            .split_once('=')
            .ok_or_else(|| format!("criteria `{part}` must be id=status"))?;
        out.push((id.trim().to_string(), status.trim().to_string()));
    }
    Ok(out)
}

fn require_run(cli_run: &Option<String>) -> Result<String, String> {
    cli_run.clone().ok_or_else(|| "no --run given".to_string())
}

fn print_json<T: serde::Serialize>(value: &T) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(s) => {
            println!("{s}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("dag-run: {e}");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("dag-run: {e}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: &Cli) -> Result<ExitCode, String> {
    match &cli.command {
        Command::Validate { spec } => {
            let s = read_spec(spec)?;
            let v = validate(&s);
            if cli.json {
                return Ok(print_json(&v));
            }
            if v.ok {
                for (i, layer) in v.layers.iter().enumerate() {
                    println!("layer {i}: {}", layer.join(", "));
                }
                println!(
                    "valid: {} node(s), no shared write scope in any layer",
                    s.nodes.len()
                );
                Ok(ExitCode::SUCCESS)
            } else {
                for p in &v.problems {
                    println!("{}: {}", p.code, p.message);
                }
                Ok(ExitCode::from(2))
            }
        }
        Command::Define {
            spec,
            run,
            carry_forward,
        } => {
            let s = read_spec(spec)?;
            let (rec, carry) = define_with_carry(&s, run.as_deref(), carry_forward.as_deref())?;
            if cli.json {
                let mut payload = json!({
                    "run": rec.run,
                    "state_dir": state::run_dir(&rec.run).to_string_lossy(),
                    "carry_forward": carry,
                });
                if carry_forward.is_some() {
                    payload["carried"] = json!(carry.carried);
                }
                Ok(print_json(&payload))
            } else {
                println!("defined run {} ({} nodes)", rec.run, rec.nodes.len());
                if carry_forward.is_some() {
                    println!("{}", render_carry(&carry));
                }
                print!("{}", render_status(&rec));
                Ok(ExitCode::SUCCESS)
            }
        }
        Command::Extend {
            run,
            spec,
            found_by,
        } => {
            let raw = std::fs::read_to_string(spec).map_err(|e| format!("read {spec}: {e}"))?;
            let ext: Extension =
                serde_json::from_str(&raw).map_err(|e| format!("parse extension: {e}"))?;
            let rec = state::with_lock(run, || {
                let mut rec = load(run)?;
                extend(&mut rec, &ext.nodes, &ext.criteria, found_by.as_deref())?;
                state::save(&rec)?;
                Ok(rec)
            })?;
            if cli.json {
                Ok(print_json(&json!({
                    "run": run,
                    "round": rec.extends.len(),
                    "added": rec.extends.last(),
                    "verdict": verdict(&rec),
                })))
            } else {
                let added = rec.extends.last().cloned().unwrap_or_default();
                println!(
                    "{run}: extend round {} added {} (verify re-opened)",
                    rec.extends.len(),
                    added.join(", ")
                );
                Ok(ExitCode::SUCCESS)
            }
        }
        Command::Status { run } => {
            let run_id = require_run(run)?;
            let rec = load(&run_id)?;
            if cli.json {
                Ok(print_json(&status_payload(&rec)))
            } else {
                print!("{}", render_status(&rec));
                Ok(ExitCode::SUCCESS)
            }
        }
        Command::Ready { run } => {
            let run_id = require_run(run)?;
            // Dispatching a node: record the workspace snapshot its settle can
            // later diff against (only written when a snapshot was missing).
            let rec = state::with_lock(&run_id, || {
                let mut rec = load(&run_id)?;
                if state::snapshot_ready(&mut rec)? > 0 {
                    state::save(&rec)?;
                }
                Ok(rec)
            })?;
            let nodes = dispatch_nodes(&rec);
            if cli.json {
                Ok(print_json(&nodes))
            } else {
                if nodes.is_empty() {
                    println!("no node is ready");
                }
                for n in nodes {
                    let lane = if n.lane.resolved {
                        format!(
                            "{} @ {} [{}]",
                            n.lane.model.as_deref().unwrap_or("?"),
                            n.lane.effort.as_deref().unwrap_or("default"),
                            n.lane.provider.as_deref().unwrap_or("-")
                        )
                    } else {
                        "unrouted (lane-router not resolved)".to_string()
                    };
                    println!(
                        "node {} ({}) lane: {lane}\n  handoff: {}\n  scope: {}\n",
                        n.id,
                        n.kind,
                        n.handoff,
                        if n.read_only {
                            "read_only".to_string()
                        } else {
                            n.write_scope.join(",")
                        }
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
        }
        Command::Report { run, node, note } => {
            state::with_lock(run, || {
                let mut rec = load(run)?;
                state::mark_reported(&mut rec, node, note.as_deref())?;
                state::save(&rec)
            })?;
            if cli.json {
                Ok(print_json(
                    &json!({"run": run, "node": node, "status": "reported"}),
                ))
            } else {
                println!("{run}/{node}: reported");
                Ok(ExitCode::SUCCESS)
            }
        }
        Command::Settle {
            run,
            node,
            outcome,
            note,
            criteria,
            verify_workspace,
        } => {
            let crits = parse_criteria_arg(criteria.as_deref())?;
            let rec = state::with_lock(run, || {
                let mut rec = load(run)?;
                settle(&mut rec, node, outcome, note.as_deref(), &crits)?;
                state::save(&rec)?;
                Ok(rec)
            })?;
            let v = verdict(&rec);
            let diff = if *verify_workspace {
                Some(state::verify_workspace(&rec, node)?)
            } else {
                None
            };
            if cli.json {
                let mut payload =
                    json!({"run": run, "node": node, "outcome": outcome, "verdict": v});
                if let Some(d) = &diff {
                    payload["workspace"] = json!(d);
                }
                Ok(print_json(&payload))
            } else {
                println!("{run}/{node}: {outcome}; verdict: {}", v.state);
                if let Some(d) = &diff {
                    for path in &d.out_of_scope {
                        println!("  workspace warning: {path} changed outside the write_scope of node {node}");
                    }
                    if d.out_of_scope.is_empty() && !d.changed.is_empty() {
                        println!(
                            "  workspace: {} changed path(s), all inside the write_scope",
                            d.changed.len()
                        );
                    }
                    if d.truncated {
                        println!(
                            "  workspace warning: snapshot truncated at {} files",
                            state::SNAPSHOT_LIMIT
                        );
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
        }
        Command::Repair {
            run,
            node,
            strategy,
            prompt,
        } => {
            let (rec, new_id) = state::with_lock(run, || {
                let mut rec = load(run)?;
                let new_id = repair(&mut rec, node, strategy.as_deref(), prompt.as_deref())?;
                state::save(&rec)?;
                Ok((rec, new_id))
            })?;
            if cli.json {
                Ok(print_json(
                    &json!({"run": run, "repair_node": new_id, "verdict": verdict(&rec)}),
                ))
            } else {
                println!("{run}: added repair node {new_id}");
                Ok(ExitCode::SUCCESS)
            }
        }
        Command::Verdict { run } => {
            let run_id = require_run(run)?;
            let rec = load(&run_id)?;
            let v = verdict(&rec);
            if cli.json {
                Ok(print_json(&v))
            } else {
                println!("{}: {}", rec.run, v.state);
                println!("  {}", v.summary);
                if !v.open.is_empty() {
                    println!("  open: {}", v.open.join(", "));
                }
                if !v.unmet_criteria.is_empty() {
                    println!("  unmet: {}", v.unmet_criteria.join(", "));
                }
                Ok(ExitCode::SUCCESS)
            }
        }
        Command::ScopeCheck { run, node, path } => {
            let rec = load(run)?;
            let d = dag_run::guard::check(&rec, node, path)?;
            if cli.json {
                let _ = print_json(
                    &json!({"run": run, "node": node, "path": path, "allowed": d.allowed, "reason": d.reason}),
                );
            } else {
                println!(
                    "{}: {}",
                    if d.allowed { "allowed" } else { "denied" },
                    d.reason
                );
            }
            Ok(if d.allowed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }
        Command::Runs => {
            let runs = state::list_runs();
            if cli.json {
                Ok(print_json(&runs))
            } else {
                for r in runs {
                    println!("{r}");
                }
                Ok(ExitCode::SUCCESS)
            }
        }
        Command::Run {
            spec,
            run,
            max_parallel,
            exec_template,
            auto_accept,
        } => {
            let run_id = match (spec, run) {
                (Some(path), run_override) => {
                    let s = read_spec(path)?;
                    define(&s, run_override.as_deref())?.run
                }
                (None, Some(r)) => r.clone(),
                (None, None) => return Err("run needs --spec FILE or --run ID".to_string()),
            };
            let template = exec_template.clone().unwrap_or_default();
            let rec = state::with_lock(&run_id, || {
                let mut rec = load(&run_id)?;
                let summary = run_ready(&mut rec, &template, *max_parallel, *auto_accept)?;
                state::save(&rec)?;
                Ok((rec, summary))
            })?;
            let (rec, summary) = rec;
            let v = verdict(&rec);
            if cli.json {
                Ok(print_json(
                    &json!({"run": run_id, "summary": summary, "verdict": v}),
                ))
            } else {
                println!(
                    "run {}: started {} accepted {} reported {} failed {} in {} batch(es); verdict: {} ({} of {} ready left)",
                    run_id,
                    summary.started,
                    summary.accepted,
                    summary.reported,
                    summary.failed,
                    summary.batches,
                    v.state,
                    ready(&rec).len(),
                    rec.nodes.len()
                );
                for n in &summary.notes {
                    println!("  note: {n}");
                }
                Ok(if v.state == "verified" {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(3)
                })
            }
        }
    }
}

fn status_payload(rec: &RunRecord) -> serde_json::Value {
    let carried: Vec<serde_json::Value> = rec
        .nodes
        .iter()
        .filter(|n| n.status == "carried")
        .map(|n| {
            let from = n.carried_from.clone().unwrap_or_default();
            json!({
                "id": n.spec.id,
                "from_run": from.run,
                "reason": from.reason,
                "handoff": from.handoff,
            })
        })
        .collect();
    json!({
        "run": rec.run,
        "goal": rec.goal,
        "workspace": rec.workspace,
        "closed": rec.closed,
        "verdict": verdict(rec),
        "ready": ready(rec).iter().map(|n| n.spec.id.clone()).collect::<Vec<_>>(),
        "carried": carried,
        "extends": rec.extends,
        "carry_base": rec.carry_base,
        "record": rec,
    })
}

fn render_carry(carry: &dag_run::CarryReport) -> String {
    if carry.carried.is_empty() {
        let why = carry
            .not_carried
            .iter()
            .map(|n| format!("{}={}", n.id, n.reason))
            .collect::<Vec<_>>()
            .join(", ");
        return format!("carry_forward {}: carried nothing ({why})\n", carry.base);
    }
    let carried = carry
        .carried
        .iter()
        .map(|c| c.id.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let refused = carry
        .not_carried
        .iter()
        .map(|n| format!("{}={}", n.id, n.reason))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "carry_forward {}: carried {} from run {} ({carried}); not carried: {refused}\n",
        carry.base,
        carry.carried.len(),
        carry.from_run
    )
}
