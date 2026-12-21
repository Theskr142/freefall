"""Parsing a short CLI command should not load the async runtime or updater."""

import subprocess
import sys
import textwrap
from pathlib import Path


def test_parsing_commands_leaves_runtime_imports_for_dispatch():
    # pytest and its plugins can already have both modules in sys.modules.
    script = textwrap.dedent(
        """
        import sys
        sys.path.insert(0, sys.argv[1])
        from freefall.cli import build_parser

        parser = build_parser()
        assert parser.parse_args(["serve"]).cmd == "serve"
        assert parser.parse_args(["run", "--text", "hello"]).dry_run
        args = parser.parse_args(["update", "download", "--to", "folder", "--progress"])
        assert args.update_cmd == "download" and args.progress and callable(args.func)
        loaded = {"asyncio", "freefall.update"} & sys.modules.keys()
        assert not loaded, sorted(loaded)
        """
    )
    src = Path(__file__).resolve().parents[1] / "src"
    subprocess.run([sys.executable, "-I", "-S", "-B", "-c", script, str(src)], check=True, timeout=30)
