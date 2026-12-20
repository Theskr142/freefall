"""Reading CLI settings should not initialize the speech stack."""

import os
import subprocess
import sys
import textwrap
from pathlib import Path


def test_notes_normalizes_language_without_loading_audio(tmp_path):
    config = tmp_path / "settings.toml"
    config.write_text('stt_language = "pt_BR"\n', encoding="utf-8")

    # Run outside pytest, which can already have imported the audio package.
    script = textwrap.dedent(
        """
        import sys
        sys.path.insert(0, sys.argv[1])
        from freefall.cli import _config_from_args, build_parser

        args = build_parser().parse_args(["notes", "--config", sys.argv[2], "--json", "list"])
        assert _config_from_args(args).stt_language == "pt"
        assert "freefall.audio" not in sys.modules
        """
    )
    src = Path(__file__).resolve().parents[1] / "src"
    env = {key: value for key, value in os.environ.items() if not key.startswith("FREEFALL_")}
    subprocess.run([sys.executable, "-I", "-B", "-c", script, str(src), str(config)], env=env, check=True, timeout=30)
