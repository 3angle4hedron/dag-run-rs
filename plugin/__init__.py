"""dag-run Hermes plugin: a goal as a graph of small nodes.

Surfaces:

* tool ``dag_run`` (action: validate|define|status|ready|settle|report|repair|verdict|run)
* slash command ``/dag-run <action> ...``
* CLI subcommand ``hermes dag-run ...`` (passthrough to the Rust binary)

Thin glue: the Rust binary ``dag-run`` keeps the run record, validates edges
and write scopes, derives the ready set and the verdict, and (for ``run``)
executes ready nodes in parallel. The parent agent settles nodes after reading
their handoff files; nothing here accepts a node on its own unless the caller
passes auto_accept with an executor.
"""

from __future__ import annotations

import argparse
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

USAGE = (
    "Usage: /dag-run [validate --spec FILE | define --spec FILE [--run ID] | status [--run ID] | "
    "ready [--run ID] | settle --run R --node N --outcome accepted|failed|blocked [--note T] "
    "[--criteria c1=met,c2=unmet] | report --run R --node N [--note T] | repair --run R --node N "
    "[--strategy T] | verdict [--run R] | runs | run --spec FILE|--run ID --auto-accept]\n"
    "The JSON spec: {goal, criteria:[{id,text}], max_repair_cycles, nodes:[{id, prompt, category, role, "
    "depends_on, write_scope, read_only, kind}]}"
)

INSTALL_HOWTO = (
    "dag-run binary not found. Install it:\n"
    "  curl -fsSL https://raw.githubusercontent.com/Hermes-cli-rs/dag-run-rs/main/install.sh | sh\n"
    "or build from a clone: cargo build --release --locked && cp target/release/dag-run ~/.local/bin/"
)


def find_binary() -> str | None:
    explicit = os.environ.get("DAG_RUN_BIN")
    if explicit and Path(explicit).is_file():
        return explicit
    local = Path.home() / ".local" / "bin" / "dag-run"
    if local.is_file():
        return str(local)
    return shutil.which("dag-run")


def run_binary(tokens: list[str], timeout: int = 3600) -> tuple[int, str]:
    binary = find_binary()
    if not binary:
        return 127, INSTALL_HOWTO
    try:
        proc = subprocess.run(
            [binary, *tokens], capture_output=True, text=True, timeout=timeout, check=False
        )
    except subprocess.TimeoutExpired:
        return 124, "dag-run: timed out"
    out = proc.stdout or ""
    err = proc.stderr or ""
    return proc.returncode, (out + ("\n" + err if err.strip() else "")).strip()


def _criteria_arg(value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, str):
        return value
    if isinstance(value, dict):
        return ",".join(f"{k}={v}" for k, v in value.items())
    if isinstance(value, list):
        parts = []
        for item in value:
            if isinstance(item, dict) and "id" in item:
                parts.append(f"{item['id']}={item.get('status', 'not_checked')}")
        return ",".join(parts)
    return str(value)


def dag_run_tool(args: Any, **kwargs: Any) -> str:
    """Tool handler: `dag_run` with an ``action``. Returns text (or JSON for run/status)."""
    if not isinstance(args, dict):
        args = dict(kwargs or {})
    action = str(args.get("action") or "").strip()
    if not action:
        return "dag_run: action required. " + USAGE
    tokens = [action]
    tmp_path: str | None = None
    try:
        if action in ("validate", "define"):
            spec = args.get("spec")
            if isinstance(spec, dict):
                fd, tmp_path = tempfile.mkstemp(prefix="dag-spec-", suffix=".json")
                with os.fdopen(fd, "w", encoding="utf-8") as handle:
                    json.dump(spec, handle)
                tokens += ["--spec", tmp_path]
            elif isinstance(spec, str) and spec.strip().startswith("{"):
                fd, tmp_path = tempfile.mkstemp(prefix="dag-spec-", suffix=".json")
                with os.fdopen(fd, "w", encoding="utf-8") as handle:
                    handle.write(spec)
                tokens += ["--spec", tmp_path]
            elif isinstance(spec, str) and spec:
                tokens += ["--spec", spec]
            else:
                return "dag_run: `spec` (object or path) is required for " + action
        run_id = args.get("run")
        if run_id:
            tokens += ["--run", str(run_id)]
        if action in ("settle", "report", "repair"):
            node = args.get("node")
            if not node:
                return f"dag_run: `node` is required for {action}"
            tokens += ["--node", str(node)]
        if action == "settle":
            outcome = args.get("outcome")
            if not outcome:
                return "dag_run: `outcome` is required for settle (accepted|failed|blocked)"
            tokens += ["--outcome", str(outcome)]
        if args.get("note"):
            tokens += ["--note", str(args["note"])]
        if action == "settle" and args.get("criteria") is not None:
            tokens += ["--criteria", _criteria_arg(args.get("criteria"))]
        if action == "repair":
            if args.get("strategy"):
                tokens += ["--strategy", str(args["strategy"])]
            if args.get("prompt"):
                tokens += ["--prompt", str(args["prompt"])]
        if action == "run":
            if args.get("max_parallel"):
                tokens += ["--max-parallel", str(args["max_parallel"])]
            if args.get("exec"):
                tokens += ["--exec", str(args["exec"])]
            if args.get("auto_accept"):
                tokens += ["--auto-accept"]
        if action in ("status", "ready", "verdict", "run") or args.get("json"):
            tokens.append("--json")
        timeout = 3600 if action == "run" else 120
        code, text = run_binary(tokens, timeout=timeout)
        if code == 127:
            return text
        return text
    finally:
        if tmp_path:
            try:
                os.unlink(tmp_path)
            except OSError:
                pass


