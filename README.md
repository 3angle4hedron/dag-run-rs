# dag-run-rs

DAG runs for Lobotomy Labs Agent. A goal becomes a graph of small nodes. Ready nodes
run in parallel; two nodes that can run at the same time never share a write
scope; a failed node is repaired before anything reports done; a separate
`verify` node checks the goal and its criteria.

Rust crate + binary `dag-run`, a Lobotomy Labs plugin (`plugin/`), a skill
(`skills/dag-run/SKILL.md`) and an installer.

## Install

```sh
./install.sh
lobotomy plugins enable dag-run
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

In Lobotomy Labs: the `dag_run` tool (actions `validate|define|status|ready|settle|
report|repair|extend|verdict|run`), slash `/dag-run`, CLI `lobotomy dag-run ...`.

## Carry forward and extend

`define --carry-forward BASE` (BASE: a commit sha or tag, up to 64 chars, no
spaces) carries accepted nodes forward from an earlier run of the same goal,
workspace and base, so a re-run only does the work that changed. A node is
carried (`status: carried`, never handed out, never settleable in this run)
only when the earlier run has the same node id with the same prompt,
write_scope, depends_on, role and kind, that node is accepted, and its handoff
file still exists. The verify node is never carried: it runs over the carried
work. A node whose parent runs again runs again too. The record keeps
`carry_base` either way, so a later run can carry from it.

```sh
dag-run define --spec spec.json --run feat2 --carry-forward a5649293b [--json]
```

`extend --run R --spec FILE` adds one round of nodes (kind `work`) to a run
whose every node is satisfied, when the goal check found work missing. The
new nodes may depend on satisfied nodes and on each other; the whole graph is
re-checked (unknown/self edges, cycle, same-layer shared write scope). The
verify node gains an edge to the new nodes and is re-opened, so the run is
`unverified` until verify accepts over the new work. `criteria` in the
extension adds new criterion ids only. At most 2 extend rounds per run
(`extend_limit_reached`). New nodes get `origin: extend:<round>`.

```sh
dag-run extend --run R --spec extension.json [--found-by NODE] [--json]
```

`extension.json`: `{"nodes": [...], "criteria": [{"id","text"}]}` (criteria
optional). Record `schema` is 2 (adds `carry_base`, `carried_from`,
`extends`); a schema 1 record still loads.

## What validation refuses

`duplicate_id`, `unknown_dependency`, `self_dependency`, `cycle`,
`no_verify_node`, `multiple_verify_nodes`, `verify_not_terminal` (the verify
node must depend on every other node), `read_only_with_scope`, and
`shared_write_scope` — two nodes in the same layer (they can start at once)
whose write scopes overlap. A directory entry covers everything under it; a
glob is reduced to its prefix before the first `*`, `?` or `[`.

## State and verdict

One JSON record per run at `~/.lobotomy/state/dag/<run>/run.json` (override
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
`lobotomy -z {prompt} -m <lane model> --provider <p> --reasoning <effort>`, where
the lane comes from `lane-router` when installed. Exit 0 marks a node
`reported` (or `accepted` with `--auto-accept`), non-zero marks it `failed`
with the stderr tail as its note; a verify node's criteria come from
`CRITERION <id>: <status>` lines in its handoff.

## Runtime write-scope guard

Validation refuses overlapping scopes at define time; `dag-run scope-check`
enforces them at write time. The executor sets `DAG_RUN_BINDING=<run>/<node>`
on every child it starts, and the plugin's `pre_tool_call` hook asks
`scope-check` before each `write_file` / `patch`:

```sh
dag-run scope-check --run R --node N --path P [--json]   # exit 0 allow, 2 deny, 1 error
```

Inside the run workspace a node may write only paths covered by its
`write_scope` (globs: `*` and `?` stay inside one directory, `**` crosses
directories; a bare directory entry covers its tree; symlinks are resolved
first). A `read_only` node, or one with no scope, may write only its own
handoff file; any other file under the run state directory is refused. Paths
outside the workspace are not guarded. The hook fails closed: exit 1 (unknown
run/node), a missing binary or a missing `path` argument blocks the write with
the reason. `DAG_RUN_GUARD=0` turns the hook off.

## Settle-time workspace diff

`ready` (and `run` before each batch) stores a workspace mtime snapshot on each
node it dispatches: relative path -> mtime, skipping `.git`, `target`,
`node_modules`, `.venv` and `__pycache__`, capped at 20,000 files (marked
`truncated`). `settle --verify-workspace` compares the workspace now with that
snapshot and warns about changed paths outside the node's `write_scope`:

```sh
dag-run settle --run R --node a --outcome accepted --verify-workspace [--json]
```

It is warning only: the node is still settled, and the JSON payload gains a
`workspace` object (`changed`, `out_of_scope`, `truncated`). A node with no
snapshot (never dispatched through `ready`/`run`) is an error. Parallel nodes
in the same layer see each other's in-scope edits, so treat a warning as a
pointer to read the handoff, not proof of who wrote the file.

## Test

```sh
cargo test --locked
python3 -m unittest tests/test_plugin_scope_guard.py
./rattle/check.sh
```

`rattle/` holds the Rattle core for the pure validation decisions
(`normalize_scope`, `scopes_overlap`, `layer_of`, `validate`), a Rust twin that
calls `dag_run::spec` directly, golden vectors and the differential sweep. See
`rattle/README.md`.

## Clean room

Written from the documented behaviour of a DAG node runner (nodes, edges,
layers, write scopes, repair, verify). No code, strings, prompts or assets were
copied from another project.

<!-- STACK:AUTO:START stack -->
<!-- generated by lobotomy-stack stack-sync; edit stack.json / POSITIONING.md / HOW-IT-WORKS.md there, then run: stack-sync apply -->
### Why this stack is better

Everything is Rust: one binary per job, egui for GUIs, no Python/Node runtimes in the stack logic and shell only glues Rust binaries. Every part stays its own repo and visible folder under one stack repo, bound by a machine-readable manifest; `stack-sync` keeps the paradigm, parts and system map live across all parts. Local models abstain until trained and verified, contracts use fixed argv and token-gated HTTP, and every claim is measured and fact-checked against code or real output — no fake consensus, no invented numbers.

#### The live stack

| Part | Role |
|---|---|
|| [lobotomy-powerkit](https://github.com/Lobotomy-Labs/lobotomy-powerkit) | setup and control plane |
|| [littlebit-lobotomy-rs](https://github.com/Lobotomy-Labs/littlebit-lobotomy-rs) | local skill runtime and tiny models |
|| [lobby-multiplayer-rs](https://github.com/Lobotomy-Labs/lobby-multiplayer-rs) | multi-agent build board and group council |
|| [free-council-rs](https://github.com/Lobotomy-Labs/free-council-rs) | free LLM tracker, key page and councils |
|| [lobby-hub-rs](https://github.com/Lobotomy-Labs/lobby-hub-rs) | group-question HTTP hub |
|| [lobotomy-tui-rs](https://github.com/Lobotomy-Labs/lobotomy-tui-rs) | terminal front-end |
| [researcher-loop-rs](https://github.com/Lobotomy-Labs/researcher-loop-rs) | free research worker feeding LittleBit |
| [audit-agent-rs](https://github.com/Lobotomy-Labs/audit-agent-rs) | repo and stack audit CLI |
| [powerkit-android](https://github.com/Lobotomy-Labs/powerkit-android) | one-click hub and Android app |
| [bot-avatars-rs](https://github.com/Lobotomy-Labs/bot-avatars-rs) | procedural + realistic-anime avatar generator |
| [platform-dev-rs](https://github.com/Lobotomy-Labs/platform-dev-rs) | multi-platform dev, emulation and phone CLI + skills + plugin |
| [config-ref-rs](https://github.com/Lobotomy-Labs/config-ref-rs) | agent CLI (Claude Code) config interop and inspector |
| [license-guard-rs](https://github.com/Lobotomy-Labs/license-guard-rs) | licence policy check and licence-writing CLI + skill |
| [host-exec-rs](https://github.com/Lobotomy-Labs/host-exec-rs) | token-gated loopback host-command bridge |
| [agent-cli-rs](https://github.com/Lobotomy-Labs/agent-cli-rs) | clean-room agentic coding CLI |
| [imgrid-rs](https://github.com/Lobotomy-Labs/imgrid-rs) | image-grid cut/pack and text-to-PNG token savings CLI + skill |
| triad-forge-rs | self-authorized security testing (web DAST, SAST sinks, LLM probes, AI-defense adversary) + SARIF and fix queue |
| secure-tree-rs | repo inventory, git-bundle backup, restore proof, encrypted single-repo snapshot and GitHub hardening CLI + skill |
| ciphersphere-rs | encrypted messaging core: identities, sealed envelopes, encrypted group state, local blind relay |
| ballast-rs | investor toolkit: measured strategies, portfolio sizing and drift, bootstrap projections, risk quiz, live quotes |
| jarvis-vr-rs | voice assistant core, VR client protocol hub and installable WebXR app for Lobotomy Labs |
| demiurge-rs | Demiurge studio core (Rust): requests, kinds, measured gate, pricing, catalogue, storefront serve/export, egui floor window |
| announce-rs | release announcer for X and LinkedIn |
| oldpy-rs | parity smoke test |
| lobotomy-port-rs | port a machine's prior AI setup into Lobotomy Labs — scan, plan, safe apply, Rust rebuild plans |
| [artbridge-rs](https://github.com/Lobotomy-Labs/artbridge-rs) | bridge and control client for 19 installed design apps |
| [token-spend-rs](https://github.com/Lobotomy-Labs/token-spend-rs) | token cost and spend analysis |
| [errfix-rs](https://github.com/Lobotomy-Labs/errfix-rs) | report errors and fix them |
| [community-build-rs](https://github.com/Lobotomy-Labs/community-build-rs) | community release loop: issues and build requests -> master brain plan -> PR -> release |
| [lane-router-rs](https://github.com/Lobotomy-Labs/lane-router-rs) | lane router: work category -> model chain, reasoning effort, fallback and picker |
| [dag-run-rs](https://github.com/Lobotomy-Labs/dag-run-rs) | DAG node runs: goal -> graph of nodes, parallel ready nodes, write-scope isolation, repair and verify |
| [skill-router-rs](https://github.com/Lobotomy-Labs/skill-router-rs) | skill router: index the shared skill library and route a task to the expert skills that fit |
|| [lobotomy-parity-rs](https://github.com/Lobotomy-Labs/lobotomy-parity-rs) | parity agent group: capability snapshot, parity matrix across every Lobotomy Labs version, per-version builder agents, check/build/release, timer |
|| [lobotomy-backup-rs](https://github.com/Lobotomy-Labs/lobotomy-backup-rs) | profile backup, verify and restore |
| [skill-review-rs](https://github.com/Lobotomy-Labs/skill-review-rs) | skill revision review, approve, rollback, protect |
| [gateway-trust-rs](https://github.com/Lobotomy-Labs/gateway-trust-rs) | gateway TLS pinning and credential hygiene audit |
| [context-meter-rs](https://github.com/Lobotomy-Labs/context-meter-rs) | chat context usage estimate and compaction planner |

- **How it works together:** [HOW-IT-WORKS.md](https://github.com/Lobotomy-Labs/lobotomy-stack/blob/main/HOW-IT-WORKS.md)
- **Stack manifest:** [stack.json](https://github.com/Lobotomy-Labs/lobotomy-stack/blob/main/stack.json) · stack version `0.5.0` · this part `dag-run-rs` (commit record lives in stack.json, not here: a part README citing its own commit hash can never be committed in sync)
- **Self-description:** `stack-part.json` · **Canonical excerpt:** [POSITIONING.md](https://github.com/Lobotomy-Labs/lobotomy-stack/blob/main/POSITIONING.md)
<!-- STACK:AUTO:END stack -->

## Rattle core

The pure decisions live in a Rattle core (`rattle/core/src/dag_policy.rt`, `rattle/core/src/main.rt`, Rust dialect, `--unproved`) with a Rust twin,
golden vectors and a differential sweep; `rattle/check.sh` builds the core and runs the vectors and
the sweep against the twin. See [rattle/README.md](rattle/README.md).

```sh
bash rattle/build.sh
bash rattle/check.sh
```
