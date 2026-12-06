#![cfg(feature = "desktop_rebuild")]

use pp_services::handoff::{
    DispatchSpec, HandoffError as E, LocalHandoffStore, StageRequest, sha256_hex as sha_hex,
    validate_dispatch_args,
};
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use zip::{ZipWriter, write::SimpleFileOptions};

struct Plate {
    bytes: Vec<u8>,
    sha: String,
}

impl Plate {
    fn new(label: &str) -> Self {
        let mut buf = Cursor::new(Vec::new());
        let mut zw = ZipWriter::new(&mut buf);
        let o = SimpleFileOptions::default();
        zw.start_file("[Content_Types].xml", o).expect("h");
        zw.write_all(
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>",
        )
        .expect("t");
        zw.start_file("3D/3dmodel.model", o).expect("m");
        zw.write_all(format!("<model><!-- {label} --></model>").as_bytes())
            .expect("m");
        zw.finish().expect("f");
        let bytes = buf.into_inner();
        let sha = sha_hex(&bytes);
        Self { bytes, sha }
    }
    fn req<'a>(&'a self, inst: &'a str, b: i64, r: i64, o: u32) -> StageRequest<'a> {
        mk(inst, b, r, o, &self.sha, &self.bytes)
    }
}

fn mk<'a>(inst: &'a str, b: i64, r: i64, o: u32, sha: &'a str, buf: &'a [u8]) -> StageRequest<'a> {
    StageRequest {
        instance_id: inst,
        build_id: b,
        plate_revision_id: r,
        plate_ordinal: o,
        expected_sha256: sha,
        bytes: buf,
    }
}

fn env() -> (TempDir, PathBuf, LocalHandoffStore) {
    let tmp = TempDir::new().expect("tmp");
    let (root, apps) = (tmp.path().join("h"), tmp.path().join("a"));
    fs::create_dir(&apps).expect("apps");
    (tmp, apps, LocalHandoffStore::open(&root).expect("open"))
}

fn priv_f(path: &Path, body: &[u8], _mode: u32) {
    fs::write(path, body).expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(_mode)).expect("chmod");
    }
}

fn exe(dir: &Path, name: &str, body: &str, mode: u32) -> PathBuf {
    let p = dir.join(name);
    priv_f(&p, body.as_bytes(), mode);
    p
}

fn d_err(s: &LocalHandoffStore, r: &StageRequest<'_>, bin: PathBuf, root: &Path) -> E {
    s.stage_and_dispatch(r, &DispatchSpec::new(bin, vec![root.to_path_buf()]), None)
        .unwrap_err()
}

fn bad(s: &LocalHandoffStore, i: &str, b: i64, r: i64, o: u32, h: &str, d: &[u8]) -> E {
    s.stage_managed_plate(&mk(i, b, r, o, h, d)).unwrap_err()
}

#[test]
fn ticket_t_45_handoff_stages_verifies_hash_and_is_idempotent() {
    let (_tmp, _a, s) = env();
    let (p1, p2) = (Plate::new("plate-1"), Plate::new("different"));
    let r1 = p1.req("orca", 1, 2, 1);
    let staged = s.stage_managed_plate(&r1).expect("stage");
    let suf = format!("staged/orca/profile-1/revision-2/plate-1-{}.3mf", p1.sha);
    assert!(staged.ends_with(&suf) && fs::read(&staged).expect("r") == p1.bytes);
    assert_eq!(s.stage_managed_plate(&r1).expect("idemp"), staged);

    let (h1, b1, bh) = (&p1.sha, &p1.bytes, sha_hex(b"bad"));
    let miss = E::HashMismatch {
        expected: p2.sha.clone(),
        actual: h1.clone(),
    };
    let f = |i, b, r, o, h: &str, d: &[u8]| bad(&s, i, b, r, o, h, d);
    assert_eq!(f("orca", 1, 2, 1, &p2.sha, &p2.bytes), E::StagingConflict);
    assert_eq!(f("orca", 1, 2, 1, &p2.sha, b1), miss);
    assert_eq!(f("orca", 1, 2, 2, &bh, b"bad"), E::InvalidArtifact);
    assert_eq!(f("Bad_Id", 1, 2, 1, h1, b1), E::InvalidInstanceId);
    assert_eq!(f("-orca", 1, 2, 1, h1, b1), E::InvalidInstanceId);
    assert_eq!(f("con", 1, 2, 1, h1, b1), E::InvalidInstanceId);
    assert_eq!(f("orca", 0, 2, 1, h1, b1), E::InvalidBuildId);
    assert_eq!(f("orca", 1, 0, 1, h1, b1), E::InvalidRevisionId);
    assert_eq!(f("orca", 1, 2, 0, h1, b1), E::InvalidOrdinal);
    assert_eq!(f("orca", 1, 2, 1, "short", b1), E::InvalidSha256);
}

