# Changelog

## Unreleased

- Runtime write-scope guard: `dag-run scope-check --run R --node N --path P` (exit 0 allow, 2 deny, 1 error), `DAG_RUN_BINDING=<run>/<node>` set on executor children, and a plugin `pre_tool_call` hook that blocks `write_file`/`patch` outside the bound node's `write_scope` (fail closed; `DAG_RUN_GUARD=0` off). 10 plugin abuse tests.

## 0.1.0 — 2026-12-19

- First release: DAG runs for Hermes: plan a goal as small nodes, parallel ready nodes, write-scope isolation, repair nodes and a separate verify node.
- Rust crate + CLI `dag-run`, Hermes plugin `dag-run` (plugin.yaml + __init__.py), skill `dag-run`, install.sh, stack-part.json.
