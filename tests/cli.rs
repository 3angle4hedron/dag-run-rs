use std::process::Command;

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_dag-run"));
    c.env("LANE_ROUTER_BIN", "/nonexistent/lane-router-for-test");
    c
}

const SPEC: &str = r#"{
  "goal": "ship two files",
  "criteria": [{"id":"c1","text":"both files exist"}],
  "max_repair_cycles": 2,
  "nodes": [
    {"id":"a","prompt":"write a","category":"quick","depends_on":[],"write_scope":["src/a/**"]},
    {"id":"b","prompt":"write b","category":"quick","depends_on":[],"write_scope":["src/b/**"]},
    {"id":"verify","prompt":"check","kind":"verify","read_only":true,"depends_on":["a","b"]}
  ]
}"#;

#[test]
fn cli_define_ready_settle_repair_and_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let spec_path = dir.path().join("spec.json");
    std::fs::write(&spec_path, SPEC).unwrap();
    let state = dir.path().join("state");

    let out = bin()
        .args(["validate", "--spec", spec_path.to_str().unwrap(), "--json"])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true);

    let out = bin()
        .args([
            "define",
            "--spec",
            spec_path.to_str().unwrap(),
            "--run",
            "cli1",
            "--json",
        ])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = bin()
        .args(["ready", "--run", "cli1", "--json"])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    let ready: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let ids: Vec<&str> = ready
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["a", "b"]);

    // a fails, b is accepted, then a repair node is created and accepted
    for args in [
        vec![
            "settle",
            "--run",
            "cli1",
            "--node",
            "a",
            "--outcome",
            "failed",
            "--note",
            "boom",
        ],
        vec![
            "settle",
            "--run",
            "cli1",
            "--node",
            "b",
            "--outcome",
            "accepted",
        ],
        vec![
            "repair",
            "--run",
            "cli1",
            "--node",
            "a",
            "--strategy",
            "retry",
        ],
    ] {
        let out = bin()
            .args(&args)
            .env("DAG_RUN_STATE_DIR", &state)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let out = bin()
        .args([
            "settle",
            "--run",
            "cli1",
            "--node",
            "repair-a-1",
            "--outcome",
            "accepted",
        ])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = bin()
        .args(["verdict", "--run", "cli1"])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("unverified"), "{text}");

    let out = bin()
        .args([
            "settle",
            "--run",
            "cli1",
            "--node",
            "verify",
            "--outcome",
            "accepted",
            "--criteria",
            "c1=met",
        ])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = bin()
        .args(["verdict", "--run", "cli1", "--json"])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    let verdict: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(verdict["state"], "verified");
}

#[test]
fn cli_validate_refuses_shared_write_scope() {
    let dir = tempfile::tempdir().unwrap();
    let spec = r#"{
      "goal": "conflict",
      "nodes": [
        {"id":"a","prompt":"a","depends_on":[],"write_scope":["src/**"]},
        {"id":"b","prompt":"b","depends_on":[],"write_scope":["src/lib.rs"]},
        {"id":"verify","prompt":"v","kind":"verify","read_only":true,"depends_on":["a","b"]}
      ]
    }"#;
    let path = dir.path().join("bad.json");
    std::fs::write(&path, spec).unwrap();
    let out = bin()
        .args(["validate", "--spec", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("shared_write_scope"), "{text}");
}

#[test]
fn cli_run_with_fake_executor_verifies_a_two_node_graph() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let spec = r#"{
      "goal": "fake run",
      "criteria": [{"id":"c1","text":"a did its work"}],
      "nodes": [
        {"id":"a","prompt":"a","category":"quick","depends_on":[],"write_scope":["a.txt"]},
        {"id":"b","prompt":"b","category":"quick","depends_on":["a"],"write_scope":["b.txt"]},
        {"id":"verify","prompt":"v","kind":"verify","read_only":true,"depends_on":["a","b"]}
      ]
    }"#;
    let path = dir.path().join("spec.json");
    std::fs::write(&path, spec).unwrap();
    #[cfg(unix)]
    let template = "sh -c 'printf ok > {handoff}; if [ {node} = verify ]; then echo CRITERION c1: met >> {handoff}; fi'".to_string();
    #[cfg(windows)]
    let template = {
        let script = dir.path().join("fake-exec.cmd");
        std::fs::write(
            &script,
            "@echo off\r\n>\"%~2\" echo ok\r\nif \"%~1\"==\"verify\" echo CRITERION c1: met>>\"%~2\"\r\n",
        )
        .unwrap();
        format!("cmd /C \"{}\" {{node}} {{handoff}}", script.display())
    };
    let out = bin()
        .args([
            "run",
            "--spec",
            path.to_str().unwrap(),
            "--run",
            "cli2",
            "--exec",
            template.as_str(),
            "--auto-accept",
            "--json",
        ])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let payload: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(payload["verdict"]["state"], "verified");
    assert_eq!(payload["summary"]["accepted"], 3);
}

