"""Find a loopback port for the Start menu's own brain after its first probe fails."""

import errno
import socket


def launcher_port(ports=range(8765, 8776)):
    # Match the Rust client's fallback range. Binding also catches reserved
    # ports where a connect probe alone would find no listener.
    for port in ports:
        with socket.socket() as probe:
            try:
                probe.bind(("127.0.0.1", port))
            except OSError as exc:
                if exc.errno not in (errno.EADDRINUSE, errno.EACCES):
                    raise
            else:
                return port
    return None


if __name__ == "__main__":
    print(launcher_port() or "busy")
