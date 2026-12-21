"""Register update commands without loading the HTTP client on every CLI launch."""

PLATFORMS = ("macos-arm64", "windows-x64", "linux-x86_64")


def _run(args) -> int:
    from .update import cmd_update

    return cmd_update(args)


def add_parser(sub) -> None:
    u = sub.add_parser("update", help="check GitHub for a signed newer release, or download and verify it")
    usub = u.add_subparsers(dest="update_cmd", required=True)
    for name, text in (
        ("check", "say whether a verified newer release exists (one GET)"),
        ("download", "download the installer and verify it; prints its path"),
    ):
        sp = usub.add_parser(name, help=text)
        sp.add_argument("--json", action="store_true", help="print one JSON object")
        sp.add_argument("--current", help="the installed version (default: this brain's)")
        sp.add_argument("--platform", choices=PLATFORMS, help="default: this computer")
        if name == "download":
            sp.add_argument("--to", required=True, metavar="DIR", help="folder for the verified file (created 0700)")
            sp.add_argument("--progress", action="store_true", help="JSON progress lines on stderr")
        sp.set_defaults(func=_run)
