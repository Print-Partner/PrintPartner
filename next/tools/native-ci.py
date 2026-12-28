"""Build the Next native release rehearsal on the platform used for testing."""

import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
from zipfile import ZipFile

import release
from notices import inventory

PRIOR = "073081840bb4d1dc2f66ba487ebe89002a3267d9"
HERE = Path(__file__).resolve().parents[1]
EXE = "printpartner-next.exe" if os.name == "nt" else "printpartner-next"


def run(*args, cwd=HERE, **kwargs):
    subprocess.run(args, check=True, cwd=cwd, **kwargs)


def read(*args):
    return subprocess.check_output(args, cwd=HERE).decode().strip()


def build(src, target, out, flavor):
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), PP_RELEASE_CHANNEL=flavor)
    run("cargo", "build", "--locked", "--release", "--bin", "printpartner-next", cwd=src, env=env)
    folder = out / flavor
    folder.mkdir()
    return Path(shutil.copy2(target / "release" / EXE, folder))


def main(work):
    commit = read("git", "rev-parse", "HEAD")
    target = work / "target"
    out = Path(sys.argv[1]).resolve()
    out.mkdir()
    if os.name == "nt":
        os.environ["RUSTFLAGS"] = "-C target-feature=+crt-static"
        os.environ.pop("STATIC_VCRUNTIME", None)
    os.environ["CARGO_TARGET_DIR"] = str(target)
    old = work / "previous"
    tree = work / "previous.tar"
    run("git", "-C", "..", "archive", PRIOR + ":next", "-o", tree)
    with tarfile.open(tree) as archive:
        archive.extractall(old, filter="data")
    previous = build(old, target, work, "prior")
    run("cargo", "fmt", "--all", "--", "--check")
    run("cargo", "clippy", "--all-targets", "--locked", "--", "-D", "warnings")
    run("cargo", "test", "--all-targets", "--locked")
    stable = build(HERE, target, work, "stable")
    beta = build(HERE, target, work, "beta.1")
    program = build(HERE, target, work, "development")
    identity = release.identity(program)
    release.version(identity)
    host = read("rustc", "-vV")
    release.check("host: " + identity["architecture"] + "-" in host, "Expected native architecture")
    if os.name == "nt":
        tools = Path(os.environ["ProgramFiles"]) / "Microsoft Visual Studio"
        bins = sorted(tools.glob("*/*/VC/Tools/MSVC/*/bin/Hostx64/x64/dumpbin.exe"))
        deps = read(shutil.which("dumpbin") or bins[-1], "/dependents", program)
        (out / "dependencies.txt").write_text(deps)
        release.check(
            all(dll not in deps.upper() for dll in ("VCRUNTIME", "MSVCP", "UCRTBASE")),
            "Unexpected dynamic VC runtime",
        )
    env = dict(
        os.environ,
        PP_PREVIOUS_BINARY=str(previous),
        PP_TEST_STABLE=str(stable),
        PP_TEST_BETA=str(beta),
    )
    run(sys.executable, "-B", "tests/release.py", program, env=env)
    if sys.platform == "darwin":
        run("bash", "tools/macos.sh", program, out, "--unsigned")
        (package,) = out.glob("*.zip")
    else:
        package = out / (
            "PrintPartner-" + identity["tag"] + "-" + release.SYSTEM + "-" + release.ARCH + ".zip"
        )
        meta = release.build(program, package, commit)
        (out / "release.json").write_bytes(release.dump(meta))
    with ZipFile(package) as z:
        release.check(
            set(z.namelist()) == {release.executable(), release.extra_file(), "release.json"},
            "Unexpected file in the shipping archive",
        )
        release.check(
            z.read(release.executable()) == program.read_bytes(),
            "Archive changed the tested binary",
        )
    triple = next(
        line.removeprefix("host: ") for line in host.splitlines() if line.startswith("host: ")
    )
    inventory(triple, out)
    proof = dict(
        source=commit,
        prior=PRIOR,
        product=identity,
        rustc=host,
        cargo=read("cargo", "-V"),
        os=platform.platform(),
        python=platform.python_version(),
        openssl=read("openssl", "version"),
        sha256={p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(out.iterdir())},
    )
    (out / "provenance.json").write_text(json.dumps(proof, indent=2) + "\n")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        main(Path(tmp).resolve())