fn define_scoped(dir: &std::path::Path, state: &std::path::Path, run: &str) {
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let spec = format!(
        r#"{{
      "goal": "scoped",
      "workspace": {ws:?},
      "nodes": [
        {{"id":"a","prompt":"a","depends_on":[],"write_scope":["src/a/**"]}},
        {{"id":"verify","prompt":"v","kind":"verify","read_only":true,"depends_on":["a"]}}
      ]
    }}"#,
        ws = ws.to_str().unwrap()
    );
    let path = dir.join("scoped.json");
    std::fs::write(&path, spec).unwrap();
    let out = bin()
        .args(["define", "--spec", path.to_str().unwrap(), "--run", run])
        .env("DAG_RUN_STATE_DIR", state)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_settle_verify_workspace_warns_but_still_accepts() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    define_scoped(dir.path(), &state, "vw1");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(ws.join("src/a")).unwrap();
    // ready = dispatch: records the workspace snapshot on node a
    let out = bin()
        .args(["ready", "--run", "vw1", "--json"])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::thread::sleep(std::time::Duration::from_millis(5));
    std::fs::write(ws.join("src/a/ok.rs"), "ok").unwrap();
    std::fs::write(ws.join("outside.txt"), "sneaky").unwrap();
    let out = bin()
        .args([
            "settle",
            "--run",
            "vw1",
            "--node",
            "a",
            "--outcome",
            "accepted",
            "--verify-workspace",
            "--json",
        ])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["outcome"], "accepted");
    assert_eq!(
        v["workspace"]["out_of_scope"],
        serde_json::json!(["outside.txt"])
    );
    assert_eq!(
        v["workspace"]["changed"],
        serde_json::json!(["outside.txt", "src/a/ok.rs"])
    );
    // without the flag the payload has no workspace section
    let out = bin()
        .args([
            "settle",
            "--run",
            "vw1",
            "--node",
            "verify",
            "--outcome",
            "failed",
            "--json",
        ])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v.get("workspace").is_none());
}

#[test]
fn cli_scope_check_exit_codes_allow_deny_and_error() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    define_scoped(dir.path(), &state, "sc1");
    let check = |node: &str, path: &str| {
        bin()
            .args([
                "scope-check",
                "--run",
                "sc1",
                "--node",
                node,
                "--path",
                path,
                "--json",
            ])
            .env("DAG_RUN_STATE_DIR", &state)
            .output()
            .unwrap()
    };
    assert_eq!(check("a", "src/a/x.rs").status.code(), Some(0));
    let denied = check("a", "src/b/x.rs");
    assert_eq!(denied.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_slice(&denied.stdout).unwrap();
    assert_eq!(v["allowed"], false);
    assert_eq!(check("verify", "src/a/x.rs").status.code(), Some(2));
    assert_eq!(check("ghost", "src/a/x.rs").status.code(), Some(1));
    let missing = bin()
        .args(["scope-check", "--run", "nope", "--node", "a", "--path", "x"])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    assert_eq!(
        missing.status.code(),
        Some(1),
        "unknown run must not read as allowed"
    );
}

