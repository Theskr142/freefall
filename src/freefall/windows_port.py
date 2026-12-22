"""Find a loopback port for the Start menu's own brain after its first probe fails."""

import errno
import socket


def launcher_port(ports=(*range(8765, 8776), 0)):
    # Match the Rust client's fallback range. Binding also catches reserved
    # ports where a connect probe alone would find no listener. Windows can
    # reserve the whole range at once: 0 then takes any free port.
    for port in ports:
        with socket.socket() as probe:
            try:
                probe.bind(("127.0.0.1", port))
            except OSError as exc:
                if exc.errno not in (errno.EADDRINUSE, errno.EACCES):
                    raise
            else:
                return probe.getsockname()[1]
    return None


if __name__ == "__main__":
    print(launcher_port() or "busy")
