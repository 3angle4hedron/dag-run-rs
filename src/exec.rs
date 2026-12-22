//! Executor: turn a ready node into a fixed-argv command and run the ready
//! batch in parallel. No shell is spawned: the template is split on whitespace
//! (quotes group words) and placeholders are substituted, so node text never
//! becomes shell syntax.

use std::io::Write;
use std::process::Command;

use crate::state::{self, DispatchNode, Result, RunRecord};

/// Env var the executor sets on every child: `<run>/<node>`.
pub const BINDING_ENV: &str = "DAG_RUN_BINDING";

/// Split a template into argv words. Single or double quotes group a word;
/// there is no expansion, escape processing or shell operator.
pub fn split_template(template: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has_word = false;
    for ch in template.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    has_word = true;
                } else if ch.is_whitespace() {
                    if has_word || !cur.is_empty() {
                        words.push(std::mem::take(&mut cur));
                        has_word = false;
                    }
                } else {
                    cur.push(ch);
                }
            }
        }
    }
    if has_word || !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Default executor: Lobotomy Labs one-shot on the lane's model, or the host default.
pub fn default_template(node: &DispatchNode) -> String {
    match (&node.lane.model, &node.lane.provider, &node.lane.effort) {
        (Some(model), provider, effort) => {
            let mut t = format!("lobotomy -z {{prompt}} -m {model}");
            if let Some(p) = provider {
                t.push_str(&format!(" --provider {p}"));
            }
            if let Some(e) = effort {
                t.push_str(&format!(" --reasoning {e}"));
            }
            t
        }
        _ => "lobotomy -z {prompt}".to_string(),
    }
}

/// Substitute `{prompt} {model} {provider} {effort} {handoff} {node} {goal}`
/// in every argv word. A provider/effort with no lane resolution is left out
/// of the default template; in a custom template the placeholder becomes empty.
pub fn build_argv(node: &DispatchNode, template: &str, goal: &str) -> Vec<String> {
    let words = if template.trim().is_empty() {
        split_template(&default_template(node))
    } else {
        split_template(template)
    };
    let mut argv: Vec<String> = Vec::new();
    for word in words {
        let mut w = word
            .replace("{prompt}", &node.prompt)
            .replace("{model}", node.lane.model.as_deref().unwrap_or(""))
            .replace("{provider}", node.lane.provider.as_deref().unwrap_or(""))
            .replace("{effort}", node.lane.effort.as_deref().unwrap_or(""))
            .replace("{handoff}", &node.handoff)
            .replace("{node}", &node.id)
            .replace("{goal}", goal);
        if w.is_empty() {
            continue;
        }
        w = w.trim().to_string();
        if !w.is_empty() {
            argv.push(w);
        }
    }
    argv
}

/// Parse `CRITERION <id>: <status>` lines out of a verify node's handoff. A
/// marker counts at any line start or right after other text, so a handoff
/// that starts with a report line and no blank line still parses.
pub fn parse_criteria(text: &str, known: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let segment = match line.find("CRITERION ") {
            Some(idx) => &line[idx..],
            None => continue,
        };
        let rest = &segment["CRITERION ".len()..];
        let Some((id, status)) = rest.split_once(':') else {
            continue;
        };
        let id = id.trim().to_string();
        let status = status.trim().to_ascii_lowercase();
        if known.contains(&id)
            && ["met", "unmet", "blocked", "not_checked"].contains(&status.as_str())
        {
            out.push((id, status));
        }
    }
    out
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RunSummary {
    pub started: usize,
    pub accepted: usize,
    pub reported: usize,
    pub failed: usize,
    pub batches: usize,
    pub notes: Vec<String>,
}

fn run_one(
    node: &DispatchNode,
    template: &str,
    goal: &str,
    cwd: &str,
    run: &str,
) -> (String, bool, String) {
    let argv = build_argv(node, template, goal);
    if argv.is_empty() {
        return (node.id.clone(), false, "empty executor argv".to_string());
    }
    let result = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(cwd)
        // Binds the child to its node for the write-scope guard hook.
        .env(BINDING_ENV, format!("{run}/{}", node.id))
        .output();
    match result {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            let ok = out.status.success();
            if let Some(parent) = std::path::Path::new(&node.handoff).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut body = format!(
                "# node {}\n\nexit: {}\n\n## stdout\n\n{}\n\n## stderr\n\n{}\n",
                node.id,
                out.status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".to_string()),
                stdout,
                stderr
            );
            if !ok {
                body.push_str(&format!("\n## failure\n\nexit status {}\n", out.status));
            }
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&node.handoff)
                .and_then(|mut f| f.write_all(body.as_bytes()));
            (node.id.clone(), ok, stderr.clone())
        }
        Err(e) => (node.id.clone(), false, format!("spawn {}: {e}", argv[0])),
    }
}

fn tail(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let skip = trimmed.chars().count() - max;
    trimmed.chars().skip(skip).collect()
}

