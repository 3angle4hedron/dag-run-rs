---
name: dag-run
description: Run a multi-part goal as a DAG of small nodes — validate edges and write scopes, run ready nodes in parallel, repair failed nodes, verify with a separate node.
version: 0.1.0
license: MIT OR Apache-2.0
metadata:
  hermes:
    tags: [dag, parallel, orchestration, write-scope, verify, repair]
---

# DAG Run

Use for a goal with several parts that can run side by side or in an order
(feature across modules, migration, broad cleanup, research then build then
verify). Tool: `dag_run` (or `dag-run` on the CLI, `/dag-run` in chat).

The parent agent plans the graph and settles nodes after reading their handoff
files. The tool keeps the record, validates, derives readiness and verdict,
and can execute ready nodes in parallel.

## Spec

```json
{
  "goal": "one line",
  "criteria": [{"id": "c1", "text": "a separately checkable outcome"}],
  "max_repair_cycles": 2,
  "nodes": [
    {"id": "a", "prompt": "self-contained brief", "category": "deep", "role": "implementation",
     "depends_on": [], "write_scope": ["src/a/**"]},
    {"id": "verify", "prompt": "check the goal", "kind": "verify", "role": "verify",
     "read_only": true, "depends_on": ["a"]}
  ]
}
```

Node fields: `id`, `prompt`, `category` (lane), `role` (lane), `depends_on`,
`write_scope` (paths or globs), `read_only`, `kind` (`work` default, `verify`).

## Validation (`action=validate`, exit 2 on a problem)

- `duplicate_id`, `empty_id`, `unknown_dependency`, `self_dependency`, `cycle`.
- `no_verify_node`, `multiple_verify_nodes`, `verify_not_terminal` (the verify
  node must depend on every other node, so it runs last).
- `read_only_with_scope`: a read-only node may not declare a write scope.
- `shared_write_scope`: two nodes in the same layer (they can start at once)
  have overlapping write scopes. Add an edge or give one owner. A directory or
  prefix entry covers everything under it; a glob is reduced to its prefix.

## Run loop

1. `define` the spec (one run per goal; `--run` names it).
2. `ready` → nodes whose dependencies are satisfied, each with its lane
   (`lane-router`, when installed) and its handoff file path.
3. Dispatch each ready node as a child (e.g. `delegate_task`), telling it to
   write its report to the handoff path and stay inside its `write_scope`.
4. `report` when a child returns; `settle --outcome accepted|failed|blocked`
   only after reading the handoff. A report is a claim, not acceptance.
5. A failed or blocked node blocks its dependents and nothing else:
   `repair --node N --strategy "what changes"` adds a repair node with the
   root's deps and write scope. When the repair group is accepted the root
   counts as satisfied. Cycles are capped (`max_repair_cycles`, default 2).
6. `verdict`: `verified` only when every node is satisfied and the verify node
   is `accepted` with every criterion `met`. Otherwise `needs_repair`,
   `blocked` (repair cap exhausted) or `unverified`.

`settle` on the verify node takes criteria: `c1=met,c2=unmet` (or `blocked`,
`not_checked`). A criterion with no status is `not_checked` and is not met.

`ready` and `run` snapshot the workspace (mtime per file) on each node they
dispatch. Add `--verify-workspace` to `settle` to print a warning naming files
changed since dispatch that fall outside the node's `write_scope`; warning
only, the settle still lands. Treat it as a pointer to read the handoff.

`define --carry-forward BASE` re-runs a goal at the same base: nodes whose
id, prompt, write_scope, depends_on and role are unchanged, were accepted in
an earlier run of the same goal and workspace at that base, and whose handoff
still exists are recorded `carried` and never handed out; the verify node runs
again over them, and a node whose parent runs again runs again too. Read the
`carry_forward` report (`carried`, `not_carried` with reasons).

`extend --run R --spec FILE` adds one round of work nodes to a verified run
when the goal check found work missing (max 2 rounds). New nodes may depend on
satisfied nodes and on each other; the verify node is re-opened over them, so
the run is `unverified` until it accepts again. Add new criterion ids in the
same file (`criteria`) only.

`run --auto-accept` executes ready nodes in a batch (default `--max-parallel 4`)
with a fixed-argv executor — default `hermes -z {prompt} -m <lane model>
--provider <p> --reasoning <e>` — writes stdout/stderr to the handoff, accepts
exit 0, fails a non-zero exit with the stderr tail, and reads a verify node's
criteria from `CRITERION <id>: <status>` lines in its handoff.

## Rules

- Report the goal met only when `verdict` says `verified`.
- Two nodes that can run at the same time never share a write scope. A child
  bound by `DAG_RUN_BINDING` (set by `run --exec`) has `write_file`/`patch`
  outside its `write_scope` blocked by the pre_tool_call hook; check by hand
  with `dag-run scope-check --run R --node N --path P`.
- Write each node prompt self-contained: TASK, DELIVERABLE, SCOPE, VERIFY, STOP
  WHEN. `depends_on` orders; data moves through handoff files.
- End every run with one `kind=verify` node that depends on every producer and
  runs the real check.