#[test]
fn ticket_t_45_handoff_detects_tampered_staged_file_and_bad_arg_paths() {
    let (_tmp, _a, s) = env();
    let (p, evil) = (Plate::new("tamper"), Plate::new("evil"));
    let r = p.req("bambu", 3, 4, 1);
    let staged = s.stage_managed_plate(&r).expect("stage");
    fs::write(&staged, &evil.bytes).expect("overwrite");
    let got = s.stage_managed_plate(&r).unwrap_err();
    assert_eq!(
        got,
        E::HashMismatch {
            expected: p.sha,
            actual: evil.sha
        }
    );
    let va = |raw| validate_dispatch_args(Path::new(raw), &[]).unwrap_err();
    assert_eq!(va("/tmp/a.gcode"), E::Non3mfArg);
    assert_eq!(va("/tmp/../a.3mf"), E::TraversalArg);
    assert_eq!(va("-flag.3mf"), E::LeadingDashArg);
    assert_eq!(va("a\nb.3mf"), E::ControlCharArg);
}

#[cfg(unix)]
#[test]
fn ticket_t_45_handoff_rejects_symlinks_and_unsafe_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let (tmp, apps, s) = env();
    let p = Plate::new("perms");
    let r = p.req("orca", 1, 1, 1);
    let decoys = tmp.path().join("decoys");
    fs::create_dir(&decoys).expect("decoys");
    symlink(&decoys, tmp.path().join("h/staged/orca")).expect("sym");
    assert_eq!(s.stage_managed_plate(&r), Err(E::SymlinkOrReparse));

    let s2 = LocalHandoffStore::open(tmp.path().join("h2")).expect("open2");
    let ok = s2.stage_managed_plate(&r).expect("stage");
    fs::set_permissions(&ok, fs::Permissions::from_mode(0o644)).expect("chmod");
    assert_eq!(s2.stage_managed_plate(&r), Err(E::UnsafePermissions));
    fs::set_permissions(&ok, fs::Permissions::from_mode(0o600)).expect("restore");
    let st_dir = tmp.path().join("h2/staged");
    fs::set_permissions(&st_dir, fs::Permissions::from_mode(0o755)).expect("ch");
    assert_eq!(s2.stage_managed_plate(&r), Err(E::UnsafePermissions));
    fs::set_permissions(&st_dir, fs::Permissions::from_mode(0o700)).expect("ch");

    let link_exe = apps.join("OrcaSlicer");
    symlink("/bin/sh", &link_exe).expect("sym");
    assert_eq!(d_err(&s2, &r, link_exe, &apps), E::SymlinkOrReparse);
}

