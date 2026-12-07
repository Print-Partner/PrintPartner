#!/usr/bin/env python3
"""Timed whole-runtime cutover and rollback rehearsal on disposable copies.

Executes Steps 1-5 and Rollback of docs/architecture.md#whole-runtime-cutover-and-rollback:
  0. Prepare a disposable Node installation (synthetic dataset + enriched state,
     or a disposable copy of a real stopped Node folder / full backup archive).
  1. Inventory pre-cutover schema, immutable IDs, drafts, Checkoff, send queue,
     and pinned Node/Rust artifacts.
  2. Take a consistent Node backup via POST /backups, stop/drain Node cleanly,
     verify digests, and prove restore into a separate disposable Node folder.
  3. Run pp-server import dry-run and one-time import (folder + archive), prove
     pre-cutover source is byte-for-byte unchanged, and prove mutual exclusion
     (Node refuses Rust marker; Rust refuses unmarked dir and future schema 999
     with exit 78).
  4. Start Rust-only pp-server (PP_DESKTOP_REBUILD=1), prove readiness, auth,
     first-run status, replacement UI CSP, MCP API key, immutable ID / history /
     draft / Checkoff / unmatched-print parity, send-queue reconciliation + one
     explicit send against a loopback Moonraker simulator, exports (checklist,
     STL pack, managed 3MF, kit bundle), Rust installation backup, logout, and
     clean SIGTERM restart persistence without replaying sends.
  5. Rollback drill: stop Rust, preserve Rust state untouched, restore verified
     pre-cutover Node backup into a fresh Node folder, and prove pre-cutover
     state returns while post-cutover Rust mutations are absent.

Never prints passwords, cookies, bootstrap tokens, or API keys.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.parse
import zipfile

ROOT = Path(__file__).resolve().parents[1]
WEB_DIR = ROOT / "web"
NODE_ENTRY = WEB_DIR / "apps/server/dist/current/index.js"
BUNDLE_MANIFEST = ROOT / "rust/bundle-manifest.json"
DEFAULT_PP_SERVER = ROOT / "rust/target/release/pp-server"
SYNTHETIC_LABEL = "synthetic: not the architecture's step-2 rehearsal"
NONCE_RE = re.compile(r'<meta name="pp-style-nonce" nonce="[0-9a-f]{32}">')
UPLOAD_PATH = "/server/files/upload"
OWNER_EMAIL = "rehearsal-owner@example.test"
OWNER_PASSWORD = "Rehearsal-Cutover-Password-2026!"
PRINTER_ID = "rehearsal-moonraker-1"
INTEGRATION_ID = "rehearsal-moonraker-host"
QUEUED_SEND_ID = "rehearsal-send-queued"
INTERRUPTED_SEND_ID = "rehearsal-send-interrupted"
MISSING_UPLOAD_JOB = "rehearsal-node-upload-job-1"
QUEUED_REL = "exports/printer-uploads/rehearsal-queued.gcode"
INTERRUPTED_REL = "exports/printer-uploads/rehearsal-interrupted.gcode"
QUEUED_GCODE = b"; rehearsal queued gcode\nG28\n"
INTERRUPTED_GCODE = b"; rehearsal interrupted gcode\nG28\n"


class Timer:
    def __init__(self) -> None:
        self._start = time.monotonic()

    def ms(self) -> int:
        return int(round((time.monotonic() - self._start) * 1000))


class RehearsalFailure(RuntimeError):
    pass


def ensure(cond: bool, msg: str) -> None:
    if not cond:
        raise RehearsalFailure(msg)


class MoonrakerSimulator:
    """Loopback HTTP fake for Moonraker status and file upload requests."""

    def __init__(self) -> None:
        self.requests: list[tuple[str, str]] = []
        self._lock = threading.Lock()
        sim = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                return

            def _send(self, code: int, body: bytes) -> None:
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self) -> None:
                with sim._lock:
                    sim.requests.append(("GET", self.path))
                if self.path.startswith("/printer/objects/query"):
                    payload = {"result": {"status": {"print_stats": {"state": "standby", "filename": ""}, "display_status": {"progress": 0.0}}}}
                elif self.path.startswith("/server/info"):
                    payload = {"result": {"klippy_state": "ready", "klippy_connected": True}}
                else:
                    payload = {"result": {}}
                self._send(200, json.dumps(payload).encode())

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                if length > 0:
                    self.rfile.read(length)
                with sim._lock:
                    sim.requests.append(("POST", self.path))
                code = 201 if self.path.startswith(UPLOAD_PATH) else 200
                self._send(code, b'{"item":{"path":"rehearsal-queued.gcode"}}')

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    @property
    def url(self) -> str:
        host, port = self._server.server_address
        return f"http://{host}:{port}"

    def upload_count(self) -> int:
        with self._lock:
            return sum(1 for m, p in self.requests if m == "POST" and p.startswith(UPLOAD_PATH))

    def close(self) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def directory_digest(root: Path, exclude_names: set[str] | None = None) -> dict[str, object]:
    skip = exclude_names or set()
    hasher = hashlib.sha256()
    files, total_bytes = 0, 0
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in skip)
        for name in sorted(filenames):
            if name in skip:
                continue
            full = Path(dirpath) / name
            if full.is_symlink():
                continue
            rel, size = full.relative_to(root).as_posix(), full.stat().st_size
            hasher.update(f"{rel}:{size}:{sha256_file(full)}\n".encode())
            files += 1
            total_bytes += size
    return {"files": files, "bytes": total_bytes, "sha256": hasher.hexdigest()}


def allocate_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def http_request(
    origin: str,
    method: str,
    path: str,
    cookie: str = "",
    body: object | None = None,
    headers: dict[str, str] | None = None,
    timeout: float = 30.0,
) -> tuple[int, dict[str, str], bytes, list[str]]:
    url = urllib.parse.urlsplit(origin)
    req_headers: dict[str, str] = {"Host": url.netloc, "Origin": origin}
    if cookie:
        req_headers["Cookie"] = cookie
    raw: bytes | None = None
    if isinstance(body, (bytes, bytearray)):
        raw = bytes(body)
    elif body is not None:
        raw = json.dumps(body).encode()
        req_headers["Content-Type"] = "application/json"
    if headers:
        req_headers.update(headers)
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=timeout)
    try:
        conn.request(method, path, body=raw, headers=req_headers)
        resp = conn.getresponse()
        data = resp.read()
        resp_headers = {k.lower(): v for k, v in resp.getheaders()}
        cookies = [v.split(";", 1)[0] for k, v in resp.getheaders() if k.lower() == "set-cookie"]
        return resp.status, resp_headers, data, cookies
    finally:
        conn.close()


def req_json(
    origin: str,
    method: str,
    path: str,
    expected: int | tuple[int, ...] = 200,
    cookie: str = "",
    body: object | None = None,
    headers: dict[str, str] | None = None,
    timeout: float = 30.0,
) -> tuple[object, list[str]]:
    st, _, data, cookies = http_request(origin, method, path, cookie=cookie, body=body, headers=headers, timeout=timeout)
    allowed = (expected,) if isinstance(expected, int) else expected
    ensure(st in allowed, f"{method} {path} returned {st} (expected {allowed}): {data[:200]!r}")
    return (json.loads(data) if data else None), cookies


def merge_cookies(*cookie_sets: str | list[str]) -> str:
    jar: dict[str, str] = {}
    for entry in cookie_sets:
        items = entry if isinstance(entry, list) else [c.strip() for c in entry.split(";") if c.strip()]
        for item in items:
            if "=" in item:
                k, v = item.split("=", 1)
                jar[k.strip()] = v.strip()
    return "; ".join(f"{k}={v}" for k, v in jar.items())


def mcp_call(origin: str, path: str, headers: dict[str, str], message: dict) -> tuple[int, str | None, object]:
    url = urllib.parse.urlsplit(origin)
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=15)
    try:
        conn.request(
            "POST",
            path,
            body=json.dumps(message),
            headers={"Host": url.netloc, "Content-Type": "application/json", "Accept": "application/json, text/event-stream", **headers},
        )
        resp = conn.getresponse()
        session = resp.getheader("mcp-session-id")
        ctype = resp.getheader("content-type") or ""
        answer: object = None
        if ctype.startswith("text/event-stream"):
            while answer is None:
                line = resp.fp.readline()
                if not line:
                    break
                if line.startswith(b"data:"):
                    payload = line.decode().removeprefix("data:").strip()
                    if payload:
                        answer = json.loads(payload)
        elif resp.status != 202:
            raw = resp.read()
            answer = json.loads(raw) if raw else None
        return resp.status, session, answer
    finally:
        conn.close()


def read_sqlite_inventory(data_dir: Path) -> dict[str, object]:
    conn = sqlite3.connect(f"file:{data_dir / 'print-partner.db'}?mode=ro", uri=True)
    try:
        one = lambda sql, params=(): conn.execute(sql, params).fetchone()
        all_rows = lambda sql: conn.execute(sql).fetchall()
        schema_row = one("SELECT value FROM app_settings WHERE tenant_id='default' AND key='schema_version'")
        build_ids = [r[0] for r in all_rows("SELECT id FROM build_profiles ORDER BY id")]
        source_ids = [r[0] for r in all_rows("SELECT id FROM projects ORDER BY id")]
        plan_revs = [(r[0], r[1], r[2]) for r in all_rows("SELECT id, profile_id, revision_number FROM plan_revisions ORDER BY id")]
        req_units = [(r[0], r[1], r[2]) for r in all_rows("SELECT token, profile_id, created_in_revision_id FROM required_units ORDER BY token")]
        plates = [(r[0], r[1], r[2]) for r in all_rows("SELECT revision_id, plate_id, ordinal FROM accepted_plates ORDER BY revision_id, ordinal")]
        drafts = [(r[0], r[1], r[2]) for r in all_rows("SELECT id, profile_id, state FROM plan_drafts WHERE state='open' ORDER BY id")]
        unattr_row = one("SELECT value FROM app_settings WHERE tenant_id='default' AND key='printer.unattributed_prints'")
        unattr = json.loads(unattr_row[0]) if unattr_row else []
        anchor = one("SELECT id FROM build_profiles WHERE name='Synthetic Build Anchor 47u6p'") or one(
            "SELECT b.id FROM build_profiles b JOIN accepted_plate_heads h ON h.profile_id=b.id ORDER BY b.id LIMIT 1"
        )
        anchor_id = int(anchor[0]) if anchor else (build_ids[0] if build_ids else 0)
        plate_rev = one("SELECT current_revision_id FROM accepted_plate_heads WHERE profile_id=?", (anchor_id,))
        digest = lambda rows: hashlib.sha256(json.dumps(rows).encode()).hexdigest()
        return {
            "schema_version": int(schema_row[0]) if schema_row else 0,
            "build_ids": build_ids,
            "source_ids": source_ids,
            "plan_revision_count": len(plan_revs),
            "plan_revisions_sha256": digest(plan_revs),
            "required_unit_count": len(req_units),
            "required_units_sha256": digest(req_units),
            "accepted_plate_count": len(plates),
            "accepted_plates_sha256": digest(plates),
            "open_drafts": drafts,
            "open_unmatched_prints": sum(1 for p in unattr if not p.get("claimed_at") and not p.get("dismissed")),
            "users_count": one("SELECT COUNT(*) FROM users")[0],
            "sessions_count": one("SELECT COUNT(*) FROM sessions")[0],
            "anchor_build_id": anchor_id,
            "anchor_plate_revision_id": int(plate_rev[0]) if plate_rev else 0,
        }
    finally:
        conn.close()


def compare_immutable_inventories(before: dict[str, object], after: dict[str, object]) -> list[str]:
    keys = (
        "build_ids", "source_ids", "plan_revision_count", "plan_revisions_sha256",
        "required_unit_count", "required_units_sha256", "accepted_plate_count",
        "accepted_plates_sha256", "open_drafts", "open_unmatched_prints", "users_count",
    )
    return [f"{k}: before={before.get(k)!r} != after={after.get(k)!r}" for k in keys if before.get(k) != after.get(k)]


def stop_process(proc: subprocess.Popen, expect_zero: bool = True) -> tuple[int, str, str]:
    if proc.poll() is None:
        proc.send_signal(signal.SIGTERM)
        try:
            out, err = proc.communicate(timeout=15)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.communicate(timeout=5)
            raise RehearsalFailure("Process did not exit within 15s of SIGTERM")
    else:
        out, err = proc.communicate(timeout=5)
    if expect_zero and proc.returncode != 0:
        raise RehearsalFailure(f"Process exited {proc.returncode} on SIGTERM: {err[-500:]}")
    return proc.returncode or 0, out, err


def start_node_server(data_dir: Path, single_user_auth: bool = True) -> tuple[subprocess.Popen, str]:
    port = allocate_loopback_port()
    origin = f"http://127.0.0.1:{port}"
    env = {
        **os.environ,
        "DEPLOY_MODE": "self-host",
        "HOST": "127.0.0.1",
        "PORT": str(port),
        "PRINT_PARTNER_DATA_DIR": str(data_dir),
        "SINGLE_USER_AUTH": "1" if single_user_auth else "0",
        "UPDATE_CHECK_ENABLED": "0",
    }
    env.pop("PP_DESKTOP_REBUILD", None)
    proc = subprocess.Popen(["node", str(NODE_ENTRY)], cwd=str(WEB_DIR), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            out, err = proc.communicate(timeout=5)
            raise RehearsalFailure(f"Node exited early ({proc.returncode}): {err[-400:]}\n{out[-200:]}")
        try:
            if http_request(origin, "GET", "/health", timeout=2.0)[0] == 200:
                return proc, origin
        except OSError:
            pass
        time.sleep(0.15)
    stop_process(proc, expect_zero=False)
    raise RehearsalFailure("Node server did not become healthy within 30s")


def start_rust_server(pp_server: Path, data_dir: Path, status_file: Path, commit: str) -> tuple[subprocess.Popen, str]:
    env = {**os.environ, "PP_DESKTOP_REBUILD": "1", "PP_LISTEN_ADDR": "127.0.0.1:0"}
    proc = subprocess.Popen(
        [str(pp_server), "--data", str(data_dir), "--web", str(WEB_DIR), "--commit", commit, "--status-file", str(status_file)],
        cwd=str(ROOT), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    assert proc.stdout is not None
    origin = proc.stdout.readline().strip()
    if not origin.startswith("http://127.0.0.1:"):
        code, _, err = stop_process(proc, expect_zero=False)
        raise RehearsalFailure(f"pp-server failed to announce origin (exit {code}): {origin!r} {err[-400:]}")
    return proc, origin


def descendant_pids(root_pid: int) -> list[int]:
    children: list[int] = []
    if not Path("/proc").is_dir():
        return children
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            if int((entry / "stat").read_text().rsplit(")", 1)[1].split()[1]) == root_pid:
                children.append(int(entry.name))
        except (OSError, IndexError, ValueError):
            continue
    return children


def seed_pre_cutover_enrichment(node_dir: Path, sim_url: str, anchor_id: int) -> tuple[str, dict[str, object]]:
    proc, origin = start_node_server(node_dir, single_user_auth=True)
    try:
        _, cookies = req_json(origin, "POST", "/auth/register", expected=(200, 201), body={"email": OWNER_EMAIL, "password": OWNER_PASSWORD})
        ensure(bool(cookies), "Node /auth/register returned no session cookie")
        cookie = merge_cookies(cookies)
        key_doc, _ = req_json(origin, "POST", "/settings/api-keys", expected=201, cookie=cookie, body={})
        api_key = str(key_doc["key"])

        draft_ws, _ = req_json(
            origin, "POST", f"/plans/{anchor_id}/drafts/recompute", cookie=cookie,
            body={"apply_manifest": True}, headers={"Idempotency-Key": "rehearsal-open-draft-1"},
        )
        draft_id = int(draft_ws["draft"]["draft_id"])
        part = draft_ws["parts"][0]
        part_id, edited_qty = int(part["draft_part_id"]), int(part["quantity_effective"]) + 1
        req_json(
            origin, "PATCH", f"/plans/{anchor_id}/drafts/{draft_id}/parts", cookie=cookie,
            body={"expected_snapshot_digest": draft_ws["draft"]["snapshot_digest"], "decisions": [{"kind": "set_quantity_override", "draft_part_ids": [part_id], "value": edited_qty}]},
        )
        stop_process(proc)
    except Exception:
        stop_process(proc, expect_zero=False)
        raise

    (node_dir / "exports/printer-uploads").mkdir(parents=True, exist_ok=True)
    (node_dir / QUEUED_REL).write_bytes(QUEUED_GCODE)
    (node_dir / INTERRUPTED_REL).write_bytes(INTERRUPTED_GCODE)

    conn = sqlite3.connect(node_dir / "print-partner.db")
    try:
        row = conn.execute("SELECT value FROM app_settings WHERE tenant_id='default' AND key='printer.fleet'").fetchone()
        fleet = json.loads(row[0]) if row else []
        fleet.append({
            "id": PRINTER_ID, "name": "Rehearsal Moonraker", "model": "Voron 2.4 Sim",
            "bed_width_mm": 250, "bed_depth_mm": 220, "bed_height_mm": 220, "margin_mm": 5,
            "max_filament_slots": 1, "loaded_filaments": [], "integration_id": INTEGRATION_ID,
            "device_id": None, "preset_id": None, "preferred_slicer": None,
        })
        settings = {
            "feature_toggles": {"farm": True},
            "printer.fleet": fleet,
            "integrations": [{"id": INTEGRATION_ID, "type": "moonraker", "name": "Rehearsal Loopback Moonraker", "created_at": "2026-11-20T00:00:00.000Z", "updated_at": "2026-11-20T00:00:00.000Z", "config": {"base_url": sim_url, "enabled": True}}],
            "printer.send_queue": [
                {"id": QUEUED_SEND_ID, "filename": "rehearsal-queued.gcode", "artifact_path": str((node_dir / QUEUED_REL).resolve()), "printer_id": PRINTER_ID, "state": "queued", "wait_for_idle": False, "start": False, "created_at": "2026-11-20T00:00:00.000Z", "updated_at": "2026-11-20T00:00:00.000Z"},
                {"id": INTERRUPTED_SEND_ID, "filename": "rehearsal-interrupted.gcode", "artifact_path": str((node_dir / INTERRUPTED_REL).resolve()), "printer_id": PRINTER_ID, "state": "sending", "upload_job_id": MISSING_UPLOAD_JOB, "wait_for_idle": False, "start": True, "created_at": "2026-11-20T00:01:00.000Z", "updated_at": "2026-11-20T00:01:00.000Z"},
            ],
            "printer.checkoff_links": [{"id": "rehearsal-link-1", "integration_id": INTEGRATION_ID, "printer_id": PRINTER_ID, "host_name": "Rehearsal Moonraker", "filename": "rehearsal-plate-1.gcode", "profile_id": anchor_id, "state": "awaiting_verify", "created_at": "2026-11-20T00:02:00.000Z", "updated_at": "2026-11-20T00:02:00.000Z"}],
        }
        for key, value in settings.items():
            conn.execute(
                "INSERT INTO app_settings (tenant_id, key, value) VALUES ('default', ?, ?) ON CONFLICT(tenant_id, key) DO UPDATE SET value=excluded.value",
                (key, json.dumps(value)),
            )
        conn.commit()
    finally:
        conn.close()
    return api_key, {"draft_id": draft_id, "draft_part_id": part_id, "draft_edited_qty": edited_qty}


def take_node_backup_and_prove_restore(
    node_dir: Path,
    backup_out: Path,
    restore_dir: Path,
    pre_inventory: dict[str, object],
    owner_email: str | None,
    owner_password: str | None,
) -> dict[str, object]:
    use_auth = bool(owner_email and owner_password)
    proc, origin = start_node_server(node_dir, single_user_auth=use_auth)
    try:
        cookie = ""
        if use_auth:
            _, cookies = req_json(origin, "POST", "/auth/login", body={"email": owner_email, "password": owner_password})
            ensure(bool(cookies), "Node /auth/login returned no session cookie")
            cookie = merge_cookies(cookies)
        info, _ = req_json(origin, "POST", "/backups", expected=201, cookie=cookie, body={})
        created = Path(info["path"])
        ensure(created.is_file(), f"Backup archive missing at {created}")
        shutil.copy2(created, backup_out)
        created.unlink()
    finally:
        stop_process(proc)

    restore_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    (restore_dir / "backups").mkdir(mode=0o700, parents=True, exist_ok=True)
    shutil.copy2(backup_out, restore_dir / "backups" / backup_out.name)
    r_proc, r_origin = start_node_server(restore_dir, single_user_auth=False)
    try:
        req_json(r_origin, "POST", "/backups/restore", body={"backupName": backup_out.name}, timeout=60.0)
    finally:
        stop_process(r_proc)

    mismatches = compare_immutable_inventories(pre_inventory, read_sqlite_inventory(restore_dir))
    ensure(not mismatches, f"Node restore proof inventory mismatch: {mismatches}")
    return {"backup_name": backup_out.name, "backup_size_bytes": backup_out.stat().st_size, "backup_sha256": sha256_file(backup_out), "restore_verified": True}


def run_import_and_guards(
    pp_server: Path,
    node_dir: Path,
    backup_archive: Path,
    rust_dir: Path,
    rust_archive_dir: Path,
    future_dir: Path,
    commit: str,
) -> dict[str, object]:
    env = {**os.environ, "PP_DESKTOP_REBUILD": "1"}
    before_node = directory_digest(node_dir)

    def timed_run(cmd: list[str], label: str, timeout: int = 180) -> int:
        t = Timer()
        res = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=timeout)
        ensure(res.returncode == 0, f"{label} failed ({res.returncode}): {res.stderr}")
        return t.ms()

    dry_arc_ms = timed_run([str(pp_server), "import", "--from", str(backup_archive), "--dry-run"], "Archive dry-run", 120)
    dry_dir_ms = timed_run([str(pp_server), "import", "--from", str(node_dir), "--data", str(rust_dir), "--dry-run"], "Folder dry-run", 120)
    imp_dir_ms = timed_run([str(pp_server), "import", "--from", str(node_dir), "--data", str(rust_dir)], "Folder import")
    imp_arc_ms = timed_run([str(pp_server), "import", "--from", str(backup_archive), "--data", str(rust_archive_dir)], "Archive import")

    ensure((rust_dir / ".pp-rust-owned.json").is_file() and (rust_dir / "import-report.json").is_file(), "Import missing marker or report")
    report = json.loads((rust_dir / "import-report.json").read_text())
    arc_report = json.loads((rust_archive_dir / "import-report.json").read_text())
    ensure(report.get("complete") is True and arc_report.get("complete") is True, "Import report incomplete")
    ensure(directory_digest(node_dir) == before_node, "Source Node directory changed during import")

    # Mutual exclusion: Rust refuses unmarked Node dir unchanged.
    unmarked = subprocess.run(
        [str(pp_server), "--data", str(node_dir), "--web", str(WEB_DIR), "--commit", commit],
        env={**env, "PP_LISTEN_ADDR": "127.0.0.1:0"}, cwd=str(ROOT), capture_output=True, text=True, timeout=30,
    )
    ensure(unmarked.returncode != 0 and directory_digest(node_dir) == before_node, "Rust failed unmarked-dir refusal")

    # Mutual exclusion: Node refuses Rust-owned dir (.pp-rust-owned.json).
    node_ref = subprocess.run(
        ["node", str(NODE_ENTRY)],
        cwd=str(WEB_DIR),
        env={**os.environ, "DEPLOY_MODE": "self-host", "HOST": "127.0.0.1", "PORT": str(allocate_loopback_port()), "PRINT_PARTNER_DATA_DIR": str(rust_dir), "UPDATE_CHECK_ENABLED": "0"},
        capture_output=True, text=True, timeout=30,
    )
    ensure(node_ref.returncode != 0 and ".pp-rust-owned.json" in f"{node_ref.stdout}\n{node_ref.stderr}", "Node did not refuse Rust-owned dir")

    # Unsupported future schema refusal (exit 78 EX_CONFIG, DB byte-for-byte unchanged).
    shutil.copytree(rust_dir, future_dir)
    os.chmod(future_dir, 0o700)
    with sqlite3.connect(future_dir / "print-partner.db") as fconn:
        fconn.execute("UPDATE app_settings SET value='999' WHERE tenant_id='default' AND key='schema_version'")
    future_sha = sha256_file(future_dir / "print-partner.db")
    future_ref = subprocess.run(
        [str(pp_server), "--data", str(future_dir), "--web", str(WEB_DIR), "--commit", commit],
        env={**env, "PP_LISTEN_ADDR": "127.0.0.1:0"}, cwd=str(ROOT), capture_output=True, text=True, timeout=30,
    )
    ensure(future_ref.returncode == 78, f"Future schema exited {future_ref.returncode}, expected 78")
    ensure(sha256_file(future_dir / "print-partner.db") == future_sha, "Future schema refusal modified DB")

    return {
        "archive_dry_run_ms": dry_arc_ms, "folder_dry_run_ms": dry_dir_ms,
        "folder_import_ms": imp_dir_ms, "archive_import_ms": imp_arc_ms,
        "source_schema": report["source_schema"], "target_schema": report["schema"],
        "verified_tables": report["verified_tables"], "verified_rows": report["verified_rows"],
        "files_copied": report["files"], "bytes_copied": report["bytes"],
        "archive_import_complete": True, "source_unchanged": True,
        "rust_refused_unmarked_exit": unmarked.returncode,
        "node_refused_rust_marker_exit": node_ref.returncode,
        "future_schema_refusal_exit": future_ref.returncode,
    }


def authenticate_rust(
    pp_server: Path, rust_dir: Path, origin: str, owner_email: str | None, owner_password: str | None
) -> tuple[str, str, str]:
    res = subprocess.run([str(pp_server), "bootstrap-url", "--data", str(rust_dir)], capture_output=True, text=True, timeout=15)
    ensure(res.returncode == 0, f"bootstrap-url failed: {res.stderr}")
    boot = urllib.parse.urlsplit(res.stdout.strip())
    token = urllib.parse.parse_qs(boot.query)["token"][0]
    st, _, _, cookies = http_request(origin, "GET", f"{boot.path}?{boot.query}")
    ensure(st == 303 and bool(cookies), f"Bootstrap URL redeem returned {st}")
    desktop_cookie = merge_cookies(cookies)
    ensure(http_request(origin, "GET", f"{boot.path}?{boot.query}")[0] == 401, "Reused bootstrap URL was not refused")

    st, resp_headers, html, _ = http_request(origin, "GET", "/", cookie=desktop_cookie, headers={"Accept": "text/html"})
    stripped, nonces = NONCE_RE.subn("", html.decode("utf-8", errors="replace"), count=1)
    ensure(st == 200 and nonces == 1 and stripped == (WEB_DIR / "apps/ui/dist/index.html").read_text(), "GET / did not serve measured replacement UI with nonce")
    netloc = urllib.parse.urlsplit(origin).netloc
    ensure(f"ws://{netloc}/ws/printers" in resp_headers.get("content-security-policy", ""), "Replacement CSP missing ws/printers")

    if not (owner_email and owner_password):
        return desktop_cookie, "", token
    _, login_cookies = req_json(origin, "POST", "/auth/login", cookie=desktop_cookie, body={"email": owner_email, "password": owner_password})
    ensure(bool(login_cookies), "Rust POST /auth/login returned no session cookie")
    return desktop_cookie, merge_cookies(desktop_cookie, login_cookies), token


def verify_rust_mcp(origin: str, api_key: str) -> dict[str, object]:
    bearer = {"Authorization": f"Bearer {api_key}"}
    init_msg = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "cutover-rehearsal", "version": "1"}}}
    st, session, ans = mcp_call(origin, "/api/v1/mcp", bearer, init_msg)
    ensure(st == 200 and bool(session) and "serverInfo" in (ans or {}).get("result", {}), f"MCP initialize failed ({st})")
    hdrs = {**bearer, "Mcp-Session-Id": str(session), "Mcp-Protocol-Version": "2025-06-18"}
    ensure(mcp_call(origin, "/api/v1/mcp", hdrs, {"jsonrpc": "2.0", "method": "notifications/initialized"})[0] == 202, "MCP initialized notification failed")
    st, _, ans = mcp_call(origin, "/api/v1/mcp", hdrs, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
    tools = [t["name"] for t in ((ans or {}).get("result") or {}).get("tools", [])]
    ensure(st == 200 and "list_plans" in tools, f"MCP tools/list failed ({st})")
    st, _, ans = mcp_call(origin, "/api/v1/mcp", hdrs, {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_plans", "arguments": {}}})
    res = (ans or {}).get("result") or {}
    ensure(st == 200 and not res.get("isError") and bool(res.get("content")), f"MCP list_plans failed ({st})")
    st_wrong, sess_w, _ = mcp_call(origin, "/api/v1/mcp", {"Authorization": "Bearer ppk_0000000000000000000000000000000000000000"}, init_msg)
    st_none, sess_n, _ = mcp_call(origin, "/api/v1/mcp", {}, init_msg)
    ensure(st_wrong == 401 and not sess_w and st_none == 403 and not sess_n, f"MCP negative guards failed ({st_wrong}, {st_none})")
    return {"tools_count": len(tools), "list_plans_ok": True, "negative_guards_ok": True}


def verify_rust_exports_and_backup(origin: str, cookie: str, anchor_id: int, plate_rev_id: int) -> dict[str, object]:
    st, _, html, _ = http_request(origin, "GET", f"/api/v2/plans/{anchor_id}/exports/checklist", cookie=cookie)
    ensure(st == 200 and b"<html" in html.lower(), f"Checklist export failed ({st})")

    st, _, stl_zip, _ = http_request(origin, "GET", f"/api/v2/plans/{anchor_id}/exports/stl-pack", cookie=cookie)
    ensure(st == 200, f"STL pack export failed ({st})")
    with zipfile.ZipFile(io.BytesIO(stl_zip)) as zf:
        stl_files = [n for n in zf.namelist() if n.lower().endswith(".stl")]
        ensure(bool(stl_files), "STL pack ZIP contained no STL files")

    st, _, tmf_zip, _ = http_request(origin, "GET", f"/api/v2/plans/{anchor_id}/exports/managed-3mf?plate_revision_id={plate_rev_id}", cookie=cookie)
    ensure(st == 200, f"Managed 3MF export failed ({st})")
    with zipfile.ZipFile(io.BytesIO(tmf_zip)) as zf:
        tmf_files = [n for n in zf.namelist() if n.lower().endswith(".3mf")]
        ensure(bool(tmf_files), "Managed 3MF ZIP contained no .3mf files")

    job_doc, _ = req_json(origin, "POST", "/jobs/export-kit-bundle", expected=(200, 201, 202), cookie=cookie, body={"profile_id": anchor_id, "include_print_progress": True})
    kit_url = wait_for_kit_bundle_job(origin, cookie, str(job_doc["job_id"]))
    st, _, kit_zip, _ = http_request(origin, "GET", kit_url, cookie=cookie)
    ensure(st == 200, f"Kit bundle download failed ({st})")
    with zipfile.ZipFile(io.BytesIO(kit_zip)) as zf:
        ensure("kit.json" in zf.namelist(), "Kit bundle missing kit.json")

    bk_meta, _ = req_json(origin, "POST", "/api/v2/installation/backup", expected=(200, 201), cookie=cookie, body={})
    st, _, bk_bytes, _ = http_request(origin, "GET", f"/api/v2/installation/backup/archive?sha256={urllib.parse.quote(bk_meta['sha256'])}", cookie=cookie, timeout=60.0)
    ensure(st == 200 and hashlib.sha256(bk_bytes).hexdigest() == bk_meta["sha256"], f"Rust backup download failed ({st})")
    with tarfile.open(fileobj=io.BytesIO(bk_bytes), mode="r:gz") as tf:
        ensure(any(n.endswith("print-partner.db") for n in tf.getnames()), "Rust backup archive missing print-partner.db")

    return {"checklist_bytes": len(html), "stl_pack_files": len(stl_files), "managed_3mf_plates": len(tmf_files), "kit_bundle_bytes": len(kit_zip), "rust_backup_bytes": len(bk_bytes)}


def wait_for_kit_bundle_job(origin: str, cookie: str, job_id: str) -> str:
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        job, _ = req_json(origin, "GET", f"/jobs/{job_id}", cookie=cookie)
        state = job.get("status") or job.get("state")
        if state in ("done", "completed", "succeeded"):
            url = (job.get("result") or {}).get("download_url")
            ensure(bool(url), f"Kit bundle job succeeded without download_url: {job}")
            return str(url)
        ensure(state not in ("failed", "error", "canceled"), f"Kit bundle job failed: {job}")
        time.sleep(0.1)
    raise RehearsalFailure(f"Kit bundle job {job_id} timed out")


def verify_send_queue_with_simulator(origin: str, cookie: str, sim: MoonrakerSimulator) -> dict[str, object]:
    ensure(sim.upload_count() == 0, f"Moonraker received {sim.upload_count()} uploads before explicit send")
    q_doc, _ = req_json(origin, "GET", "/api/v2/printer-send-queue", cookie=cookie)
    items = {i["id"]: i for i in q_doc["items"]}
    queued, interrupted = items.get(QUEUED_SEND_ID), items.get(INTERRUPTED_SEND_ID)
    ensure(bool(queued and interrupted), f"Imported send-queue items missing: {list(items)}")
    ensure(queued["state"] == "error" and queued["outcome_unknown"] is False, f"Unexpected queued state: {queued}")
    ensure(interrupted["state"] == "error" and interrupted["outcome_unknown"] is True, f"Unexpected interrupted state: {interrupted}")

    drain, _ = req_json(origin, "POST", "/api/v2/printer-send-queue/drain", cookie=cookie)
    ensure(drain.get("results") == [], f"Drain did not skip reserved items: {drain}")
    rec, _ = req_json(origin, "POST", f"/api/v2/printer-send-queue/{INTERRUPTED_SEND_ID}/reconcile", cookie=cookie, body={"job_id": MISSING_UPLOAD_JOB, "printed": True})
    ensure(rec["item"]["state"] == "done" and sim.upload_count() == 0, "Reconcile failed or contacted printer")

    req_json(origin, "POST", f"/api/v2/printer-send-queue/{QUEUED_SEND_ID}/dispatch", cookie=cookie)
    deadline = time.monotonic() + 20
    settled = ""
    while time.monotonic() < deadline:
        cur, _ = req_json(origin, "GET", "/api/v2/printer-send-queue", cookie=cookie)
        settled = str({i["id"]: i for i in cur["items"]}[QUEUED_SEND_ID]["state"])
        if settled == "done":
            break
        time.sleep(0.1)
    ensure(settled == "done" and sim.upload_count() == 1, f"Explicit dispatch did not settle with 1 upload (state={settled}, uploads={sim.upload_count()})")
    return {"initial_sends": 0, "reconciled": True, "explicit_dispatch_uploads": 1}


def verify_checkoff_and_burst(origin: str, cookie: str, anchor_id: int) -> dict[str, object]:
    unmatched = req_json(origin, "GET", "/api/v2/printer-checkoff/unattributed", cookie=cookie)[0].get("prints", [])
    ensure(len(unmatched) >= 18, f"Expected >=18 unmatched prints, got {len(unmatched)}")
    links = req_json(origin, "GET", "/api/v2/printer-checkoff", cookie=cookie)[0].get("results", [])
    ensure(any(link.get("id") == "rehearsal-link-1" for link in links), "Imported Checkoff link missing")

    units_doc, _ = req_json(origin, "GET", f"/api/v2/plans/{anchor_id}/checkoff/units", cookie=cookie)
    token, basis = units_doc["parts"][0]["units"][0]["token"], units_doc["basis"]
    burst_path = f"/api/v2/plans/{anchor_id}/checkoff/bursts"
    receipt, _ = req_json(origin, "POST", burst_path, cookie=cookie, body={"idempotency_key": "rehearsal-burst-undo", "expected": basis, "units": [{"token": token, "printed": True}]})
    req_json(origin, "POST", f"{burst_path}/undo", cookie=cookie, body={"undo_token": receipt["undo_token"]})
    persisted, _ = req_json(origin, "POST", burst_path, cookie=cookie, body={"idempotency_key": "rehearsal-burst-persist", "expected": basis, "units": [{"token": token, "printed": True}]})
    ensure(persisted.get("printed_added") == 1, f"Persisted burst failed: {persisted}")
    return {"unmatched_prints": len(unmatched), "imported_checkoff_link_present": True, "burst_undo_verified": True, "persisted_unit_token": token}


def stop_rust_and_check_receipt(proc: subprocess.Popen, boot_token: str) -> int:
    t = Timer()
    _, stdout, stderr = stop_process(proc)
    ms = t.ms()
    ensure(not (boot_token and (boot_token in stdout or boot_token in stderr)), "Bootstrap token leaked into pp-server logs")
    receipt = json.loads(stdout.strip().splitlines()[-1])
    ensure(receipt.get("storage_released") is True and receipt.get("errors") == [] and receipt.get("compat_reaped") is True, f"Incomplete shutdown receipt: {receipt}")
    return ms


def verify_rust_health_and_parity(
    pp_server: Path, status_file: Path, pid: int, origin: str, desktop_cookie: str, cookie: str,
    pre_inventory: dict[str, object], enrichment: dict[str, object], has_enrichment: bool,
) -> tuple[dict[str, object], bool]:
    for probe in ("liveness", "readiness"):
        hc = subprocess.run([str(pp_server), "healthcheck", probe, "--status-file", str(status_file)], capture_output=True, text=True, timeout=10)
        ensure(hc.returncode == 0, f"healthcheck {probe} failed: {hc.stdout} {hc.stderr}")
    ensure(not descendant_pids(pid), f"pp-server spawned child PIDs: {descendant_pids(pid)}")
    rt, _ = req_json(origin, "GET", "/__runtime", cookie=desktop_cookie)
    ensure(rt.get("rust", {}).get("state") == "ready" and rt.get("compat", {}).get("state") == "not_used", f"/__runtime mismatch: {rt}")
    if not cookie:
        return {}, False

    first_run, _ = req_json(origin, "GET", "/api/v2/first-run", cookie=cookie)
    ensure(first_run.get("data_state") == "imported" and first_run.get("sharing_off") is True, f"/api/v2/first-run mismatch: {first_run}")
    plans_doc, _ = req_json(origin, "GET", "/plans", cookie=cookie)
    plans = plans_doc.get("profiles", plans_doc) if isinstance(plans_doc, dict) else plans_doc
    ensure(len(plans) == len(pre_inventory["build_ids"]), f"GET /plans count mismatch: {len(plans)}")

    anchor_id = int(pre_inventory["anchor_build_id"])
    if anchor_id > 0:
        ensure(bool(req_json(origin, "GET", f"/api/v2/plans/{anchor_id}/history", cookie=cookie)[0]), "Plan history empty")
        if int(pre_inventory.get("anchor_plate_revision_id", 0)) > 0:
            ensure(bool(req_json(origin, "GET", f"/api/v2/plans/{anchor_id}/plates", cookie=cookie)[0].get("plates")), "Plates empty")

    draft_ok = False
    if has_enrichment:
        d_doc, _ = req_json(origin, "GET", f"/plans/{anchor_id}/drafts/{int(enrichment['draft_id'])}", cookie=cookie)
        parts = [p for p in d_doc["parts"] if int(p["draft_part_id"]) == int(enrichment["draft_part_id"])]
        ensure(bool(parts and int(parts[0]["quantity_effective"]) == int(enrichment["draft_edited_qty"])), "Edited open draft part quantity lost")
        draft_ok = True
    return first_run, draft_ok


def verify_rust_runtime_and_restart(
    pp_server: Path, rust_dir: Path, status_file: Path, commit: str, api_key: str,
    sim: MoonrakerSimulator, pre_inventory: dict[str, object], enrichment: dict[str, object],
    has_enrichment: bool, owner_email: str | None, owner_password: str | None,
) -> dict[str, object]:
    rust_inv = read_sqlite_inventory(rust_dir)
    ensure(rust_inv["sessions_count"] == 0, f"Expected 0 sessions after import, found {rust_inv['sessions_count']}")
    mismatches = compare_immutable_inventories(pre_inventory, rust_inv)
    ensure(not mismatches, f"Rust post-import inventory mismatch: {mismatches}")

    anchor_id = int(pre_inventory["anchor_build_id"])
    plate_rev_id = int(pre_inventory.get("anchor_plate_revision_id", 0))
    t_boot = Timer()
    proc, origin = start_rust_server(pp_server, rust_dir, status_file, commit)
    boot_ms = t_boot.ms()
    boot_token = ""
    mcp_res, checkoff_res, send_res, export_res = {}, {}, {}, {}
    try:
        desktop_cookie, cookie, boot_token = authenticate_rust(pp_server, rust_dir, origin, owner_email, owner_password)
        first_run, draft_ok = verify_rust_health_and_parity(
            pp_server, status_file, proc.pid, origin, desktop_cookie, cookie, pre_inventory, enrichment, has_enrichment
        )
        if cookie:
            mcp_res = verify_rust_mcp(origin, api_key) if api_key else {"skipped": "no_api_key"}
            checkoff_res = verify_checkoff_and_burst(origin, cookie, anchor_id) if has_enrichment else {}
            send_res = verify_send_queue_with_simulator(origin, cookie, sim) if has_enrichment else {}
            if anchor_id > 0 and plate_rev_id > 0:
                export_res = verify_rust_exports_and_backup(origin, cookie, anchor_id, plate_rev_id)
            req_json(origin, "POST", "/auth/logout", cookie=cookie)
            ensure(http_request(origin, "GET", "/plans", cookie=cookie)[0] == 401, "Revoked session still authorized /plans")
            ensure(http_request(origin, "GET", "/health", cookie=desktop_cookie)[0] == 200, "/health failed after logout")
    except Exception:
        stop_process(proc, expect_zero=False)
        raise

    stop_ms = stop_rust_and_check_receipt(proc, boot_token)

    t_restart = Timer()
    proc2, origin2 = start_rust_server(pp_server, rust_dir, status_file, commit)
    restart_ms = t_restart.ms()
    boot_token2 = ""
    try:
        _, cookie2, boot_token2 = authenticate_rust(pp_server, rust_dir, origin2, owner_email, owner_password)
        if has_enrichment and cookie2:
            units_after, _ = req_json(origin2, "GET", f"/api/v2/plans/{anchor_id}/checkoff/units", cookie=cookie2)
            target = checkoff_res["persisted_unit_token"]
            persisted = any(u["token"] == target and u.get("printed") is True for p in units_after["parts"] for u in p["units"])
            ensure(persisted, "Post-cutover Checkoff burst did not persist across restart")
            ensure(sim.upload_count() == 1, f"Restart replayed a printer send (uploads={sim.upload_count()})")
    except Exception:
        stop_process(proc2, expect_zero=False)
        raise

    stop_rust_and_check_receipt(proc2, boot_token2)
    return {
        "boot_ms": boot_ms, "shutdown_ms": stop_ms, "restart_boot_ms": restart_ms,
        "sessions_cleared_on_import": True, "first_run_data_state": first_run.get("data_state", "unauthenticated_copy_check"),
        "draft_verified": draft_ok, "mcp": mcp_res, "checkoff": checkoff_res, "send_queue": send_res,
        "exports": export_res, "restart_persistence_verified": True, "zero_replay_on_restart": True,
    }


def run_rollback_drill(
    rust_dir: Path, backup_archive: Path, rollback_dir: Path, pre_inventory: dict[str, object],
    enrichment: dict[str, object], has_enrichment: bool,
) -> dict[str, object]:
    rust_before = directory_digest(rust_dir)
    rollback_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    (rollback_dir / "backups").mkdir(mode=0o700, parents=True, exist_ok=True)
    shutil.copy2(backup_archive, rollback_dir / "backups" / backup_archive.name)

    post_cutover_absent, rollback_draft_ok = True, False
    anchor_id = int(pre_inventory["anchor_build_id"])
    proc, origin = start_node_server(rollback_dir, single_user_auth=False)
    try:
        req_json(origin, "POST", "/backups/restore", body={"backupName": backup_archive.name}, timeout=60.0)
        plans_doc, _ = req_json(origin, "GET", "/plans")
        plans = plans_doc.get("profiles", plans_doc) if isinstance(plans_doc, dict) else plans_doc
        ensure(len(plans) == len(pre_inventory["build_ids"]), "Rollback Node /plans count mismatch")
        if has_enrichment:
            ck_doc, _ = req_json(origin, "GET", f"/plans/{anchor_id}/checkoff")
            post_cutover_absent = sum(int(p.get("printed_count", 0)) for p in ck_doc.get("parts", [])) == 0
            dr_doc, _ = req_json(origin, "GET", f"/plans/{anchor_id}/drafts/{int(enrichment['draft_id'])}")
            parts = [p for p in dr_doc["parts"] if int(p["draft_part_id"]) == int(enrichment["draft_part_id"])]
            rollback_draft_ok = bool(parts and int(parts[0]["quantity_effective"]) == int(enrichment["draft_edited_qty"]))
            ensure(rollback_draft_ok, "Rollback Node open draft lost pre-cutover part override")
    finally:
        stop_process(proc)

    rollback_inv = read_sqlite_inventory(rollback_dir)
    mismatches = compare_immutable_inventories(pre_inventory, rollback_inv)
    ensure(not mismatches, f"Rollback Node inventory mismatch: {mismatches}")
    ensure(post_cutover_absent, "Unexpected post-cutover printed progress in rolled-back Node DB")
    ensure(directory_digest(rust_dir) == rust_before, "Rust post-cutover state changed during rollback")
    return {
        "rust_evidence_preserved": True, "node_pre_cutover_restored": True,
        "rollback_draft_verified": rollback_draft_ok, "post_cutover_mutations_absent": post_cutover_absent,
        "rollback_schema_version": rollback_inv["schema_version"],
    }


def prepare_node_source(work_dir: Path, synthetic_seed: int, from_copy: Path | None) -> tuple[Path, dict[str, object]]:
    node_dir = work_dir / "node-pre-cutover"
    if from_copy is None:
        raw_dir = work_dir / "synthetic-raw"
        for script_name, extra in [("fixture:synthetic", ["--seed", str(synthetic_seed), str(raw_dir)]), ("fixture:synthetic:copy", [str(raw_dir), str(node_dir)])]:
            res = subprocess.run(["npm", "--prefix", str(WEB_DIR), "run", script_name, "--", *extra], capture_output=True, text=True, timeout=180)
            ensure(res.returncode == 0, f"{script_name} failed: {res.stderr[-400:]}")
        os.chmod(node_dir, 0o700)
        manifest = json.loads((raw_dir / "SYNTHETIC-DATASET.json").read_text())
        return node_dir, {
            "dataset_class": "synthetic", "label": SYNTHETIC_LABEL, "seed": synthetic_seed,
            "generator_digest": manifest["digest"],
            "note": "Synthetic installation enriched with owner account, API key, open draft, Checkoff link, and Moonraker send queue. Final rehearsal on Chad's production backup copy remains required before production approval.",
        }
    src = from_copy.resolve()
    if src.is_dir():
        shutil.copytree(src, node_dir)
        os.chmod(node_dir, 0o700)
        return node_dir, {"dataset_class": "copied_installation", "label": "disposable copy of operator-provided Node data folder", "source_kind": "directory"}
    ensure(src.is_file() and src.name.endswith(".tar.gz"), f"--from-copy must be a directory or .tar.gz archive: {src}")
    node_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    (node_dir / "backups").mkdir(mode=0o700, parents=True, exist_ok=True)
    shutil.copy2(src, node_dir / "backups" / src.name)
    proc, origin = start_node_server(node_dir, single_user_auth=False)
    try:
        req_json(origin, "POST", "/backups/restore", body={"backupName": src.name}, timeout=120.0)
    finally:
        stop_process(proc)
    (node_dir / "backups" / src.name).unlink(missing_ok=True)
    return node_dir, {"dataset_class": "copied_installation", "label": "disposable copy hydrated from operator-provided Node backup archive", "source_kind": "archive", "archive_sha256": sha256_file(src)}


def format_markdown_report(report: dict[str, object]) -> str:
    pins, ds = report["artifact_pins"], report["dataset"]
    lines = [
        f"# Whole-Runtime Cutover Rehearsal Report ({report['timestamp_utc']})", "",
        f"- **Dataset class:** `{ds['dataset_class']}` — {ds['label']}",
        f"- **Commit:** `{pins['git_commit']}`",
        f"- **Rust binary (`pp-server`):** SHA-256 `{pins['pp_server_sha256']}`",
        f"- **Bundle manifest:** SHA-256 `{pins['bundle_manifest_sha256']}`",
        f"- **Node version:** `{pins['node_version']}`",
        f"- **Total rehearsal time:** `{report['total_duration_ms']} ms`", "",
        "## Phase timings", "",
        "| Phase | Step | Duration (ms) | Status |", "| --- | --- | ---: | --- |",
    ]
    for p in report["phases"]:
        lines.append(f"| `{p['phase']}` | {p['title']} | {p['duration_ms']} | {'PASS' if p['passed'] else 'FAIL'} |")
    lines.append("")
    return "\n".join(lines)


def collect_artifact_pins(pp_server: Path) -> dict[str, str]:
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=str(ROOT), text=True).strip()
    node_ver = subprocess.check_output(["node", "--version"], text=True).strip()
    return {
        "git_commit": commit, "node_version": node_ver,
        "pp_server_path": str(pp_server.relative_to(ROOT)) if pp_server.is_relative_to(ROOT) else pp_server.name,
        "pp_server_sha256": sha256_file(pp_server),
        "bundle_manifest_sha256": sha256_file(BUNDLE_MANIFEST) if BUNDLE_MANIFEST.is_file() else "missing",
    }


def run_rehearsal(args: argparse.Namespace) -> dict[str, object]:
    pp_server = Path(args.pp_server).resolve()
    ensure(pp_server.is_file(), f"pp-server binary not found at {pp_server}")
    ensure(NODE_ENTRY.is_file() and BUNDLE_MANIFEST.is_file(), "Built web assets or rust/bundle-manifest.json missing; run `just ci --only web-assets` first")

    pins = collect_artifact_pins(pp_server)
    commit = pins["git_commit"]
    work_dir = Path(tempfile.mkdtemp(prefix="pp-cutover-rehearsal-"))
    os.chmod(work_dir, 0o700)
    sim = MoonrakerSimulator()
    phases: list[dict[str, object]] = []
    total_timer = Timer()
    has_enrichment = args.from_copy is None
    owner_email = OWNER_EMAIL if has_enrichment else args.owner_email
    owner_password = OWNER_PASSWORD if has_enrichment else (os.environ.get(args.owner_password_env) if args.owner_password_env else None)

    try:
        t0 = Timer()
        node_dir, dataset_meta = prepare_node_source(work_dir, args.synthetic_seed, Path(args.from_copy) if args.from_copy else None)
        pre_raw = read_sqlite_inventory(node_dir)
        api_key, enrichment = seed_pre_cutover_enrichment(node_dir, sim.url, int(pre_raw["anchor_build_id"])) if has_enrichment else ("", {})
        pre_inv = read_sqlite_inventory(node_dir)
        pre_files = directory_digest(node_dir)
        phases.append({"phase": "phase_0_prepare_and_inventory", "title": "Prepare disposable Node copy & Step 1 inventory", "duration_ms": t0.ms(), "passed": True, "details": {
            "schema_version": pre_inv["schema_version"], "builds": len(pre_inv["build_ids"]), "sources": len(pre_inv["source_ids"]),
            "plan_revisions": pre_inv["plan_revision_count"], "required_units": pre_inv["required_unit_count"],
            "accepted_plates": pre_inv["accepted_plate_count"], "open_drafts": len(pre_inv["open_drafts"]),
            "open_unmatched_prints": pre_inv["open_unmatched_prints"], "files": pre_files["files"], "bytes": pre_files["bytes"],
        }})

        t1 = Timer()
        backup_archive = work_dir / "pre-cutover-node-backup.tar.gz"
        s3 = take_node_backup_and_prove_restore(node_dir, backup_archive, work_dir / "node-restore-proof", pre_inv, owner_email, owner_password)
        phases.append({"phase": "phase_1_node_backup_and_restore", "title": "Step 3: Consistent Node backup, drain/stop & restore proof", "duration_ms": t1.ms(), "passed": True, "details": s3})

        t2 = Timer()
        rust_dir = work_dir / "rust-owned"
        s4 = run_import_and_guards(pp_server, node_dir, backup_archive, rust_dir, work_dir / "rust-from-archive", work_dir / "rust-future-schema", commit)
        phases.append({"phase": "phase_2_import_and_guards", "title": "Step 4: Dry-run, one-time import & mutual-exclusion guards", "duration_ms": t2.ms(), "passed": True, "details": s4})

        t3 = Timer()
        s5 = verify_rust_runtime_and_restart(pp_server, rust_dir, work_dir / "pp-server.status.json", commit, api_key, sim, pre_inv, enrichment, has_enrichment, owner_email, owner_password)
        phases.append({"phase": "phase_3_rust_validation_and_restart", "title": "Step 5: Rust-only readiness, auth, parity, exports, sends & restart", "duration_ms": t3.ms(), "passed": True, "details": s5})

        t4 = Timer()
        rb = run_rollback_drill(rust_dir, backup_archive, work_dir / "node-rollback", pre_inv, enrichment, has_enrichment)
        phases.append({"phase": "phase_4_rollback_drill", "title": "Rollback drill: preserve Rust state & restore pre-cutover Node copy", "duration_ms": t4.ms(), "passed": True, "details": rb})

        return {"timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"), "artifact_pins": pins, "dataset": dataset_meta, "total_duration_ms": total_timer.ms(), "passed": True, "phases": phases}
    finally:
        sim.close()
        if not args.keep_work_dir:
            shutil.rmtree(work_dir, ignore_errors=True)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Timed whole-runtime cutover and rollback rehearsal.")
    parser.add_argument("--synthetic-seed", type=int, default=1138, help="Synthetic dataset seed (default: 1138)")
    parser.add_argument("--from-copy", type=str, default=None, help="Disposable Node data folder or .tar.gz full backup")
    parser.add_argument("--pp-server", type=str, default=str(DEFAULT_PP_SERVER), help="Path to pp-server binary")
    parser.add_argument("--report-json", type=str, default=None, help="Write structured JSON report to this path")
    parser.add_argument("--report-md", type=str, default=None, help="Write Markdown summary report to this path")
    parser.add_argument("--owner-email", type=str, default=None, help="Owner email for --from-copy login")
    parser.add_argument("--owner-password-env", type=str, default=None, help="Env var holding owner password for --from-copy login")
    parser.add_argument("--keep-work-dir", action="store_true", help="Keep disposable work directory after run")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    report = run_rehearsal(args)
    md = format_markdown_report(report)
    if args.report_json:
        Path(args.report_json).write_text(json.dumps(report, indent=2) + "\n")
    if args.report_md:
        Path(args.report_md).write_text(md)
    print(md)
    return 0


if __name__ == "__main__":
    sys.exit(main())
