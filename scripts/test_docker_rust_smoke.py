"""Unit tests for the non-loopback peer proof in docker-rust-smoke.py (GRE-1414).

    python3 -B -m unittest discover -s scripts -p test_docker_rust_smoke.py -v
"""

import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parent / "docker-rust-smoke.py"
spec = importlib.util.spec_from_file_location("docker_rust_smoke", SCRIPT)
smoke = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smoke)

HEADER = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode"
# 0.0.0.0:8080 listening, as pp-server binds it in the image.
LISTEN = "   0: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1"
BRIDGE_PEER = "0100A8C0"  # 192.168.0.1
LOOPBACK_PEER = "0100007F"  # 127.0.0.1
LOCAL = "020011AC:1F90"  # 172.17.0.2:8080


def row(local, remote, state):
    return f"   1: {local} {remote}:D431 {state} 00000000:00000000 00:00000000 00000000  1000        0 2"


def table(*rows):
    return "\n".join([HEADER, LISTEN, *rows]) + "\n"


class NonLoopbackPeerTest(unittest.TestCase):
    def peer(self, *rows, tcp6=""):
        return smoke.non_loopback_peer([table(*rows), tcp6])

    def test_an_established_bridge_peer_is_found(self):
        found = self.peer(row(LOCAL, BRIDGE_PEER, "01"))
        self.assertEqual((str(found[0]), found[1]), ("192.168.0.1", "ESTABLISHED"))

    def test_a_connection_the_server_is_closing_still_counts(self):
        for state, name in [("04", "FIN_WAIT1"), ("05", "FIN_WAIT2"), ("06", "TIME_WAIT"),
                            ("08", "CLOSE_WAIT"), ("09", "LAST_ACK"), ("0B", "CLOSING"), ("0b", "CLOSING")]:
            with self.subTest(name):
                found = self.peer(row(LOCAL, BRIDGE_PEER, state))
                self.assertEqual((str(found[0]), found[1]), ("192.168.0.1", name))

    def test_only_loopback_peers_are_refused(self):
        self.assertIsNone(self.peer(row(LOCAL, LOOPBACK_PEER, "01"), row(LOCAL, LOOPBACK_PEER, "06")))

    def test_an_unspecified_peer_is_refused(self):
        self.assertIsNone(self.peer(row(LOCAL, "00000000", "01")))

    def test_another_port_is_refused(self):
        self.assertIsNone(self.peer(row("020011AC:1F91", BRIDGE_PEER, "01")))
        # 8080 as the remote port does not count either.
        self.assertIsNone(self.peer(row("020011AC:D431", f"{BRIDGE_PEER}:1F90", "01")))

    def test_listen_and_opening_states_are_refused(self):
        for state in ["02", "03", "07", "0A", "0C"]:
            with self.subTest(state):
                self.assertIsNone(self.peer(row(LOCAL, BRIDGE_PEER, state)))

    def test_ipv6_rows_count_and_mapped_ipv4_is_unwrapped(self):
        local6 = "00000000000000000000000000000000:1F90"
        mapped = "0000000000000000FFFF00000100A8C0"  # ::ffff:192.168.0.1
        found = self.peer(tcp6=table(row(local6, mapped, "06")))
        self.assertEqual((str(found[0]), found[1]), ("192.168.0.1", "TIME_WAIT"))
        mapped_loopback = "0000000000000000FFFF00000100007F"  # ::ffff:127.0.0.1
        self.assertIsNone(self.peer(tcp6=table(row(local6, mapped_loopback, "01"))))
        loopback6 = "00000000000000000000000001000000"  # ::1
        self.assertIsNone(self.peer(tcp6=table(row(local6, loopback6, "01"))))
        ula = "000080FD000000000000000001000000"  # fd80::1
        found = self.peer(tcp6=table(row(local6, ula, "01")))
        self.assertEqual(str(found[0]), "fd80::1")

    def test_require_polls_until_the_row_appears_then_gives_up(self):
        tables = iter([table(), table(row(LOCAL, BRIDGE_PEER, "06"))])

        def docker(*args, check=True):
            text = next(tables) if args[-1] == "/proc/net/tcp" else ""
            return type("Result", (), {"stdout": text})()

        with patch.object(smoke, "docker", docker), patch.object(smoke.time, "sleep") as sleep, \
                patch.object(smoke, "log"):
            smoke.require_non_loopback_peer("pp-smoke")
        self.assertEqual(sleep.call_count, 1)

        def loopback_only(*args, check=True):
            text = table(row(LOCAL, LOOPBACK_PEER, "01")) if args[-1] == "/proc/net/tcp" else ""
            return type("Result", (), {"stdout": text})()

        with patch.object(smoke, "docker", loopback_only), patch.object(smoke.time, "sleep") as sleep, \
                self.assertRaises(SystemExit):
            smoke.require_non_loopback_peer("pp-smoke")
        self.assertEqual(sleep.call_count, smoke.PEER_POLLS - 1)


if __name__ == "__main__":
    unittest.main()
