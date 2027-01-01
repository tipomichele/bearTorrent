"""Run the Swift adapter against a local HTTP tracker and a synthetic TCP seeder."""
import hashlib
from http.server import HTTPServer, BaseHTTPRequestHandler
from socketserver import UDPServer, BaseRequestHandler
from pathlib import Path
import socket
import subprocess
import tempfile
from threading import Thread, Event
import time
from urllib.parse import unquote_to_bytes

from selective_storage import encode

CLIENT = Path(__file__).resolve().parents[1] / ".build/check-native"
PIECE = 32768
PAYLOAD = b"skip" + b"z" * 40000
INFO = encode({
    b"name": b"sample",
    b"piece length": PIECE,
    b"pieces": b"".join(hashlib.sha1(PAYLOAD[i:i+PIECE]).digest()
                        for i in range(0, len(PAYLOAD), PIECE)),
    b"files": [{b"length": 4, b"path": [b"skip"]}, {b"length": 40000, b"path": [b"keep"]}],
})
HASH = hashlib.sha1(INFO).digest()


def seed(listener):
    with listener.accept()[0] as conn:
        conn.settimeout(10)
        stream = conn.makefile("rb")
        hello = stream.read(68)
        assert hello[28:48] == HASH
        conn.sendall(hello[:48] + b"X" * 20)
        assert stream.read(5) == b"\0\0\0\1\2"
        conn.sendall(b"\0\0\0\2\5\xc0\0\0\0\1\1")
        while request := stream.read(17):
            assert request[:5] == b"\0\0\0\r\6"
            index = int.from_bytes(request[5:9], "big")
            start = index * PIECE + int.from_bytes(request[9:13], "big")
            size = int.from_bytes(request[13:], "big")
            block = PAYLOAD[start:start+size]
            conn.sendall((9 + size).to_bytes(4, "big") + b"\7" + request[5:13] + block)


def receive(port):
    with socket.create_connection(("127.0.0.1", port), timeout=3) as conn:
        stream = conn.makefile("rb")
        conn.sendall(b"\x13BitTorrent protocol" + bytes(8) + HASH + b"Y" * 20)
        assert stream.read(68)[28:48] == HASH
        assert stream.read(6) == b"\0\0\0\2\5\xc0"
        conn.sendall(b"\0\0\0\1\2")
        assert stream.read(5) == b"\0\0\0\1\1"
        start = time.monotonic()
        for offset in (0, 16384):
            conn.sendall(b"\0\0\0\r\6" + bytes(4) + offset.to_bytes(4, "big") + (16384).to_bytes(4, "big"))
            assert stream.read(13)[4] == 7
            assert stream.read(16384) == PAYLOAD[offset:offset+16384]
        assert time.monotonic() - start >= 0.35, "restored upload limit not enforced"


def failing_peer(listener, stop, choke):
    with listener.accept()[0] as conn:
        conn.settimeout(5)
        stream = conn.makefile("rb")
        hello = stream.read(68)
        if not choke:
            stop.wait(8)
            return
        conn.sendall(hello[:48] + b"F" * 20)
        assert stream.read(5) == b"\0\0\0\1\2"
        conn.sendall(b"\0\0\0\2\5\xc0\0\0\0\1\1")
        assert stream.read(17)[4] == 6
        conn.sendall(b"\0\0\0\1\0")
        stop.set()


