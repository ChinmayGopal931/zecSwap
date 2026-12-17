"""Recover a Sepolia test-order credential with the full Praxis core and sign its claim."""

import json
import os
from pathlib import Path
import subprocess
from tempfile import NamedTemporaryFile

from eth_keys import keys

from run_evm import CRYPTO


MAIN_BYTES = 8_483_999_110


def read_seal(ciphertext, report):
    seal = json.loads(report.read_text())
    if (seal["profile"], seal["n_vars"], seal["gates_max"], seal["wire_bytes"]) != (
            "raw-main-bn254", 391_693, 1_694, MAIN_BYTES):
        raise ValueError("unexpected Praxis parameter set in seal report")
    if ciphertext.stat().st_size != MAIN_BYTES:
        raise ValueError("expected one complete Params.main_bn254 ciphertext")
    return seal


def sign_claim(ciphertext: Path, seal: dict, digest: bytes, checkpoint: Path | None = None):
    public = seal["compressed_credential"]
    if checkpoint and checkpoint.exists():
        record = json.loads(checkpoint.read_text())
        if record["digest"] != bytes(digest).hex():
            raise ValueError("saved signature belongs to a different claim digest")
    else:
        output = subprocess.check_output(
            [CRYPTO / "target/release/full_ciphertext", "open", ciphertext, public],
            input=bytes(digest).hex() + "\n", text=True,
        )
        opened, signed = (json.loads(line) for line in output.splitlines())
        record = {"opened": opened, "signed": signed, "digest": bytes(digest).hex()}
    opened, signed = record["opened"], record["signed"]
    if (opened["compressed_credential"], opened["credential_verified"], opened["wire_bytes"]) != (
            public, True, MAIN_BYTES):
        raise ValueError("full-ciphertext credential or size mismatch")
    signature = keys.Signature(bytes.fromhex(signed["signature"]) + bytes([signed["v"] - 27]))
    if signature.recover_public_key_from_msg_hash(digest).to_compressed_bytes().hex() != public:
        raise ValueError("decrypted credential signature does not verify for this digest")
    if checkpoint and not checkpoint.exists():
        with NamedTemporaryFile(mode="w", dir=checkpoint.parent, delete=False) as saved:
            json.dump(record, saved)
            saved.flush()
            os.fsync(saved.fileno())
        try:
            os.link(saved.name, checkpoint)
        except FileExistsError:
            other = json.loads(checkpoint.read_text())
            if other["digest"] != record["digest"] or other["signed"] != signed:
                raise ValueError("another order wrote to the same claim checkpoint")
        finally:
            Path(saved.name).unlink(missing_ok=True)
    return opened, signed
