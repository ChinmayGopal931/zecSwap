"""Send one ciphertext over loopback HTTP at a chosen rate and verify every received byte."""

import argparse
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import math
from pathlib import Path
from threading import Thread
import time


CHUNK = 512 * 1024


def transfer(path, mbps):
    if not math.isfinite(mbps) or mbps <= 0:
        raise ValueError("Mbps must be finite and positive")
    byte_rate = mbps * 1_000_000 / 8
    size = path.stat().st_size
    sender_hash = hashlib.sha256()

    class Sender(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path != "/ciphertext":
                self.send_error(404)
                return
            with path.open("rb") as source:
                self.send_response(200)
                self.send_header("Content-Length", str(size))
                self.end_headers()
                sent = 0
                start = time.monotonic()
                while chunk := source.read(CHUNK):
                    sent += len(chunk)
                    sender_hash.update(chunk)
                    time.sleep(max(0.0, start + sent / byte_rate - time.monotonic()))
                    self.wfile.write(chunk)

        def log_message(self, *args):
            pass

    received = 0
    receiver_hash = hashlib.sha256()
    with HTTPServer(("127.0.0.1", 0), Sender) as server:
        worker = Thread(target=server.handle_request, daemon=True)
        worker.start()
        client = http.client.HTTPConnection(*server.server_address, timeout=max(30, 3 * CHUNK / byte_rate))
        try:
            start = time.monotonic()
            client.request("GET", "/ciphertext")
            with client.getresponse() as response:
                if response.status != 200 or int(response.getheader("Content-Length")) != size:
                    raise RuntimeError("unexpected response or advertised length")
                buffer = bytearray(CHUNK)
                while count := response.readinto(buffer):
                    received += count
                    receiver_hash.update(memoryview(buffer)[:count])
            elapsed = time.monotonic() - start
        finally:
            client.close()
            worker.join()
    if received != size or sender_hash.digest() != receiver_hash.digest():
        raise ValueError("ciphertext size or SHA-256 changed in transit")
    return {"transport": "HTTP over 127.0.0.1", "target_mbps": mbps, "received_bytes": received,
            "elapsed_seconds": elapsed, "effective_mbps": received * 8 / elapsed / 1_000_000,
            "sha256": receiver_hash.hexdigest(), "sender_receiver_hash_match": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ciphertext", type=Path)
    parser.add_argument("--mbps", type=float, default=100)
    args = parser.parse_args()
    print(json.dumps(transfer(args.ciphertext, args.mbps), indent=2))


if __name__ == "__main__":
    main()
