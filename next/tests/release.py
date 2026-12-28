"""Run against the staged native binary. All keys and installations are disposable."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from unittest.mock import patch
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
import release


def must_refuse(fn, message):
    try:
        fn()
    except (OSError, ValueError) as error:
        assert message in str(error), error
    else:
        raise AssertionError("Expected refusal: " + message)


def main(root, binary):
    key, trust = root / "ephemeral", root / "test.pem"
    openssl = lambda *args: subprocess.run(["openssl", *args], check=True, capture_output=True)
    openssl("genpkey", "-algorithm", "Ed25519", "-out", key)
    openssl("pkey", "-in", key, "-pubout", "-out", trust)

    def sign(path):
        sig = path.with_suffix(".sig")
        meta = root / "release.json"
        with ZipFile(path) as z:
            meta.write_bytes(z.read("release.json"))
        openssl("pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", meta, "-out", sig)
        return sig

    def pack(program, name):
        path = root / (name + ".zip")
        release.build(program, path, "0" * 40)
        return path, sign(path)

    def fixture(version, channel="stable", serial=None, schema=2, reads_from=1):
        program = root / "fixture"
        tag = "v" + version + ("-beta." + str(serial) if serial else "")
        data = {**release.identity(binary), "version": version, "channel": channel,
                "tag": tag, "schema": schema, "reads_from": reads_from}
        program.write_text("#!/bin/sh\nprintf '%s\\n' '" + json.dumps(data) + "'\n")
        program.chmod(0o700)
        return pack(program, tag)

    data = root / "workshop"
    data.mkdir()
    (data / "marker").write_text("unchanged")
    real, signature = pack(binary, "real")
    repeated, _ = pack(binary, "second")
    assert real.read_bytes() == repeated.read_bytes()
    bad = root / "wrong.sig"
    bad.write_bytes(bytes(64))
    dev = root / "dev"
    check = lambda: release.activate(real, bad, trust, "development", dev)
    must_refuse(check, "signature rejected")
    assert not dev.exists()
    program = release.activate(real, signature, trust, "development", dev)
    assert release.identity(program) == release.identity(binary)
    tampered = root / "altered.zip"
    with ZipFile(real) as before, ZipFile(tampered, "w") as after:
        for name in before.namelist():
            body = before.read(name)
            after.writestr(name, body if name != release.executable() else body + b"x")
    must_refuse(lambda: release.read_package(tampered, signature, trust, "development"), "checksum mismatch")
    must_refuse(lambda: release.read_package(real, signature, trust, "stable"), "Wrong release channel")
    stable = root / "stable"
    original = fixture("1.0.0", schema=1)
    one = release.activate(*original, trust, "stable", stable)
    incompatible = fixture("2.0.0", schema=4, reads_from=3)
    must_refuse(lambda: release.activate(*incompatible, trust, "stable", stable), "Incompatible workshop")
    update = fixture("1.1.0")
    with patch.object(release.os, "replace", side_effect=OSError("interrupted")):
        must_refuse(lambda: release.activate(*update, trust, "stable", stable), "interrupted")
    assert release.current(stable) == one
    two = release.activate(*update, trust, "stable", stable)
    assert one.exists() and release.current(stable) == two
    must_refuse(lambda: release.activate(*original, trust, "stable", stable), "advance")
    beta = fixture("1.2.0", "beta", 1)
    must_refuse(lambda: release.activate(*beta, trust, "beta", stable), "channel changed")
    beta_program = release.activate(*beta, trust, "beta", root / "beta")
    assert release.identity(beta_program)["tag"] == "v1.2.0-beta.1"
    two.write_bytes(b"changed")
    must_refuse(lambda: release.current(stable), "Installed binary changed")
    assert (data / "marker").read_text() == "unchanged"
    print("PASS identical native payloads, disposable signatures, altered package and binary refusals, stable/beta isolation, schema refusal, interrupted activation and recovery")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as root:
        main(Path(root), Path(sys.argv[1]))