/// Run every currently-ready node (in batches of `max_parallel`), settle what
/// the exit status proves, and return a summary. Exit 0 marks a node
/// `reported` (or `accepted` when `auto_accept`); a non-zero exit marks it
/// `failed` with the stderr tail as its note. A verify node's criteria come
/// from `CRITERION <id>: <status>` lines in its handoff.
pub fn run_ready(
    rec: &mut RunRecord,
    template: &str,
    max_parallel: usize,
    auto_accept: bool,
) -> Result<RunSummary> {
    let batch_size = max_parallel.max(1);
    let mut summary = RunSummary::default();
    let mut guard = 0;
    loop {
        guard += 1;
        if guard > 200 {
            summary.notes.push("stopped after 200 batches".to_string());
            break;
        }
        // Snapshot the workspace for nodes about to be dispatched, so a later
        // `settle --verify-workspace` can name what changed since.
        state::snapshot_ready(rec)?;
        let nodes = state::dispatch_nodes(rec);
        if nodes.is_empty() {
            break;
        }
        // The handoff file's directory exists before the child is spawned so a
        // child (or a shell redirect in an executor template) can write it.
        for n in &nodes {
            if let Some(parent) = std::path::Path::new(&n.handoff).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let mut progressed = false;
        for chunk in nodes.chunks(batch_size) {
            summary.batches += 1;
            let workspace = rec.workspace.clone();
            let goal = rec.goal.clone();
            let run = rec.run.clone();
            let results: Vec<(String, bool, String)> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|n| {
                        let template = template.to_string();
                        let goal = goal.clone();
                        let workspace = workspace.clone();
                        let run = run.clone();
                        scope.spawn(move || run_one(n, &template, &goal, &workspace, &run))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join()
                            .unwrap_or_else(|_| ("?".into(), false, "executor panicked".into()))
                    })
                    .collect()
            });
            for (id, ok, stderr) in results {
                summary.started += 1;
                let known: Vec<String> = rec.criteria.iter().map(|c| c.id.clone()).collect();
                if ok {
                    let is_verify = rec
                        .nodes
                        .iter()
                        .any(|n| n.spec.id == id && n.spec.kind == "verify");
                    if auto_accept {
                        let note = Some("exit 0");
                        if is_verify {
                            let handoff = state::handoff_path(&rec.run, &id);
                            let text = std::fs::read_to_string(&handoff).unwrap_or_default();
                            let criteria = parse_criteria(&text, &known);
                            match state::settle(rec, &id, "accepted", note, &criteria) {
                                Ok(()) => summary.accepted += 1,
                                Err(e) => summary.notes.push(format!("{id}: {e}")),
                            }
                        } else {
                            match state::settle(rec, &id, "accepted", note, &[]) {
                                Ok(()) => summary.accepted += 1,
                                Err(e) => summary.notes.push(format!("{id}: {e}")),
                            }
                        }
                        progressed = true;
                    } else {
                        match state::mark_reported(
                            rec,
                            &id,
                            Some("executor exit 0; awaiting settle"),
                        ) {
                            Ok(()) => {
                                summary.reported += 1;
                                progressed = true;
                            }
                            Err(e) => summary.notes.push(format!("{id}: {e}")),
                        }
                    }
                } else {
                    let note = tail(&stderr, 400);
                    match state::settle(rec, &id, "failed", Some(&note), &[]) {
                        Ok(()) => {
                            summary.failed += 1;
                            progressed = true;
                        }
                        Err(e) => summary.notes.push(format!("{id}: {e}")),
                    }
                }
            }
        }
        if !progressed {
            break;
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lane::LaneView;
    use crate::spec::Spec;

    fn node(id: &str, prompt: &str) -> DispatchNode {
        DispatchNode {
            id: id.into(),
            kind: "work".into(),
            category: Some("deep".into()),
            role: None,
            prompt: prompt.into(),
            write_scope: vec![],
            read_only: false,
            attempt: 1,
            handoff: "/tmp/handoff.md".into(),
            lane: LaneView {
                resolved: true,
                category: Some("deep".into()),
                model: Some("opus".into()),
                provider: Some("claude-direct".into()),
                effort: Some("high".into()),
                chain: vec![],
                error: None,
            },
        }
    }

    #[test]
    fn template_split_groups_quotes() {
        assert_eq!(
            split_template("sh -c 'echo hi' x"),
            vec!["sh", "-c", "echo hi", "x"]
        );
        assert_eq!(split_template("a \"b c\" d"), vec!["a", "b c", "d"]);
    }

    #[test]
    fn default_template_uses_the_lane() {
        let n = node("a", "do it");
        assert_eq!(
            default_template(&n),
            "lobotomy -z {prompt} -m opus --provider claude-direct --reasoning high"
        );
        let argv = build_argv(&n, "", "goal");
        assert_eq!(argv[0], "lobotomy");
        assert_eq!(argv[2], "do it");
        assert!(argv.contains(&"opus".to_string()));
    }

    #[test]
    fn custom_template_substitutes_every_placeholder() {
        let n = node("a", "hello world");
        let argv = build_argv(
            &n,
            "tool --node {node} --out {handoff} --goal \"{goal}\" --p {prompt}",
            "G",
        );
        assert_eq!(argv[0], "tool");
        assert_eq!(argv[2], "a");
        assert!(argv.iter().any(|w| w == "--goal=G") || argv.contains(&"G".to_string()));
        assert!(argv.contains(&"hello world".to_string()));
    }

    #[test]
    fn criteria_lines_parse_only_known_ids_and_statuses() {
        let known = vec!["c1".to_string(), "c2".to_string()];
        let text =
            "CRITERION c1: met\nCRITERION c2: UNMET\nCRITERION c9: met\nnoise\nCRITERION c1: bogus";
        assert_eq!(
            parse_criteria(text, &known),
            vec![
                ("c1".to_string(), "met".to_string()),
                ("c2".to_string(), "unmet".to_string())
            ]
        );
    }

    fn spec() -> Spec {
        serde_json::from_str(
            r#"{
              "goal": "run two nodes",
              "criteria": [{"id":"c1","text":"both handoffs exist"}],
              "nodes": [
                {"id":"a","prompt":"a","category":"quick","depends_on":[],"write_scope":["a.txt"]},
                {"id":"b","prompt":"b","category":"quick","depends_on":[],"write_scope":["b.txt"]},
                {"id":"verify","prompt":"v","kind":"verify","read_only":true,"depends_on":["a","b"]}
              ]
            }"#,
        )
        .unwrap()
    }

    /// Fake executor template: POSIX `sh -c` on unix, a `.cmd` script invoked via
    /// `cmd /C` on Windows so the test does not depend on a POSIX shell or on
    /// Windows paths surviving shell escaping.
    #[cfg_attr(unix, allow(dead_code))]
    fn fake_executor(dir: &std::path::Path, name: &str, unix: &str, win_body: &str) -> String {
        #[cfg(unix)]
        {
            let _ = (dir, name, win_body);
            unix.to_string()
        }
        #[cfg(windows)]
        {
            let _ = unix;
            let script = dir.join(format!("{name}.cmd"));
            std::fs::write(&script, format!("@echo off\r\n{win_body}\r\n")).unwrap();
            format!("cmd /C \"{}\" {{node}} {{handoff}}", script.display())
        }
    }

    #[test]
    fn runs_ready_nodes_in_parallel_and_accepts_with_criteria() {
        let dir = tempfile::tempdir().unwrap();
        state::set_state_dir_for_test(dir.path());
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let mut s = spec();
        s.workspace = Some(ws.to_string_lossy().to_string());
        let mut rec = state::define(&s, Some("exec1")).unwrap();
        // Fake executor: write a handoff; verify emits CRITERION lines.
        let template = fake_executor(
            dir.path(),
            "fake-criteria",
            "sh -c 'printf \"%s\" {node} > {handoff}; if [ {node} = verify ]; then echo \"CRITERION c1: met\" >> {handoff}; fi'",
            ">\"%~2\" echo %~1\r\nif \"%~1\"==\"verify\" echo CRITERION c1: met>>\"%~2\"",
        );
        let summary = run_ready(&mut rec, &template, 2, true).unwrap();
        assert_eq!(summary.accepted, 3, "{:?}", summary.notes);
        assert_eq!(summary.failed, 0);
        let v = state::verdict(&rec);
        assert_eq!(v.state, "verified", "{}", v.summary);
        assert!(state::handoff_path("exec1", "a").is_file());
    }

    #[test]
    fn failing_executor_marks_node_failed_with_stderr_tail() {
        let dir = tempfile::tempdir().unwrap();
        state::set_state_dir_for_test(dir.path());
        let mut s = spec();
        s.workspace = Some(dir.path().to_string_lossy().to_string());
        let mut rec = state::define(&s, Some("exec2")).unwrap();
        let template = fake_executor(
            dir.path(),
            "fake-fail",
            "sh -c 'echo boom >&2; exit 3'",
            "echo boom 1>&2\r\nexit /b 3",
        );
        let summary = run_ready(&mut rec, template.as_str(), 2, true).unwrap();
        assert_eq!(summary.failed, 2);
        assert_eq!(summary.accepted, 0);
        let node = rec.nodes.iter().find(|n| n.spec.id == "a").unwrap();
        assert_eq!(node.status, "failed");
        assert!(node.note.contains("boom"), "{}", node.note);
        // both build nodes failed, so nothing is ready; verify waits on them
        assert!(state::ready(&rec).is_empty());
    }

    #[test]
    fn without_auto_accept_exit_zero_is_reported_not_accepted() {
        let dir = tempfile::tempdir().unwrap();
        state::set_state_dir_for_test(dir.path());
        let mut s = spec();
        s.workspace = Some(dir.path().to_string_lossy().to_string());
        let mut rec = state::define(&s, Some("exec3")).unwrap();
        let template = fake_executor(
            dir.path(),
            "fake-ok",
            "sh -c 'echo ok > {handoff}'",
            "echo ok>\"%~2\"",
        );
        let summary = run_ready(&mut rec, &template, 2, false).unwrap();
        assert_eq!(summary.reported, 2);
        assert_eq!(summary.accepted, 0);
        assert!(state::verdict(&rec)
            .open
            .iter()
            .any(|o| o.contains("a [reported]")));
    }
}
