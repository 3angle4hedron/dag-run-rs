# dag-run-rs

DAG runs for Hermes Agent. A goal becomes a graph of small nodes. Ready nodes
run in parallel; two nodes that can run at the same time never share a write
scope; a failed node is repaired before anything reports done; a separate
`verify` node checks the goal and its criteria.

Rust crate + binary `dag-run`, a Hermes plugin (`plugin/`), a skill
(`skills/dag-run/SKILL.md`) and an installer.

## Install

```sh
./install.sh
hermes plugins enable dag-run
```

## Spec

```json
{
  "goal": "ship the two-file change",
  "criteria": [{"id": "c1", "text": "tests pass"}],
  "max_repair_cycles": 2,
  "nodes": [
    {"id": "a", "prompt": "write a", "category": "deep", "depends_on": [],
     "write_scope": ["src/a/**"]},
    {"id": "b", "prompt": "write b", "category": "quick", "depends_on": [],
     "write_scope": ["src/b/**"]},
    {"id": "verify", "prompt": "run the tests and check c1", "kind": "verify",
     "role": "verify", "read_only": true, "depends_on": ["a", "b"]}
  ]
}
```

## Use

```sh
dag-run validate --spec spec.json
dag-run define --spec spec.json
dag-run ready --run <id> --json        # ready nodes, lane, handoff path
dag-run report --run <id> --node a --note "returned"
dag-run settle --run <id> --node a --outcome accepted
dag-run repair --run <id> --node a --strategy "change approach"
dag-run settle --run <id> --node verify --outcome accepted --criteria c1=met
dag-run verdict --run <id>
dag-run run --spec spec.json --auto-accept --max-parallel 4
```

In Hermes: the `dag_run` tool (actions `validate|define|status|ready|settle|
report|repair|verdict|run`), slash `/dag-run`, CLI `hermes dag-run ...`.

## What validation refuses

`duplicate_id`, `unknown_dependency`, `self_dependency`, `cycle`,
`no_verify_node`, `multiple_verify_nodes`, `verify_not_terminal` (the verify
node must depend on every other node), `read_only_with_scope`, and
`shared_write_scope` — two nodes in the same layer (they can start at once)
whose write scopes overlap. A directory entry covers everything under it; a
glob is reduced to its prefix before the first `*`, `?` or `[`.

## State and verdict

One JSON record per run at `~/.hermes/state/dag/<run>/run.json` (override
`DAG_RUN_STATE_DIR`), with handoffs under `handoff/<node>.md` and a lock file.
State is derived on every read:

- a node is satisfied when `accepted`, or when it failed and one repair group
  under it (same `repair_cycle`) is entirely accepted;
- `ready` lists pending nodes whose dependencies are satisfied;
- `verdict` is `verified` only when every node is satisfied and the verify node
  was accepted with every criterion `met`; otherwise `needs_repair`, `blocked`
  (repair cap exhausted) or `unverified`.

Critical-path layers order work; layers never gate it: a node starts as soon as
its own dependencies are satisfied.

## Executor

`dag-run run` (or `dag_run` action `run`) executes ready nodes in batches with
a fixed-argv template — no shell is spawned. Placeholders: `{prompt} {model}
{provider} {effort} {handoff} {node} {goal}`. Default template:
`hermes -z {prompt} -m <lane model> --provider <p> --reasoning <effort>`, where
the lane comes from `lane-router` when installed. Exit 0 marks a node
`reported` (or `accepted` with `--auto-accept`), non-zero marks it `failed`
with the stderr tail as its note; a verify node's criteria come from
`CRITERION <id>: <status>` lines in its handoff.

## Test

```sh
cargo test --locked
```

## Clean room

Written from the documented behaviour of a DAG node runner (nodes, edges,
layers, write scopes, repair, verify). No code, strings, prompts or assets were
copied from another project.

<!-- STACK:AUTO:START stack -->
<!-- STACK:AUTO:END stack -->