def test_pause(root):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(5)
        peer = b"\x7f\0\0\1" + listener.getsockname()[1].to_bytes(2, "big")

        class Tracker(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.end_headers()
                self.wfile.write(encode({b"peers": peer}))

        with HTTPServer(("127.0.0.1", 0), Tracker) as tracker:
            url = f"http://127.0.0.1:{tracker.server_port}/announce".encode()
            (root / "test.torrent").write_bytes(b"d8:announce" + encode(url) + b"4:info" + INFO + b"e")
            (root / "output").mkdir()
            server = Thread(target=tracker.serve_forever, daemon=True)
            server.start()
            try:
                with subprocess.Popen([CLIENT, root, "cancel"]) as proc, listener.accept()[0] as conn:
                    conn.settimeout(3)
                    stream = conn.makefile("rb")
                    hello = stream.read(68)
                    conn.sendall(hello[:48] + b"X" * 20)
                    assert stream.read(5) == b"\0\0\0\1\2"
                    conn.sendall(b"\0\0\0\2\5\xc0\0\0\0\1\1")
                    assert stream.read(17)[4] == 6
                    (root / "stalled").touch()
                    assert proc.wait(timeout=3) == 0
                assert not (root / "output/sample/keep").exists()
            finally:
                tracker.shutdown()


def run(root, use_udp):
    with socket.socket() as listener, socket.socket() as stalled, socket.socket() as choking:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(12)
        peer = b"\x7f\0\0\1" + listener.getsockname()[1].to_bytes(2, "big")
        stop = Event()
        for server_socket, choke in [(stalled, False), (choking, True)]:
            server_socket.bind(("127.0.0.1", 0))
            server_socket.listen()
            server_socket.settimeout(12)
            peer = b"\x7f\0\0\1" + server_socket.getsockname()[1].to_bytes(2, "big") + peer
            Thread(target=failing_peer, args=(server_socket, stop, choke), daemon=True).start()
        requests = []
        announced = Event()

        class Tracker(BaseHTTPRequestHandler):
            def do_GET(self):
                params = dict(item.split("=") for item in self.path.split("?")[1].split("&"))
                assert unquote_to_bytes(params["info_hash"]) == HASH
                assert len(unquote_to_bytes(params["peer_id"])) == 20
                assert int(params["port"]) > 0
                record(params)
                self.send_response(200)
                self.end_headers()
                self.wfile.write(encode({b"peers": peer}))

        def record(params):
            requests.append(params)
            if params["left"] == "0":
                announced.set()

        class UDPTracker(BaseRequestHandler):
            def handle(self):
                data, sock = self.request
                action = data[8:12]
                reply = action + data[12:16]
                if action == bytes(4):
                    reply += b"12345678"
                else:
                    assert data[0:8] == b"12345678" and data[16:36] == HASH
                    record({key: str(int.from_bytes(data[start:end], "big"))
                            for key, start, end in [("downloaded", 56, 64), ("left", 64, 72), ("port", 96, 98)]})
                    reply += bytes(12) + peer
                sock.sendto(reply, self.client_address)

        server_class, handler = (UDPServer, UDPTracker) if use_udp else (HTTPServer, Tracker)
        scheme = "udp" if use_udp else "http"
        with server_class(("127.0.0.1", 0), handler) as tracker:
            url = f"{scheme}://127.0.0.1:{tracker.server_address[1]}/announce".encode()
            (root / "test.torrent").write_bytes(b"d8:announce" + encode(url) + b"4:info" + INFO + b"e")
            output = root / "output"
            output.mkdir()
            server = Thread(target=tracker.serve_forever, daemon=True)
            def delayed_seed():
                assert stop.wait(5), "failed to try a second peer while the first was stalled"
                seed(listener)

            seeder = Thread(target=delayed_seed, daemon=True)
            server.start()
            seeder.start()
            try:
                subprocess.run([CLIENT, root, "add"], timeout=15, check=True)
                assert stop.is_set()
                # The restored client must use the recovery record, not restart the download.
                next((root / "session").glob("*.json")).write_text("{")
                announced.clear()
                before = len(requests)
                with subprocess.Popen([CLIENT, root, "restore"]) as proc:
                    assert announced.wait(4)
                    assert len(requests) > before and requests[-1]["left"] == "0"
                    assert requests[-1]["downloaded"] == "0"
                    receive(int(requests[-1]["port"]))
                    (root / "done").touch()
                    assert proc.wait(timeout=5) == 0
                subprocess.run([CLIENT, root, "paused"], timeout=15, check=True)
                subprocess.run([CLIENT, root, "removed"], timeout=15, check=True)
                assert (output / "sample/keep").read_bytes() == PAYLOAD[4:]
                assert not (output / "sample/skip").exists()
                assert sum(r["left"] != "0" for r in requests) == 1, "restart redownloaded data"
            finally:
                tracker.shutdown()
            seeder.join(timeout=2)
            assert not seeder.is_alive()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        test_pause(Path(folder))
    for use_udp in (False, True):
        with tempfile.TemporaryDirectory() as folder:
            run(Path(folder), use_udp)
    print("Swift → Rust → HTTP and UDP trackers → TCP peer → selective storage, seeding, rate limit and process restart passed.")
