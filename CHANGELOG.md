# Changelog

## Unreleased

- Rattle core (`rattle/`): pure spec-validation decisions (`normalize_scope`, `scopes_overlap`, `layer_of`, `layers`, `validate`) in Rattle's Rust dialect, built `--unproved`; a Rust twin that calls `dag_run::spec` directly, 41 golden vectors and a 5194-case differential sweep (`rattle/check.sh`).
- `define --carry-forward BASE`: carry accepted, unchanged nodes (same id, prompt, write_scope, depends_on, role, kind, handoff present) from an earlier run of the same goal, workspace and base; carried nodes are `carried`, never handed out, never settled in the new run; verify always runs again; a node whose parent runs again runs again too; JSON `carry_forward` report with `carried` and `not_carried` reasons; `carry_base` kept either way.
- `extend --run R --spec FILE [--found-by NODE]`: add a round of work nodes to a run whose every node is satisfied (max 2 rounds, `extend_limit_reached`); whole-graph re-check (edges, cycle, same-layer write scope); new criteria ids only; the verify node gains edges to the new nodes and is re-opened (`unverified` until it accepts); new nodes get `origin: extend:<round>`.
- Record `schema` 2 (adds `carry_base`, `carried_from`, `extends`); schema 1 records still load.
- Settle-time workspace diff: `ready`/`run` record a workspace mtime snapshot per dispatched node; `settle --verify-workspace` warns about changed paths outside the node's `write_scope` (warning only; JSON `workspace` object; 20,000-file cap marked truncated; `.git`/`target`/`node_modules`/`.venv`/`__pycache__` skipped).
- Runtime write-scope guard: `dag-run scope-check --run R --node N --path P` (exit 0 allow, 2 deny, 1 error), `DAG_RUN_BINDING=<run>/<node>` set on executor children, and a plugin `pre_tool_call` hook that blocks `write_file`/`patch` outside the bound node's `write_scope` (fail closed; `DAG_RUN_GUARD=0` off). 10 plugin abuse tests.

## 0.1.0 — 2026-12-19

- First release: DAG runs for Lobotomy Labs: plan a goal as small nodes, parallel ready nodes, write-scope isolation, repair nodes and a separate verify node.
- Rust crate + CLI `dag-run`, Lobotomy Labs plugin `dag-run` (plugin.yaml + __init__.py), skill `dag-run`, install.sh, stack-part.json.
