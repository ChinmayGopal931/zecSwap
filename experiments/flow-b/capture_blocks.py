"""Refresh the pinned mainnet header-time fixture. Requires curl and grpcurl."""

import base64
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
import json
from pathlib import Path
import subprocess


ETH_API = "https://eth.blockscout.com/api/v2/blocks"
ZEC_GRPC = "na.zec.rocks:443"
ETH_FIRST, ETH_LAST = 26_535_175, 26_536_974
ZEC_FIRST, ZEC_LAST = 3_631_000, 3_631_850


def blockscout(url):
    return json.loads(subprocess.check_output([
        "curl", "--compressed", "-fsSL", "--max-time", "35", "--retry", "3", url,
    ]))


def eth_page(last):
    page = blockscout(f"{ETH_API}?type=block&block_number={last + 1}")
    return [(b["height"], int(datetime.fromisoformat(b["timestamp"].replace("Z", "+00:00")).timestamp()),
             b["hash"], b["parent_hash"]) for b in page["items"]]


def zec_chunk(first):
    request = {"start": {"height": first}, "end": {"height": min(first + 49, ZEC_LAST)}}
    output = subprocess.check_output([
        "grpcurl", "-connect-timeout", "7", "-max-time", "45", "-d", json.dumps(request),
        ZEC_GRPC, "cash.z.wallet.sdk.rpc.CompactTxStreamer/GetBlockRangeNullifiers",
    ], text=True).strip()
    decoder = json.JSONDecoder()
    rows = []
    while output:
        b, pos = decoder.raw_decode(output)
        rows.append((int(b["height"]), b["time"], base64.b64decode(b["hash"])[::-1].hex(),
                     base64.b64decode(b["prevHash"])[::-1].hex()))
        output = output[pos:].lstrip()
    return rows


def collect(chunks, first, last):
    by_height = {h: (ts, hash_, parent) for chunk in chunks for h, ts, hash_, parent in chunk}
    blocks = [by_height[h] for h in range(first, last + 1)]
    if any(curr[2] != prev[1] for prev, curr in zip(blocks, blocks[1:])):
        raise ValueError("discontinuous header hashes")
    return [b[0] for b in blocks], {
        "first_height": first, "first_hash": blocks[0][1], "last_height": last,
        "last_hash": blocks[-1][1],
    }


def main():
    with ThreadPoolExecutor(max_workers=3) as pool:
        eth, eth_meta = collect(pool.map(eth_page, range(ETH_FIRST + 49, ETH_LAST + 1, 50)),
                                ETH_FIRST, ETH_LAST)
        zec, zec_meta = collect(pool.map(zec_chunk, range(ZEC_FIRST, ZEC_LAST + 1, 50)),
                                ZEC_FIRST, ZEC_LAST)
    metadata = {"unit": "unix_seconds", "ethereum": dict(eth_meta, source=ETH_API),
                "zcash": dict(zec_meta, source=ZEC_GRPC)}
    path = Path(__file__).with_name("block-times.json")
    contents = ('{\n  "metadata": ' + json.dumps(metadata) + ',\n  "ethereum": ' +
                json.dumps(eth) + ',\n  "zcash": ' + json.dumps(zec) + '\n}\n')
    path.write_text(contents)
    print(f"{len(eth)} Ethereum and {len(zec)} Zcash headers -> {path.name}")


if __name__ == "__main__":
    main()
