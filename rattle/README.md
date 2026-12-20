# rattle — dag-run pure spec-validation core

Rattle slice of dag-run-rs (`~/projects/dag-run-rs`). Pure decisions only: no
I/O, no clock, no environment, no network. The Rust shell (`src/`) still owns
the record, the filesystem and the subprocesses.

- `core/src/dag_policy.rt` — the Rattle module: `normalize_scope` (scope entry
  -> prefix + glob), `scopes_overlap` (first overlapping entry pair),
  `layer_of` / `layers` (longest-path layers, stuck nodes on a cycle) and
  `validate` (every problem a spec has: `no_nodes`, `empty_id`,
  `duplicate_id`, `self_dependency`, `unknown_dependency`,
  `read_only_with_scope`, `unknown_kind`, `no_verify_node`,
  `multiple_verify_nodes`, `verify_not_terminal`, `cycle`,
  `shared_write_scope`; plus layers and order).
- `core/src/main.rt` — CLI: `normalize RAW`, `overlap ENTRY_A ENTRY_B`,
  `layers NODE...`, `validate NODE...`, `selftest`.
- `twin/` — pure-Rust twin (`dag-policy-twin`) that calls `dag_run::spec`
  itself (path dependency on the repo), same CLI, same output and exit codes.
  Differential oracle, not a copy.
- `vectors/dag-v1.tsv` — golden vectors (args, exit code, expected stdout).
- `build.sh` — `rattle build --unproved` -> `build/dag-policy` (static x86-64 Linux).
- `check.sh` — builds both binaries, runs each selftest, checks every golden
  vector against both, then diffs Rattle vs twin across the normalize/overlap
  sweep and the validate/layers template sweeps.

## Build and test

    ./build.sh
    ./check.sh

`build.sh` defaults `RATTLE_HOME` to
`~/.local/share/rattle-toolchain/rattle-main/rattle` (override with `RATTLE_HOME=...`).

Last measured run (2026-12-20):

    selftest: vectors: 11 passed, 0 failed, 11 total (rattle and twin identical)
    golden vectors: 84 pass, 0 fail
    differential sweep: 5194 pass, 0 fail, 5194 total
    PASS: rattle binary and Rust twin agree

`build/dag-policy`: static-pie x86-64 Linux ELF.

## The wire

A `NODE` token is `id|kind|read_only|dep1,dep2|scope1;scope2` (`1` = read_only;
an empty deps or scope field is an empty list, otherwise the field is split on
`,` or `;` and every piece is kept). `validate` exits 0 when the spec is ok and
2 when it has problems; bad usage exits 2; `selftest` exits 1 on a failed check.

`normalize RAW` prints `glob=<0|1> prefix=<prefix>`.

`overlap A B` prints `yes` or `no`.

`layers NODE...` prints `layers=<layer ids csv>|<...>` and `order=<ids csv>`, or
`cycle=<stuck ids csv>` when the graph has a cycle.

`validate NODE...` prints:

    ok=<0|1> problems=<n>
    problem <code> nodes=<csv> msg=<message>     (one per problem, in order)
    layers=<layer ids csv>|<...>
    order=<ids csv>

Problem order and messages match `src/spec.rs::validate` exactly; the twin
calls that function, so a change there without the Rattle core fails `check.sh`.

## Status and limits

- Built `--unproved`: the Rattle build checks no proof and carries no theorem.
  Add contracts/proofs only once a proved build path exists here.
- Rattle emits static x86-64 Linux only. Other targets use the Rust twin until a
  proved path and other targets exist.
- The Rust twin is the differential oracle; keep it in step until the slice is proved.
- Licence: MIT OR Apache-2.0 (see `../LICENSE-MIT`, `../LICENSE-APACHE`).
