//! CLI twin of the Rattle `dag-policy` binary: identical commands, output and exit codes.
//! The decisions come from `dag_run::spec` itself, so this is the real oracle, not a copy.

use std::collections::BTreeMap;
use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

use dag_run::spec::{
    layer_of, normalize_scope, scopes_overlap, validate, NodeSpec, Spec, Validation,
};

const USAGE: &str = "usage: dag-policy <normalize RAW|overlap ENTRY_A ENTRY_B|layers NODE...|validate NODE...|selftest>\n";

fn print_usage(out: &mut io::Stdout) -> io::Result<()> {
    out.write_all(USAGE.as_bytes())?;
    out.flush()
}

fn write_line(out: &mut io::Stdout, text: &str) -> io::Result<()> {
    out.write_all(text.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}

fn write_text(out: &mut io::Stdout, text: &str) -> io::Result<()> {
    out.write_all(text.as_bytes())?;
    out.flush()
}

fn split_list(field: &str, sep: char) -> Vec<String> {
    if field.is_empty() {
        return Vec::new();
    }
    field.split(sep).map(|s| s.to_string()).collect()
}

/// One node token: `id|kind|read_only|dep1,dep2|scope1;scope2`.
fn parse_node(tok: &str) -> Option<NodeSpec> {
    let parts: Vec<&str> = tok.split('|').collect();
    if parts.len() != 5 {
        return None;
    }
    Some(NodeSpec {
        id: parts[0].to_string(),
        prompt: String::new(),
        category: None,
        role: None,
        depends_on: split_list(parts[3], ','),
        write_scope: split_list(parts[4], ';'),
        read_only: parts[2] == "1",
        kind: parts[1].to_string(),
    })
}

fn parse_nodes(args: &[String], from: usize) -> Option<Vec<NodeSpec>> {
    let mut nodes = Vec::new();
    for a in &args[from..] {
        nodes.push(parse_node(a)?);
    }
    Some(nodes)
}

fn join_csv(items: &[String]) -> String {
    items.join(",")
}

fn join_layers(layers: &[Vec<String>]) -> String {
    layers
        .iter()
        .map(|l| join_csv(l))
        .collect::<Vec<_>>()
        .join("|")
}

fn render_normalize(raw: &str) -> String {
    let e = normalize_scope(raw);
    let g = if e.glob { "1" } else { "0" };
    format!("glob={} prefix={}", g, e.prefix)
}

fn render_overlap(a: &str, b: &str) -> String {
    if scopes_overlap(&[a.to_string()], &[b.to_string()]).is_some() {
        "yes".to_string()
    } else {
        "no".to_string()
    }
}

/// Raw parents map (last duplicate id wins, like `BTreeMap::insert`), unfiltered:
/// `layer_of` drops unknown parents itself, matching the Rattle core.
fn raw_parents(nodes: &[NodeSpec]) -> BTreeMap<String, Vec<String>> {
    let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in nodes {
        parents.insert(n.id.clone(), n.depends_on.clone());
    }
    parents
}

fn render_layers(nodes: &[NodeSpec]) -> String {
    let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let parents = raw_parents(nodes);
    let (placed, stuck) = layer_of(&ids, &parents);
    if !stuck.is_empty() {
        return format!("cycle={}\n", join_csv(&stuck));
    }
    let depth = placed.values().max().map(|m| m + 1).unwrap_or(0);
    let mut layers: Vec<Vec<String>> = vec![Vec::new(); depth];
    for id in &ids {
        if let Some(l) = placed.get(id) {
            layers[*l].push(id.clone());
        }
    }
    let order: Vec<String> = layers.iter().flatten().cloned().collect();
    format!(
        "layers={}\norder={}\n",
        join_layers(&layers),
        join_csv(&order)
    )
}

fn render_validate(nodes: Vec<NodeSpec>) -> String {
    let spec = Spec {
        goal: "g".to_string(),
        criteria: Vec::new(),
        workspace: None,
        max_repair_cycles: None,
        nodes,
    };
    let v: Validation = validate(&spec);
    let ok = if v.ok { 1 } else { 0 };
    let mut out = format!("ok={} problems={}\n", ok, v.problems.len());
    for p in &v.problems {
        out.push_str(&format!(
            "problem {} nodes={} msg={}\n",
            p.code,
            join_csv(&p.nodes),
            p.message
        ));
    }
    out.push_str(&format!("layers={}\n", join_layers(&v.layers)));
    out.push_str(&format!("order={}\n", join_csv(&v.order)));
    out
}

fn nodes_of(tokens: &[&str]) -> Vec<NodeSpec> {
    tokens.iter().filter_map(|t| parse_node(t)).collect()
}

fn selftest() -> Vec<(&'static str, bool)> {
    let valid = nodes_of(&[
        "a|work|0||src/a/**",
        "b|work|0|a|src/a/**",
        "verify|verify|1|a,b|",
    ]);
    let shared = nodes_of(&[
        "a|work|0||src/**",
        "b|work|0||src/a.ts",
        "verify|verify|1|a,b|",
    ]);
    let cyclic = nodes_of(&["a|work|0|b|x", "b|work|0|a|y", "verify|verify|1|a,b|"]);
    let no_verify = nodes_of(&["a|work|0||x"]);
    let v = render_validate(valid);
    let s = render_validate(shared);
    let c = render_validate(cyclic);
    let n = render_validate(no_verify);
    let p = normalize_scope("./src/**/");
    let parsed = match parse_node("a|work|0|b,c|x;y") {
        Some(x) => {
            x.id == "a"
                && x.kind == "work"
                && !x.read_only
                && x.depends_on.len() == 2
                && x.write_scope.len() == 2
        }
        None => false,
    };
    let dot = normalize_scope(".");
    vec![
        ("normalize glob prefix", p.prefix == "src" && p.glob),
        (
            "normalize dot is empty prefix",
            dot.prefix.is_empty() && !dot.glob,
        ),
        (
            "normalize literal",
            normalize_scope("src/a.rs").prefix == "src/a.rs" && !normalize_scope("src/a.rs").glob,
        ),
        (
            "overlap glob covers file",
            scopes_overlap(&["src/**".to_string()], &["src/a/b.ts".to_string()]).is_some(),
        ),
        (
            "overlap sibling prefixes do not",
            scopes_overlap(&["src/a/**".to_string()], &["src/b/**".to_string()]).is_none(),
        ),
        (
            "valid graph ok",
            v.starts_with("ok=1") && v.contains("layers=a|b|verify\n"),
        ),
        ("valid graph order", v.contains("order=a,b,verify\n")),
        (
            "same layer shared scope refused",
            s.starts_with("ok=0") && s.contains("problem shared_write_scope nodes=a,b msg="),
        ),
        (
            "cycle named",
            c.starts_with("ok=0") && c.contains("problem cycle nodes=a,b,verify msg="),
        ),
        (
            "no verify named",
            n.starts_with("ok=0") && n.contains("problem no_verify_node nodes= msg="),
        ),
        ("node token parses", parsed),
    ]
}

fn main() -> io::Result<ExitCode> {
    let args: Vec<String> = env::args().collect();
    let mut out = io::stdout();
    if args.len() < 2 {
        print_usage(&mut out)?;
        return Ok(ExitCode::from(2));
    }
    match args[1].as_str() {
        "normalize" => {
            if args.len() != 3 {
                print_usage(&mut out)?;
                return Ok(ExitCode::from(2));
            }
            let line = render_normalize(&args[2]);
            write_line(&mut out, &line)?;
            Ok(ExitCode::SUCCESS)
        }
        "overlap" => {
            if args.len() != 4 {
                print_usage(&mut out)?;
                return Ok(ExitCode::from(2));
            }
            let line = render_overlap(&args[2], &args[3]);
            write_line(&mut out, &line)?;
            Ok(ExitCode::SUCCESS)
        }
        "layers" => match parse_nodes(&args, 2) {
            Some(nodes) => {
                let text = render_layers(&nodes);
                write_text(&mut out, &text)?;
                Ok(ExitCode::SUCCESS)
            }
            None => {
                print_usage(&mut out)?;
                Ok(ExitCode::from(2))
            }
        },
        "validate" => match parse_nodes(&args, 2) {
            Some(nodes) => {
                let text = render_validate(nodes);
                write_text(&mut out, &text)?;
                if text.starts_with("ok=1") {
                    Ok(ExitCode::SUCCESS)
                } else {
                    Ok(ExitCode::from(2))
                }
            }
            None => {
                print_usage(&mut out)?;
                Ok(ExitCode::from(2))
            }
        },
        "selftest" => {
            let checks = selftest();
            let mut passed = 0usize;
            let mut failed = 0usize;
            for (name, ok) in checks.iter() {
                if *ok {
                    write_line(&mut out, &format!("PASS {}", name))?;
                    passed += 1;
                } else {
                    write_line(&mut out, &format!("FAIL {}", name))?;
                    failed += 1;
                }
            }
            let summary = format!(
                "vectors: {} passed, {} failed, {} total",
                passed,
                failed,
                passed + failed
            );
            write_line(&mut out, &summary)?;
            if failed == 0 {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::from(1))
            }
        }
        _ => {
            print_usage(&mut out)?;
            Ok(ExitCode::from(2))
        }
    }
}