#[test]
fn cli_carry_forward_then_extend_a_round() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let spec = format!(
        r#"{{
      "goal": "ship export",
      "workspace": {ws:?},
      "criteria": [{{"id":"c1","text":"export works"}}],
      "nodes": [
        {{"id":"a","prompt":"a","depends_on":[],"write_scope":["src/a/**"]}},
        {{"id":"b","prompt":"b","depends_on":["a"],"write_scope":["src/b/**"]}},
        {{"id":"verify","prompt":"v","kind":"verify","read_only":true,"depends_on":["a","b"]}}
      ]
    }}"#,
        ws = ws.to_str().unwrap()
    );
    let spec_path = dir.path().join("spec.json");
    std::fs::write(&spec_path, spec).unwrap();
    let run = |args: &[&str]| {
        let out = bin()
            .args(args)
            .env("DAG_RUN_STATE_DIR", &state)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };
    let sp = spec_path.to_str().unwrap();
    // first run, verified
    let (code, _, err) = run(&[
        "define",
        "--spec",
        sp,
        "--run",
        "r1",
        "--carry-forward",
        "base1",
    ]);
    assert_eq!(code, Some(0), "{err}");
    for id in ["a", "b", "verify"] {
        let h = state.join("r1/handoff").join(format!("{id}.md"));
        std::fs::create_dir_all(h.parent().unwrap()).unwrap();
        std::fs::write(&h, "done").unwrap();
    }
    for id in ["a", "b"] {
        let (code, _, err) = run(&[
            "settle",
            "--run",
            "r1",
            "--node",
            id,
            "--outcome",
            "accepted",
        ]);
        assert_eq!(code, Some(0), "{err}");
    }
    let (code, _, err) = run(&[
        "settle",
        "--run",
        "r1",
        "--node",
        "verify",
        "--outcome",
        "accepted",
        "--criteria",
        "c1=met",
    ]);
    assert_eq!(code, Some(0), "{err}");

    // extend the verified run: a new node and a new criterion; verify is re-opened over it
    let ext_path = dir.path().join("ext.json");
    std::fs::write(
        &ext_path,
        r#"{"criteria":[{"id":"c2","text":"docs updated"}],
            "nodes":[{"id":"c","prompt":"c","depends_on":["a"],"write_scope":["src/c/**"]}]}"#,
    )
    .unwrap();
    let (code, out, err) = run(&[
        "extend",
        "--run",
        "r1",
        "--spec",
        ext_path.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, Some(0), "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["round"], 1);
    assert_eq!(v["added"], serde_json::json!(["c"]));
    assert_eq!(v["verdict"]["state"], "unverified");
    let (_, out, _) = run(&["status", "--run", "r1", "--json"]);
    let status: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["extends"], serde_json::json!([["c"]]));
    let (_, out, _) = run(&["ready", "--run", "r1", "--json"]);
    let ready: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(ready[0]["id"], "c", "{out}");

    let h = state.join("r1/handoff/c.md");
    std::fs::create_dir_all(h.parent().unwrap()).unwrap();
    std::fs::write(&h, "c done").unwrap();
    let (code, _, err) = run(&[
        "settle",
        "--run",
        "r1",
        "--node",
        "c",
        "--outcome",
        "accepted",
    ]);
    assert_eq!(code, Some(0), "{err}");
    let (code, _, err) = run(&[
        "settle",
        "--run",
        "r1",
        "--node",
        "verify",
        "--outcome",
        "accepted",
        "--criteria",
        "c1=met,c2=met",
    ]);
    assert_eq!(code, Some(0), "{err}");
    let (_, out, _) = run(&["verdict", "--run", "r1", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["state"], "verified", "{out}");

    // second run at the same base carries a, b and c; verify runs again
    let (code, out, err) = run(&[
        "define",
        "--spec",
        sp,
        "--run",
        "r2",
        "--carry-forward",
        "base1",
        "--json",
    ]);
    assert_eq!(code, Some(0), "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let carried: Vec<&str> = v["carry_forward"]["carried"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(carried, vec!["a", "b"], "{out}");
    assert_eq!(v["carried"][0]["from_run"], "r1");
    let refused: Vec<&str> = v["carry_forward"]["not_carried"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["reason"].as_str().unwrap())
        .collect();
    assert_eq!(refused, vec!["verify_runs_again"], "{out}");
    let (_, out, _) = run(&["ready", "--run", "r2", "--json"]);
    let ready: serde_json::Value = serde_json::from_str(&out).unwrap();
    let ids: Vec<&str> = ready
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["verify"]);
    let (_, out, _) = run(&["status", "--run", "r2", "--json"]);
    let status: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["carried"][0]["id"], "a");
    assert_eq!(status["carry_base"], "base1");
}

#[test]
fn cli_executor_binds_each_child_to_its_run_and_node() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    define_scoped(dir.path(), &state, "sc2");
    let out = bin()
        .args([
            "run",
            "--run",
            "sc2",
            "--exec",
            "sh -c 'printf %s \"$DAG_RUN_BINDING\" > \"{handoff}\"'",
            "--auto-accept",
        ])
        .env("DAG_RUN_STATE_DIR", &state)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let a = std::fs::read_to_string(state.join("sc2/handoff/a.md")).unwrap();
    assert!(a.starts_with("sc2/a"), "{a}");
}
