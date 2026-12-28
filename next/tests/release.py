"""Run against the staged native binary. All keys and installations are disposable."""

from fnmatch import fnmatchcase
import json
import re
import os
import sqlite3
from pathlib import Path
import subprocess
import sys
import tempfile
from unittest.mock import patch
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
import release
import channel


def must_refuse(fn, message):
    try:
        fn()
    except (OSError, ValueError) as error:
        assert message in str(error), error
    else:
        raise AssertionError("Expected refusal: " + message)


def desktop_tags(product):
    workflow = Path(__file__).resolve().parents[2] / ".github/workflows/release.yml"
    if workflow.exists():
        tags = re.search(r"(?m)^    tags:\n((?:      - .+\n)+)", workflow.read_text())
        assert tags
        patterns = [line.split("- ", 1)[1].strip().strip("\"'") for line in tags[1].splitlines()]
        assert any(fnmatchcase("v1.2.3", pattern) for pattern in patterns)
        assert not any(fnmatchcase(product["tag"], pattern) for pattern in patterns)
    assert product["tag"].startswith("desktop-v")


def main(root, binary):
    key, trust = root / "ephemeral", root / "test.pem"
    openssl = lambda *args: subprocess.run(["openssl", *args], check=True, capture_output=True)
    openssl("genpkey", "-algorithm", "Ed25519", "-out", key)
    openssl("pkey", "-in", key, "-pubout", "-out", trust)

    def sign(path):
        sig = Path(str(path) + ".sig")
        meta = root / "release.json"
        with ZipFile(path) as z:
            meta.write_bytes(z.read("release.json"))
        openssl("pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", meta, "-out", sig)
        return sig

    def pack(program, name):
        path = root / (name + ".zip")
        release.build(program, path, "0" * 40)
        return path, sign(path)

    def sign_bytes(path, raw):
        path.write_bytes(raw)
        openssl(
            "pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", path, "-out", str(path) + ".sig"
        )

    def seed(location, prior):
        # Recreate the 0.2.0 on-disk selector, including its historical tag.
        prior_meta = release.identity(prior)
        release.version(prior_meta, installed=True)
        content = release.payload(prior, prior_meta)
        manifest = {
            "product": prior_meta,
            "commit": "1" * 40,
            "files": {k: release.sha(v) for k, v in content.items()},
        }
        directory = location / release.sha(release.dump(manifest))
        for name, body in content.items():
            item = directory / name
            item.parent.mkdir(parents=True, exist_ok=True)
            item.write_bytes(body)
            item.chmod(0o700)
        (location / "current.json").write_bytes(
            release.dump({"release": manifest, "publisher": release.sha(trust.read_bytes())})
        )
        return release.current(location)

    data = root / "workshop"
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
    must_refuse(
        lambda: release.read_package(tampered, signature, trust, "development"), "checksum mismatch"
    )
    must_refuse(
        lambda: release.read_package(real, signature, trust, "stable"), "Wrong release channel"
    )
    assert release.current(dev) == program
    must_refuse(lambda: release.activate(real, signature, trust, "development", dev), "advance")
    meta = release.identity(program)
    desktop_tags(meta)
    for field, value, problem in [
        ("architecture", "other", "Wrong platform"),
        ("tag", "v1.0.0", "tag mismatch"),
        ("version", None, "signed version"),
    ]:
        must_refuse(lambda: release.version({**meta, field: value}), problem)
    altered = root / "changed"
    altered.write_bytes(b"changed")
    altered.replace(program)
    must_refuse(lambda: release.current(dev), "Installed binary changed")
    print(
        "PASS native ZIP reproducibility, real health, tampering, identity, signature and rollback checks"
    )

    if previous := os.environ.get("PP_PREVIOUS_BINARY"):
        old = Path(previous).resolve()
        install = root / "original"
        first = seed(install, old)
        update = lambda: release.activate(real, signature, trust, "development", install, data)
        selector = install / "current.json"
        saved = selector.read_bytes()
        selector.write_bytes(release.dump({**json.loads(saved), "publisher": "0" * 64}))
        must_refuse(
            lambda: release.activate(real, signature, trust, "development", install),
            "Publisher or channel changed",
        )
        selector.write_bytes(saved)
        with release.start(old, ["--data", data, "--listen", "127.0.0.1:0"], 15):
            must_refuse(update, "Candidate stopped")
            assert release.current(install) == first
        with release.installer_lock(install):
            try:
                update()
            except OSError:
                pass
            else:
                raise AssertionError("Second installer ran")
        database = data / "next.sqlite3"
        with sqlite3.connect(database) as db:
            db.execute("PRAGMA user_version=999")
        db.close()
        before = database.read_bytes()
        must_refuse(update, "Candidate stopped")
        assert release.current(install) == first and before == database.read_bytes()
        with sqlite3.connect(database) as db:
            db.execute(f"PRAGMA user_version={release.identity(old)['schema']}")
        db.close()
        before = database.read_bytes()
        must_refuse(
            lambda: release.activate(real, signature, trust, "development", install),
            "stopped workshop",
        )
        with patch.object(release, "healthy", side_effect=ValueError("failed restart")):
            must_refuse(update, "failed restart")
        assert release.current(install) == first
        with patch.object(release.os, "replace", side_effect=OSError("interrupted install")):
            must_refuse(update, "interrupted install")
        assert release.current(install) == first
        release.healthy(first, release.identity(first), root)
        second = update()
        assert first.is_file() and release.current(install) == second
        assert release.identity(second) == meta and database.read_bytes() == before
        copies = list((install / "recovery").glob("*.ppnext"))
        assert len(copies) == 3
        subprocess.run(
            [second, "--data", root / "restored", "--restore", copies[-1]],
            check=True,
            capture_output=True,
            timeout=15,
            env=release.runtime_env(),
        )
        subprocess.run(
            [first, "--data", root / "fallback", "--restore", copies[-1]],
            check=True,
            capture_output=True,
            timeout=15,
            env=release.runtime_env(),
        )
        print(
            "PASS N-1 upgrade, busy writer, concurrent update, future schema, failed restart, interruption, restore"
        )
    else:
        print("SKIP N-1 activation. Set PP_PREVIOUS_BINARY to a previous packaged Next binary.")

    if not os.environ.get("PP_TEST_STABLE") or not os.environ.get("PP_TEST_BETA"):
        print("SKIP channel transport. Supply PP_TEST_STABLE and PP_TEST_BETA builds.")
        return
    for track in ["stable", "beta"]:
        native = Path(os.environ["PP_TEST_" + track.upper()])
        product = release.identity(native)
        desktop_tags(product)
        name = channel.filename(product, release.SYSTEM + "-" + release.ARCH)
        artifact, sig = pack(native, name.removesuffix(".zip"))
        raw = channel.make_index(track, [(artifact, sig)], trust)
        index = root / (track + ".json")
        sign_bytes(index, raw)
        where = root / track
        run = lambda: channel.install(track, trust, where, None, root)
        index.write_bytes(raw + b" ")
        must_refuse(run, "signature rejected")
        for field, value, issue in [
            ("version", "9.9.9", "signed version"),
            ("requireSignedVersion", False, "signed version policy"),
        ]:
            sign_bytes(index, release.dump({**json.loads(raw), field: value}))
            must_refuse(run, issue)
        with patch.object(channel, "fetch", wraps=channel.fetch) as fetch:
            must_refuse(run, "signed version policy")
            assert fetch.call_count == 2
        entry = next(iter(json.loads(raw)["targets"].values()))
        missing = json.loads(raw)
        del missing["version"]
        sign_bytes(index, release.dump(missing))
        must_refuse(run, "signed version")
        must_refuse(lambda: channel.shape(track, [entry, entry]), "Duplicate")
        sign_bytes(index, raw)
        original = artifact.read_bytes()
        for corrupt in (original[:256], b"x" + original[1:]):
            artifact.write_bytes(corrupt)
            must_refuse(run, "Incomplete or changed")
            assert not where.exists()
        artifact.write_bytes(original)
        assert release.identity(run()) == product
        must_refuse(run, "advance")
        if track == "beta":
            must_refuse(
                lambda: channel.install(track, trust, root / "stable", None, root),
                "channel changed",
            )
    print(
        "PASS stable and beta, signed version enforcement, damaged download, duplicate and cross-channel refusal"
    )


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as root:
        main(Path(root), Path(sys.argv[1]))
