"""Abuse tests for the dag-run pre_tool_call write-scope guard (python plugin)."""

from __future__ import annotations

import importlib.util
import os
import stat
import tempfile
import unittest
from pathlib import Path

PLUGIN = Path(__file__).resolve().parent.parent / "plugin" / "__init__.py"
_spec = importlib.util.spec_from_file_location("dag_run_plugin", PLUGIN)
plugin = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(plugin)


FAKE_BIN = """#!/bin/sh
# prints JSON like `dag-run scope-check --json`; exit code from FAKE_CODE
printf '{"run":"%s","node":"%s","path":"%s","allowed":%s,"reason":"%s"}\\n' "$3" "$5" "$7" "$FAKE_ALLOWED" "$FAKE_REASON"
exit "$FAKE_CODE"
"""


class GuardHook(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.bin = Path(self.tmp.name) / "dag-run"
        self.bin.write_text(FAKE_BIN)
        self.bin.chmod(self.bin.stat().st_mode | stat.S_IEXEC)
        self.env = {
            "DAG_RUN_BIN": str(self.bin),
            "DAG_RUN_BINDING": "run1/nodeA",
            "FAKE_CODE": "0",
            "FAKE_ALLOWED": "true",
            "FAKE_REASON": "covered by write_scope `src/a/**`",
        }
        self.old = {k: os.environ.get(k) for k in [*self.env, "DAG_RUN_GUARD"]}
        os.environ.update(self.env)
        os.environ.pop("DAG_RUN_GUARD", None)

    def tearDown(self) -> None:
        for k, v in self.old.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        self.tmp.cleanup()

    def test_unbound_process_is_never_blocked(self) -> None:
        os.environ.pop("DAG_RUN_BINDING")
        os.environ["FAKE_CODE"] = "2"
        self.assertIsNone(plugin._pre_tool_call("write_file", {"path": "/etc/hosts"}))
        self.assertIsNone(plugin._pre_tool_call("patch", {"path": "x"}))

    def test_allowed_write_passes(self) -> None:
        self.assertIsNone(plugin._pre_tool_call("write_file", {"path": "src/a/x.rs"}))
        self.assertIsNone(plugin._pre_tool_call("patch", {"path": "src/a/x.rs"}))

    def test_denied_write_blocks_with_reason(self) -> None:
        os.environ["FAKE_CODE"] = "2"
        os.environ["FAKE_ALLOWED"] = "false"
        os.environ["FAKE_REASON"] = "`README.md` is outside the write_scope of node `nodeA`"
        out = plugin._pre_tool_call("write_file", {"path": "README.md"})
        self.assertEqual(out["action"], "block")
        self.assertIn("outside the write_scope", out["message"])
        out = plugin._pre_tool_call("patch", {"path": "README.md"})
        self.assertEqual(out["action"], "block")

    def test_only_write_tools_are_checked(self) -> None:
        os.environ["FAKE_CODE"] = "2"
        self.assertIsNone(plugin._pre_tool_call("read_file", {"path": "README.md"}))
        self.assertIsNone(plugin._pre_tool_call("terminal", {"command": "rm -rf /"}))

    def test_failed_check_fails_closed(self) -> None:
        for code in ("1", "124", "127"):
            os.environ["FAKE_CODE"] = code
            out = plugin._pre_tool_call("write_file", {"path": "src/a/x.rs"})
            self.assertIsNotNone(out, f"exit {code} must block")
            self.assertEqual(out["action"], "block")
            self.assertIn(f"exit {code}", out["message"])

    def test_missing_binary_fails_closed(self) -> None:
        os.environ["DAG_RUN_BIN"] = str(Path(self.tmp.name) / "nope")
        old_path = os.environ.get("PATH", "")
        os.environ["PATH"] = self.tmp.name
        try:
            out = plugin._pre_tool_call("write_file", {"path": "src/a/x.rs"})
        finally:
            os.environ["PATH"] = old_path
        self.assertIsNotNone(out)
        self.assertEqual(out["action"], "block")

    def test_missing_or_empty_path_blocks_when_bound(self) -> None:
        for args in ({}, {"path": ""}, {"path": "   "}, None):
            out = plugin._pre_tool_call("write_file", args)
            self.assertIsNotNone(out, f"{args!r} must block")
            self.assertEqual(out["action"], "block")

    def test_malformed_binding_blocks_nothing_but_valid_split(self) -> None:
        os.environ["DAG_RUN_BINDING"] = "noslash"
        self.assertIsNone(plugin._binding())
        os.environ["DAG_RUN_BINDING"] = "run1/node/with/slash"
        self.assertEqual(plugin._binding(), ("run1", "node/with/slash"))
        os.environ["DAG_RUN_BINDING"] = " / "
        self.assertIsNone(plugin._binding())

    def test_guard_off_switch(self) -> None:
        os.environ["FAKE_CODE"] = "2"
        os.environ["DAG_RUN_GUARD"] = "0"
        self.assertIsNone(plugin._pre_tool_call("write_file", {"path": "README.md"}))

    def test_settle_passes_verify_workspace_only_when_asked(self) -> None:
        bin_path = Path(self.tmp.name) / "echo-bin"
        bin_path.write_text("#!/bin/sh\nprintf '%s\\n' \"$*\"\n")
        bin_path.chmod(bin_path.stat().st_mode | stat.S_IEXEC)
        os.environ["DAG_RUN_BIN"] = str(bin_path)
        args = {"action": "settle", "run": "r1", "node": "a", "outcome": "accepted"}
        self.assertNotIn("--verify-workspace", plugin.dag_run_tool(args))
        out = plugin.dag_run_tool({**args, "verify_workspace": True})
        self.assertIn("--verify-workspace", out)

    def test_register_installs_the_hook(self) -> None:
        hooks: dict[str, object] = {}

        class Ctx:
            def register_command(self, *a, **k): pass
            def register_cli_command(self, *a, **k): pass
            def register_tool(self, *a, **k): pass
            def register_hook(self, name, cb): hooks[name] = cb

        plugin.register(Ctx())
        self.assertIs(hooks.get("pre_tool_call"), plugin._pre_tool_call)


if __name__ == "__main__":
    unittest.main()
