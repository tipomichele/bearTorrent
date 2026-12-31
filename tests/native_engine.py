"""Run the Swift adapter against a local HTTP tracker and a synthetic TCP seeder."""
import hashlib
from http.server import HTTPServer, BaseHTTPRequestHandler
from pathlib import Path
import socket
import subprocess
import tempfile
from threading import Thread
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


def run(root):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(12)
        peer = b"\x7f\0\0\1" + listener.getsockname()[1].to_bytes(2, "big")
        requests = []

        class Tracker(BaseHTTPRequestHandler):
            def do_GET(self):
                params = dict(item.split("=") for item in self.path.split("?")[1].split("&"))
                assert unquote_to_bytes(params["info_hash"]) == HASH
                assert len(unquote_to_bytes(params["peer_id"])) == 20
                requests.append(self.path)
                self.send_response(200)
                self.end_headers()
                self.wfile.write(encode({b"peers": peer}))

        with HTTPServer(("127.0.0.1", 0), Tracker) as tracker:
            url = f"http://127.0.0.1:{tracker.server_port}/announce".encode()
            (root / "test.torrent").write_bytes(b"d8:announce" + encode(url) + b"4:info" + INFO + b"e")
            output = root / "output"
            output.mkdir()
            server = Thread(target=tracker.serve_forever, daemon=True)
            seeder = Thread(target=seed, args=(listener,), daemon=True)
            server.start()
            seeder.start()
            try:
                subprocess.run([CLIENT, root], timeout=15, check=True)
                assert (output / "sample/keep").read_bytes() == PAYLOAD[4:]
                assert not (output / "sample/skip").exists()
                assert len(requests) == 1, "local restart should not contact the tracker"
            finally:
                tracker.shutdown()
            seeder.join(timeout=2)
            assert not seeder.is_alive()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        run(Path(folder))
    print("Swift → Rust → HTTP tracker → TCP peer → selective storage and offline restart passed.")
