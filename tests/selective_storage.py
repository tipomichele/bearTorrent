"""Integration check for selected files, shared pieces and legacy sessions on macOS."""
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from contextlib import contextmanager
from urllib.parse import urlencode
from urllib.request import urlopen, Request

HELPER = Path(__file__).resolve().parents[1] / ".build/Bear Torrent.app/Contents/Helpers/rqbit"
PIECE = 16_384


def encode(value):
    if isinstance(value, bytes):
        return str(len(value)).encode() + b":" + value
    if isinstance(value, int):
        return b"i" + str(value).encode() + b"e"
    if isinstance(value, list):
        return b"l" + b"".join(map(encode, value)) + b"e"
    return b"d" + b"".join(encode(k) + encode(value[k]) for k in sorted(value)) + b"e"


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Server:
    def __init__(self):
        self.api = port()
        self.peer = port()

    def call(self, path, body=None, **query):
        url = f"http://127.0.0.1:{self.api}{path}"
        if query:
            url += "?" + urlencode(query)
        headers = {}
        if isinstance(body, dict):
            body = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        with urlopen(Request(url, data=body, headers=headers), timeout=5) as response:
            return json.load(response)

    def complete(self, task):
        for _ in range(250):
            stats = self.call(f"/torrents/{task}/stats/v1")
            if stats["error"]:
                raise RuntimeError(stats["error"])
            if stats["finished"]:
                return
            time.sleep(.1)
        raise TimeoutError("Transfer did not finish")


@contextmanager
def server(folder, session):
    srv = Server()
    child = subprocess.Popen([HELPER, "--listen-ip", "127.0.0.1", "--listen-port", str(srv.peer),
                              "--http-api-listen-addr", f"127.0.0.1:{srv.api}", "--disable-dht",
                              "--disable-lsd", "--disable-trackers", "--disable-upnp-port-forward",
                              "--concurrent-init-limit", "1", "server", "start", "--fastresume",
                              "--persistence-location", session, folder],
                             stdout=subprocess.DEVNULL)
    try:
        for _ in range(100):
            try:
                srv.call("/torrents")
                break
            except OSError:
                time.sleep(.05)
        yield srv
    finally:
        child.terminate()
        child.wait(timeout=10)


def run(root):
    seed, out, db = (root / s for s in ("seed", "out", "session"))
    seed.mkdir()
    out.mkdir()
    files = {"first": os.urandom(40_123), "middle": os.urandom(67_231),
             "last": os.urandom(34_567), "legacy": os.urandom(32_768), "empty": b""}
    data = b"".join(files.values())
    info = {b"name": b"collection", b"piece length": PIECE,
            b"pieces": b"".join(hashlib.sha1(data[i:i+PIECE]).digest() for i in range(0, len(data), PIECE)),
            b"files": [{b"length": len(payload), b"path": [name.encode()]} for name, payload in files.items()]}
    torrent = encode({b"info": info})
    for name, payload in files.items():
        (seed / name).write_bytes(payload)
    with server(seed, root/"seed-db") as sender:
        seed_id = sender.call("/torrents", torrent, overwrite="true", output_folder=seed)["id"]
        sender.complete(seed_id)
        with server(out, db) as receiver:
            task = receiver.call("/torrents", torrent, only_files="1", output_folder=out,
                                 initial_peers=f"127.0.0.1:{sender.peer}")["id"]
            receiver.complete(task)
            assert [p.name for p in out.iterdir() if not p.name.startswith(".")] == ["middle"]
            assert (out/"middle").read_bytes() == files["middle"]
        # Reproduce a session written by the previous engine and its empty placeholders.
        state = json.loads((db/"session.json").read_text())
        state["torrents"][str(task)].pop("selective_storage")
        (db/"session.json").write_text(json.dumps(state))
        for name in ("legacy", "empty", "unrelated"):
            (out/name).touch()
        with server(out, db) as receiver:
            receiver.complete(task)
            assert not (out/"legacy").exists()
            assert (out/"empty").exists() and (out/"unrelated").exists()
            assert not (out/"first").exists() and not (out/"last").exists()
            # Restart loses the initial peer hint. Connect the sender to the restored receiver.
            receiver.call(f"/torrents/{task}/pause", b"")
            receiver.call(f"/torrents/{task}/update_only_files", {"only_files":[0,1]})
            assert not (out/"last").exists()
            receiver.call(f"/torrents/{task}/start", b"")
            sender.call(f"/torrents/{seed_id}/forget", b"")
            seed_id = sender.call("/torrents", torrent, overwrite="true", output_folder=seed,
                                  initial_peers=f"127.0.0.1:{receiver.peer}")["id"]
            receiver.complete(task)
            assert (out/"first").read_bytes() == files["first"]
            assert (out/"middle").read_bytes() == files["middle"]
            assert not (out/"last").exists()
            receiver.call(f"/torrents/{task}/delete", b"")
            assert (out/"unrelated").exists()
            assert not any(out.glob(".bear-parts-*"))

    # A cached piece that can be read but no longer matches must trigger a recheck.
    (seed / "first").write_bytes(b"x" * len(files["first"]))
    with server(seed, root/"seed-db") as restored:
        for _ in range(100):
            stats = restored.call(f"/torrents/{seed_id}/stats/v1")
            if stats["state"] == "live":
                break
            time.sleep(.05)
        assert stats["state"] == "live" and not stats["finished"], stats
        assert 0 < stats["progress_bytes"] < len(data), stats


def check_offline_change(root):
    # A cached empty piece map has nothing to sample. Restoring the file in
    # Finder must still make the next launch recognize the completed download.
    out, db = root / "offline", root / "offline-session"
    out.mkdir()
    payload = os.urandom(PIECE)
    torrent = encode({b"info": {b"name": b"offline.bin", b"length": len(payload),
                                b"piece length": PIECE, b"pieces": hashlib.sha1(payload).digest()}})
    with server(out, db) as receiver:
        task = receiver.call("/torrents", torrent, output_folder=out)["id"]
        for _ in range(100):
            stats = receiver.call(f"/torrents/{task}/stats/v1")
            if stats["state"] == "live":
                break
            time.sleep(.05)
        assert stats["state"] == "live" and stats["progress_bytes"] == 0, stats
    assert list(db.glob("*.bitv"))
    (out / "offline.bin").write_bytes(payload)
    with server(out, db) as restored:
        restored.complete(task)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        run(Path(temp))
        check_offline_change(Path(temp))
    print("Selective storage, shared pieces, restart, migration, re-selection, offline changes and removal passed.")