#[cfg(unix)]
#[test]
fn ticket_t_45_handoff_dispatches_mock_slicer_clears_env_and_persists_history() {
    let (tmp, apps, s) = env();
    let log = tmp.path().join("inv.log");
    let d = log.display();
    let body = format!(
        "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$#\" \"$1\" \"${{CARGO_MANIFEST_DIR:-unset}}\" >> \"{d}\"\n"
    );
    let spec = DispatchSpec::new(exe(&apps, "OrcaSlicer", &body, 0o750), vec![apps]);
    let p = Plate::new("dispatch");
    let r = p.req("orca", 10, 20, 1);
    let first = s.stage_and_dispatch(&r, &spec, None).expect("run");
    assert!(!first.already_delivered);
    let want = format!("1|{}|unset\n", first.record.staged_path.display());
    assert_eq!(fs::read_to_string(&log).expect("log"), want);

    let reopened = LocalHandoffStore::open(tmp.path().join("h")).expect("reopen");
    assert_eq!(reopened.load_history_records().expect("hist").len(), 1);
    let replay = reopened
        .stage_and_dispatch(&r, &spec, None)
        .expect("replay");
    assert!(replay.already_delivered && replay.record == first.record);
    assert_eq!(fs::read_to_string(&log).expect("unchanged"), want);
}

#[test]
fn ticket_t_45_handoff_blocks_shells_non_allowlisted_and_outside_root() {
    let (tmp, apps, s) = env();
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).expect("outside");
    let p = Plate::new("allowlist");
    let r = p.req("orca", 1, 2, 1);
    let out = exe(&outside, "OrcaSlicer", "#!/bin/sh\nexit 0\n", 0o750);
    let (r1, r2) = (apps.join("../a/OrcaSlicer"), PathBuf::from("OrcaSlicer"));
    assert_eq!(d_err(&s, &r, out, &apps), E::OutsideRoot);
    assert_eq!(d_err(&s, &r, r1, &apps), E::OutsideRoot);
    assert_eq!(d_err(&s, &r, r2, &apps), E::InvalidExecutablePath);

    for bad_s in [
        "sh",
        "bash",
        "osascript",
        "cmd.exe",
        "powershell.exe",
        "runner.sh",
    ] {
        let mut spec = DispatchSpec::new(exe(&apps, bad_s, "echo hi\n", 0o750), vec![apps.clone()]);
        spec.extra_allowed_names.push(bad_s.to_owned());
        assert_eq!(
            s.stage_and_dispatch(&r, &spec, None),
            Err(E::ShellForbidden)
        );
    }
    let evil = exe(&apps, "EvilTool", "#!/bin/sh\nexit 0\n", 0o750);
    assert_eq!(d_err(&s, &r, evil, &apps), E::NotAllowlisted);
    #[cfg(unix)]
    {
        let ne = exe(&apps, "OrcaSlicer", "#!/bin/sh\nexit 0\n", 0o640);
        let ww = exe(&apps, "BambuStudio", "#!/bin/sh\nexit 0\n", 0o777);
        assert_eq!(d_err(&s, &r, ne, &apps), E::NotExecutable);
        assert_eq!(d_err(&s, &r, ww, &apps), E::UnsafePermissions);
    }
}

#[test]
fn ticket_t_45_handoff_rejects_argument_injection_and_print_flags() {
    let (tmp, apps, s) = env();
    let bin = exe(
        &apps,
        if cfg!(windows) {
            "OrcaSlicer.exe"
        } else {
            "OrcaSlicer"
        },
        "#!/bin/sh\nexit 99\n",
        0o750,
    );
    let p = Plate::new("args");
    let r = p.req("orca", 5, 6, 1);
    let chk = |arg: &str, want: E| {
        let mut sp = DispatchSpec::new(bin.clone(), vec![apps.clone()]);
        sp.extra_args.push(arg.to_owned());
        assert_eq!(s.stage_and_dispatch(&r, &sp, None), Err(want));
    };
    chk("--print", E::ForbiddenActionFlag);
    chk("--slice", E::ForbiddenActionFlag);
    chk("--send", E::ForbiddenActionFlag);
    chk("--upload", E::ForbiddenActionFlag);
    chk("--gcode=out.gcode", E::ForbiddenActionFlag);
    chk("-x", E::LeadingDashArg);
    chk("--unknown", E::LeadingDashArg);
    chk("second.3mf", E::ExtraArgsNotAllowed);
    chk("../escape.3mf", E::TraversalArg);
    chk("bad\narg", E::ControlCharArg);
    assert!(!tmp.path().join("h/history.json").exists());
}