def _slash(raw_args: str = "") -> str:
    try:
        tokens = shlex.split((raw_args or "").strip())
    except ValueError as exc:
        return f"dag-run: {exc}\n{USAGE}"
    if not tokens or tokens[0] in ("help", "-h", "--help"):
        return USAGE
    if tokens[0] in ("validate", "define", "status", "ready", "settle", "report", "repair", "verdict", "runs", "run"):
        _code, text = run_binary(tokens)
        return text
    return f"dag-run: unknown action {tokens[0]}\n{USAGE}"


def _cli_setup(parser: Any) -> None:
    parser.add_argument("rest", nargs=argparse.REMAINDER, help="validate|define|status|ready|settle|report|repair|verdict|runs|run ...")


def _cli_run(args: Any) -> None:
    tokens = [str(t) for t in (getattr(args, "rest", None) or [])]
    if not tokens:
        print(USAGE)
        raise SystemExit(2)
    code, text = run_binary(tokens)
    print(text)
    raise SystemExit(code)


SCHEMA = {
    "name": "dag_run",
    "description": (
        "Run a multi-part goal as a DAG of small nodes. Actions: validate(spec) checks edges, "
        "cycles, the single terminal verify node and same-layer write-scope conflicts; "
        "define(spec, run?) creates the run; ready(run) lists nodes whose dependencies are "
        "satisfied with their lane and handoff path; report(run, node, note) records a child's "
        "return; settle(run, node, outcome=accepted|failed|blocked, note?, criteria?) records the "
        "parent's judgement after reading the node's handoff; repair(run, node, strategy?) adds a "
        "repair node for a failed node (capped); verdict(run) returns verified/needs_repair/"
        "blocked/unverified; run(spec|run, max_parallel?, exec?, auto_accept?) executes ready "
        "nodes in parallel. Report a goal met only when verdict is verified."
    ),
    "parameters": {
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["validate", "define", "status", "ready", "settle", "report", "repair", "verdict", "run"],
            },
            "spec": {"type": "object", "description": "Spec object (or path): {goal, criteria:[{id,text}], max_repair_cycles, nodes:[...]}; each node: {id, prompt, category, role, depends_on, write_scope, read_only, kind: work|verify}"},
            "run": {"type": "string", "description": "Run id"},
            "node": {"type": "string", "description": "Node id"},
            "outcome": {"type": "string", "enum": ["accepted", "failed", "blocked"]},
            "note": {"type": "string"},
            "criteria": {"type": "string", "description": "Verify-node criteria statuses: c1=met,c2=unmet"},
            "strategy": {"type": "string", "description": "Repair strategy (what changes in this cycle)"},
            "max_parallel": {"type": "integer"},
            "exec": {"type": "string", "description": "Executor argv template with {prompt} {model} {provider} {effort} {handoff} {node} {goal}"},
            "auto_accept": {"type": "boolean", "description": "Accept exit-0 nodes automatically (verify criteria parsed from CRITERION lines in the handoff)"},
        },
        "required": ["action"],
        "additionalProperties": False,
    },
}


def register(ctx: Any) -> None:
    ctx.register_command(
        "dag-run",
        _slash,
        description="DAG runs: define a node graph, settle nodes, repair failures, verify the goal",
        args_hint="[validate|define|status|ready|settle|report|repair|verdict|run ...]",
    )
    ctx.register_cli_command(
        "dag-run",
        "DAG runs: goal -> graph of nodes, parallel ready nodes, repair, verify",
        _cli_setup,
        _cli_run,
    )
    try:
        ctx.register_tool("dag_run", "dag_run", SCHEMA, dag_run_tool, description=SCHEMA["description"])
    except Exception:
        pass
