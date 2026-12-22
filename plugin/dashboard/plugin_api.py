"""Dashboard backend for the dag-run plugin.

GET /api/plugins/dag-run/status
    -> plugin version, whether the `dag-run` binary is found (DAG_RUN_BIN,
       ~/.local/bin or PATH, including .exe/.cmd/.bat), its `--version` output,
       the run state directory and the most recent run records with the
       derived verdict from `dag-run verdict --run ID --json`.

Read-only: never writes run state. The binary is spawned with a fixed argv,
no shell and a short timeout; a missing binary is reported as found=false, not
as an error, so the card can show install steps.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path
from typing import Any

from fastapi import APIRouter
from fastapi.responses import JSONResponse

router = APIRouter()

_BIN_NAMES = ("dag-run.exe", "dag-run", "dag-run.cmd", "dag-run.bat")
_TIMEOUT_S = 5
_RUNS_LIMIT = 10
_INSTALL_HINT = (
    "dag-run binary not found. Run install.sh, or build from a clone: "
    "cargo build --release --locked && cp target/release/dag-run ~/.local/bin/"
)
_USAGE = (
    "dag-run validate --spec spec.json",
    "dag-run define --spec spec.json",
    "dag-run run --spec spec.json --auto-accept",
)


def _plugin_dir() -> Path:
    return Path(__file__).resolve().parent.parent


def _plugin_version() -> str:
    """`version:` from plugin.yaml beside the dashboard dir, else 0.1.0."""
    try:
        text = (_plugin_dir() / "plugin.yaml").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return "0.1.0"
    for line in text.splitlines():
        if line.startswith("version:"):
            value = line.split(":", 1)[1].strip().strip("\"'")
            if value:
                return value
    return "0.1.0"


def _find_binary() -> tuple[str | None, str | None]:
    """First hit wins: DAG_RUN_BIN, ~/.local/bin/dag-run*, then PATH."""
    explicit = (os.environ.get("DAG_RUN_BIN") or "").strip()
    if explicit and Path(explicit).is_file():
        return explicit, "DAG_RUN_BIN"
    local = Path.home() / ".local" / "bin"
    for name in _BIN_NAMES:
        candidate = local / name
        if candidate.is_file():
            return str(candidate), "~/.local/bin"
    for name in _BIN_NAMES:
        found = shutil.which(name)
        if found:
            return found, "PATH"
    return None, None


def _state_dir() -> Path:
    """Same resolution as state_dir() in src/state.rs."""
    explicit = (os.environ.get("DAG_RUN_STATE_DIR") or "").strip()
    if explicit:
        return Path(explicit)
    home = (os.environ.get("HOME") or "").strip() or str(Path.home())
    return Path(home) / ".lobotomy" / "state" / "dag"


def _run(argv: list[str]) -> subprocess.CompletedProcess[str] | None:
    try:
        return subprocess.run(
            argv,
            capture_output=True,
            encoding="utf-8",
            errors="replace",
            timeout=_TIMEOUT_S,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None


def _binary_version(binary: str | None) -> tuple[str | None, str | None]:
    if not binary:
        return None, None
    proc = _run([binary, "--version"])
    if proc is None:
        return None, "could not run --version"
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout or "").strip()
        return None, detail or f"exit {proc.returncode}"
    text = (proc.stdout or proc.stderr or "").strip()
    return (text or None), None


def _verdict_state(binary: str | None, run_id: str) -> str | None:
    if not binary:
        return None
    proc = _run([binary, "verdict", "--run", run_id, "--json"])
    if proc is None or proc.returncode != 0:
        return None
    try:
        data = json.loads(proc.stdout or "")
    except json.JSONDecodeError:
        return None
    if isinstance(data, dict) and isinstance(data.get("state"), str):
        return data["state"]
    return None


def _recent_runs(binary: str | None) -> list[dict[str, Any]]:
    """Run records under the state dir, newest first; counts come from run.json."""
    root = _state_dir()
    try:
        entries = sorted(root.iterdir(), key=lambda p: p.name)
    except OSError:
        return []
    records: list[dict[str, Any]] = []
    for entry in entries:
        record_file = entry / "run.json"
        if not record_file.is_file():
            continue
        try:
            rec = json.loads(record_file.read_text(encoding="utf-8", errors="replace"))
        except (OSError, json.JSONDecodeError):
            continue
        if not isinstance(rec, dict):
            continue
        nodes = rec.get("nodes") if isinstance(rec.get("nodes"), list) else []
        counts: dict[str, int] = {}
        for node in nodes:
            if isinstance(node, dict):
                status = str(node.get("status") or "pending")
                counts[status] = counts.get(status, 0) + 1
        try:
            created_at = int(rec.get("created_at") or 0)
        except (TypeError, ValueError):
            created_at = 0
        records.append(
            {
                "run": str(rec.get("run") or entry.name),
                "goal": str(rec.get("goal") or ""),
                "created_at": created_at,
                "closed": bool(rec.get("closed")),
                "nodes": len(nodes),
                "accepted": counts.get("accepted", 0),
                "failed": counts.get("failed", 0) + counts.get("blocked", 0),
                "open": counts.get("pending", 0) + counts.get("reported", 0),
            }
        )
    records.sort(key=lambda r: (r["created_at"], r["run"]), reverse=True)
    records = records[:_RUNS_LIMIT]
    for rec in records:
        rec["verdict"] = _verdict_state(binary, rec["run"])
    return records


@router.get("/status")
def dag_run_status() -> Any:
    """Binary presence/version, state dir and recent DAG runs (read-only)."""
    binary, source = _find_binary()
    version, version_error = _binary_version(binary)
    state_dir = _state_dir()
    return JSONResponse(
        status_code=200,
        content={
            "plugin": "dag-run",
            "version": _plugin_version(),
            "binary": {
                "found": binary is not None,
                "path": binary,
                "source": source,
                "version": version,
                "error": version_error,
            },
            "state_dir": str(state_dir),
            "state_dir_exists": state_dir.is_dir(),
            "runs": _recent_runs(binary),
            "usage": list(_USAGE),
            "install_hint": None if binary else _INSTALL_HINT,
        },
    )