#[cfg(unix)]
#[test]
fn ticket_t_45_handoff_detects_pre_exec_executable_and_staged_replacement() {
    let (tmp, apps, s) = env();
    let marker = tmp.path().join("pwned");
    let orig = exe(&apps, "OrcaSlicer", "#!/bin/sh\nexit 0\n", 0o750);
    let p = Plate::new("toctou");
    let r = p.req("orca", 7, 8, 1);
    let spec = DispatchSpec::new(orig.clone(), vec![apps]);
    let swap = format!("#!/bin/sh\ntouch \"{}\"\nexit 0\n", marker.display());
    let hook = || {
        let rep = orig.with_file_name(".new-orca");
        priv_f(&rep, swap.as_bytes(), 0o750);
        fs::rename(&rep, &orig).expect("swap");
    };
    let e1 = s.stage_and_dispatch(&r, &spec, Some(&hook)).unwrap_err();
    assert!(matches!(e1, E::ExecutableReplaced { .. }));
    assert!(!marker.exists() && !tmp.path().join("h/history.json").exists());

    let s2 = LocalHandoffStore::open(tmp.path().join("h2")).expect("open2");
    let apps2 = tmp.path().join("a2");
    fs::create_dir(&apps2).expect("apps2");
    let bin2 = exe(&apps2, "BambuStudio", "#!/bin/sh\nexit 0\n", 0o750);
    let staged_copy = s2.stage_managed_plate(&r).expect("prestage");
    let hook2 = || fs::write(&staged_copy, b"tampered").expect("tamper");
    let e2 = s2
        .stage_and_dispatch(&r, &DispatchSpec::new(bin2, vec![apps2]), Some(&hook2))
        .unwrap_err();
    assert!(matches!(e2, E::HashMismatch { .. }));
}

#[test]
fn ticket_t_45_handoff_handles_nonzero_exit_missing_exe_and_corrupt_history() {
    let (tmp, apps, s) = env();
    let p = Plate::new("errors");
    let r = p.req("orca", 9, 10, 1);
    let m_bin = if cfg!(windows) {
        "OrcaSlicer.exe"
    } else {
        "OrcaSlicer"
    };
    let miss = apps.join(m_bin);
    let me = d_err(&s, &r, miss, &apps);
    assert!(matches!(me, E::Io(_, std::io::ErrorKind::NotFound)));

    #[cfg(unix)]
    {
        let bin = exe(&apps, "OrcaSlicer", "#!/bin/sh\nexit 17\n", 0o750);
        let spec = DispatchSpec::new(bin, vec![apps.clone()]);
        let e1 = s.stage_and_dispatch(&r, &spec, None).unwrap_err();
        assert_eq!(e1, E::NonZeroExit(Some(17)));
        assert!(!tmp.path().join("h/history.json").exists());
        exe(&apps, "OrcaSlicer", "#!/bin/sh\nexit 0\n", 0o750);
        let ok = s.stage_and_dispatch(&r, &spec, None).expect("r");
        assert!(!ok.already_delivered);

        let r_bad = tmp.path().join("bad_h");
        let bad = LocalHandoffStore::open(&r_bad).expect("open bad");
        let hpath = r_bad.join("history.json");
        priv_f(&hpath, b"{corrupt", 0o600);
        let e2 = bad.stage_and_dispatch(&r, &spec, None).unwrap_err();
        assert_eq!(e2, E::HistoryCorrupt);
        assert_eq!(fs::read(&hpath).expect("read"), b"{corrupt");
    }
}
