use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::ZipArchive;

const HISTORY_VERSION: u32 = 1;
const MAX_ZIP_ENTRIES: usize = 4096;
const MAX_ZIP_UNCOMPRESSED: u64 = 256 * 1024 * 1024;
const WINDOWS_RESERVED: &str = "con prn aux nul com0 com1 com2 com3 com4 com5 com6 com7 com8 com9 lpt0 lpt1 lpt2 lpt3 lpt4 lpt5 lpt6 lpt7 lpt8 lpt9";
const SHELL_DENYLIST: &str = "sh bash zsh dash ksh csh tcsh fish ash cmd cmd.exe powershell powershell.exe pwsh pwsh.exe osascript wscript wscript.exe cscript cscript.exe mshta mshta.exe env sudo doas su python python3 perl ruby node open";
const SCRIPT_EXTS: &str = ".sh .bat .cmd .ps1 .vbs .js .py .rb .pl .command .scpt";
const FORBIDDEN_FLAGS: &str =
    "--print --slice --send --upload --auto-print --auto-slice --gcode --export-gcode";
const SAFE_ENV_KEYS: &str = "HOME USERPROFILE LOCALAPPDATA APPDATA TMPDIR TEMP TMP PATH LANG LC_ALL DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR XDG_CONFIG_HOME XDG_DATA_HOME DBUS_SESSION_BUS_ADDRESS SYSTEMROOT WINDIR";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffError {
    InvalidBuildId,
    InvalidRevisionId,
    InvalidOrdinal,
    InvalidInstanceId,
    InvalidSha256,
    InvalidArtifact,
    HashMismatch { expected: String, actual: String },
    StagingConflict,
    SymlinkOrReparse,
    OutsideRoot,
    NotRegularFile,
    NotDirectory,
    UnsafePermissions,
    InvalidExecutablePath,
    ShellForbidden,
    NotAllowlisted,
    NotExecutable,
    ExecutableReplaced { expected: String, actual: String },
    LeadingDashArg,
    ForbiddenActionFlag,
    ExtraArgsNotAllowed,
    ControlCharArg,
    TraversalArg,
    Non3mfArg,
    DispatchIo(io::ErrorKind),
    NonZeroExit(Option<i32>),
    HistoryCorrupt,
    Io(&'static str, io::ErrorKind),
}

type E = HandoffError;

fn io_e(op: &'static str) -> impl Fn(io::Error) -> E {
    move |e| E::Io(op, e.kind())
}

impl fmt::Display for HandoffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBuildId => f.write_str("build_id must be positive"),
            Self::InvalidRevisionId => f.write_str("plate_revision_id must be positive"),
            Self::InvalidOrdinal => f.write_str("plate_ordinal must be positive"),
            Self::InvalidInstanceId => f.write_str("invalid slicer instance_id"),
            Self::InvalidSha256 => f.write_str("expected_sha256 must be 64 hex chars"),
            Self::InvalidArtifact => f.write_str("artifact bytes are not a valid 3MF archive"),
            Self::HashMismatch { expected, actual } => {
                write!(f, "3MF sha256 mismatch: expected {expected}, got {actual}")
            }
            Self::StagingConflict => f.write_str("staging conflict for plate revision/ordinal"),
            Self::SymlinkOrReparse => f.write_str("symlink or reparse point is forbidden"),
            Self::OutsideRoot => f.write_str("path escapes allowed root"),
            Self::NotRegularFile => f.write_str("path is not a regular file"),
            Self::NotDirectory => f.write_str("path is not a directory"),
            Self::UnsafePermissions => f.write_str("unsafe filesystem permissions"),
            Self::InvalidExecutablePath => f.write_str("invalid slicer executable path"),
            Self::ShellForbidden => f.write_str("shell or interpreter executable forbidden"),
            Self::NotAllowlisted => f.write_str("executable name is not allowlisted"),
            Self::NotExecutable => f.write_str("executable lacks execute permission"),
            Self::ExecutableReplaced { expected, actual } => {
                write!(
                    f,
                    "executable changed pre-exec: expected {expected}, got {actual}"
                )
            }
            Self::LeadingDashArg => f.write_str("argument must not start with '-'"),
            Self::ForbiddenActionFlag => f.write_str("print/slice action flags are forbidden"),
            Self::ExtraArgsNotAllowed => f.write_str("extra slicer arguments are not allowed"),
            Self::ControlCharArg => f.write_str("argument contains control characters"),
            Self::TraversalArg => f.write_str("argument contains path traversal"),
            Self::Non3mfArg => f.write_str("staged argument must have .3mf extension"),
            Self::DispatchIo(kind) => write!(f, "slicer spawn I/O failure ({kind:?})"),
            Self::NonZeroExit(code) => write!(f, "slicer exited non-zero ({code:?})"),
            Self::HistoryCorrupt => f.write_str("handoff history is corrupt or unsupported"),
            Self::Io(op, kind) => write!(f, "handoff I/O error at {op} ({kind:?})"),
        }
    }
}

impl std::error::Error for HandoffError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchSpec {
    pub executable: PathBuf,
    pub allowed_roots: Vec<PathBuf>,
    pub extra_allowed_names: Vec<String>,
    pub extra_args: Vec<String>,
}

impl DispatchSpec {
    pub fn new(executable: PathBuf, allowed_roots: Vec<PathBuf>) -> Self {
        Self {
            executable,
            allowed_roots,
            extra_allowed_names: Vec::new(),
            extra_args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StageRequest<'a> {
    pub instance_id: &'a str,
    pub build_id: i64,
    pub plate_revision_id: i64,
    pub plate_ordinal: u32,
    pub expected_sha256: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRecord {
    pub instance_id: String,
    pub build_id: i64,
    pub plate_revision_id: i64,
    pub plate_ordinal: u32,
    pub sha256: String,
    pub staged_path: PathBuf,
    pub executable_path: PathBuf,
    pub executable_sha256: String,
    pub dispatched_at_ms: u128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffOutcome {
    pub record: HandoffRecord,
    pub already_delivered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HistoryFile {
    version: u32,
    records: BTreeMap<String, HandoffRecord>,
}

#[derive(Debug, Clone)]
pub struct LocalHandoffStore {
    root: PathBuf,
}

impl LocalHandoffStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, HandoffError> {
        let root = root.as_ref().to_path_buf();
        if root.as_os_str().is_empty() {
            return Err(E::NotDirectory);
        }
        ensure_dir_chain(&root, &["staged"])?;
        Ok(Self { root })
    }

    pub fn stage_managed_plate(&self, req: &StageRequest<'_>) -> Result<PathBuf, HandoffError> {
        let expected = validate_stage_request(req)?;
        let actual = sha256_hex(req.bytes);
        if actual != expected {
            return Err(E::HashMismatch { expected, actual });
        }
        validate_3mf_bytes(req.bytes)?;
        let subs = [
            "staged",
            req.instance_id,
            &format!("profile-{}", req.build_id),
            &format!("revision-{}", req.plate_revision_id),
        ];
        let rev_dir = ensure_dir_chain(&self.root, &subs)?;
        check_existing_ordinal_conflict(&rev_dir, req.plate_ordinal, &actual)?;

        let target = rev_dir.join(format!("plate-{}-{actual}.3mf", req.plate_ordinal));
        match fs::symlink_metadata(&target) {
            Ok(_) => {
                verify_file_hash(&target, &actual)?;
                return Ok(target);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(io_e("target_lstat")(err)),
        }
        publish_private_file(&rev_dir, ".stage-", &target, req.bytes, false)?;
        verify_file_hash(&target, &actual)?;
        Ok(target)
    }

    pub fn stage_and_dispatch(
        &self,
        req: &StageRequest<'_>,
        spec: &DispatchSpec,
        pre_exec_hook: Option<&dyn Fn()>,
    ) -> Result<HandoffOutcome, HandoffError> {
        let expected = validate_stage_request(req)?;
        let key = format!(
            "{}:{}:{}:{}",
            req.instance_id, req.build_id, req.plate_revision_id, req.plate_ordinal
        );
        if let Some(existing) = self.load_history()?.records.get(&key) {
            return self.replay_existing(existing, &expected);
        }

        let staged_path = self.stage_managed_plate(req)?;
        let staged_arg = validate_dispatch_args(&staged_path, &spec.extra_args)?;
        let (exe_tok, exe_sha) = verify_executable(spec, true)?;
        if let Some(hook) = pre_exec_hook {
            hook();
        }
        let (pre_tok, pre_sha) = verify_executable(spec, false)?;
        if pre_tok != exe_tok || pre_sha != exe_sha {
            let expected = format!("{exe_tok}:{exe_sha}");
            let actual = format!("{pre_tok}:{pre_sha}");
            return Err(E::ExecutableReplaced { expected, actual });
        }
        verify_file_hash(&staged_path, &expected)?;
        spawn_direct(&spec.executable, &staged_arg)?;

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let record = HandoffRecord {
            instance_id: req.instance_id.to_owned(),
            build_id: req.build_id,
            plate_revision_id: req.plate_revision_id,
            plate_ordinal: req.plate_ordinal,
            sha256: expected,
            staged_path,
            executable_path: spec.executable.clone(),
            executable_sha256: pre_sha,
            dispatched_at_ms: ts,
        };
        self.commit_history_record(&key, &record)?;
        Ok(HandoffOutcome {
            record,
            already_delivered: false,
        })
    }

    pub fn load_history_records(&self) -> Result<Vec<HandoffRecord>, HandoffError> {
        Ok(self.load_history()?.records.into_values().collect())
    }

    fn replay_existing(&self, rec: &HandoffRecord, sha: &str) -> Result<HandoffOutcome, E> {
        if rec.sha256 != sha {
            return Err(E::StagingConflict);
        }
        let prof = format!("profile-{}", rec.build_id);
        let rev = format!("revision-{}", rec.plate_revision_id);
        let want = self
            .root
            .join("staged")
            .join(&rec.instance_id)
            .join(prof)
            .join(rev)
            .join(format!("plate-{}-{sha}.3mf", rec.plate_ordinal));
        if rec.staged_path != want {
            return Err(E::OutsideRoot);
        }
        check_path_chain_safe(&self.root, &rec.staged_path, true, false)?;
        verify_file_hash(&rec.staged_path, sha)?;
        Ok(HandoffOutcome {
            record: rec.clone(),
            already_delivered: true,
        })
    }

    fn load_history(&self) -> Result<HistoryFile, HandoffError> {
        check_dir_meta(
            &fs::symlink_metadata(&self.root).map_err(io_e("dir_stat"))?,
            true,
        )?;
        let path = self.root.join("history.json");
        if let Err(err) = fs::symlink_metadata(&path) {
            if err.kind() == io::ErrorKind::NotFound {
                return Ok(HistoryFile {
                    version: HISTORY_VERSION,
                    records: BTreeMap::new(),
                });
            }
            return Err(io_e("history_stat")(err));
        }
        let mut raw = Vec::new();
        open_nofollow_read(&path, true)?
            .read_to_end(&mut raw)
            .map_err(io_e("history_read"))?;
        let parsed: HistoryFile = serde_json::from_slice(&raw).map_err(|_| E::HistoryCorrupt)?;
        (parsed.version == HISTORY_VERSION)
            .then_some(parsed)
            .ok_or(E::HistoryCorrupt)
    }

    fn commit_history_record(&self, key: &str, record: &HandoffRecord) -> Result<(), HandoffError> {
        let mut history = self.load_history()?;
        history.records.insert(key.to_owned(), record.clone());
        let encoded = serde_json::to_vec_pretty(&history).map_err(|_| E::HistoryCorrupt)?;
        publish_private_file(
            &self.root,
            ".history-",
            &self.root.join("history.json"),
            &encoded,
            true,
        )
    }
}

fn ensure_dir_chain(root: &Path, subs: &[&str]) -> Result<PathBuf, HandoffError> {
    ensure_private_dir(root)?;
    let mut cur = root.to_path_buf();
    for s in subs {
        cur.push(s);
        ensure_private_dir(&cur)?;
    }
    Ok(cur)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn validate_dispatch_args(staged_path: &Path, extra_args: &[String]) -> Result<String, E> {
    let check = |s: &str, p: &Path, extra: bool| -> Result<(), E> {
        if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(E::ControlCharArg);
        }
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(E::TraversalArg);
        }
        if s.starts_with('-') {
            let low = s.to_ascii_lowercase();
            let forb = extra
                && FORBIDDEN_FLAGS
                    .split(' ')
                    .any(|f| low == f || low.starts_with(&format!("{f}=")));
            return Err(if forb {
                E::ForbiddenActionFlag
            } else {
                E::LeadingDashArg
            });
        }
        Ok(())
    };
    if let Some(extra) = extra_args.first() {
        check(extra, Path::new(extra), true)?;
        return Err(E::ExtraArgsNotAllowed);
    }
    let arg = staged_path.to_str().ok_or(E::ControlCharArg)?;
    check(arg, staged_path, false)?;
    let is_3mf = staged_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("3mf"));
    is_3mf.then(|| arg.to_owned()).ok_or(E::Non3mfArg)
}

fn validate_stage_request(req: &StageRequest<'_>) -> Result<String, HandoffError> {
    let id = req.instance_id;
    let id_chars = !id.is_empty()
        && id.len() <= 32
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !id_chars || WINDOWS_RESERVED.split(' ').any(|w| w == id) {
        return Err(E::InvalidInstanceId);
    }
    if req.build_id <= 0 {
        return Err(E::InvalidBuildId);
    }
    if req.plate_revision_id <= 0 {
        return Err(E::InvalidRevisionId);
    }
    if req.plate_ordinal == 0 {
        return Err(E::InvalidOrdinal);
    }
    if req.expected_sha256.len() != 64
        || !req.expected_sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(E::InvalidSha256);
    }
    Ok(req.expected_sha256.to_ascii_lowercase())
}

fn validate_3mf_bytes(bytes: &[u8]) -> Result<(), HandoffError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| E::InvalidArtifact)?;
    if bytes.is_empty() || archive.is_empty() || archive.len() > MAX_ZIP_ENTRIES {
        return Err(E::InvalidArtifact);
    }
    let (mut has_types, mut has_model, mut total) = (false, false, 0u64);
    for idx in 0..archive.len() {
        let entry = archive.by_index(idx).map_err(|_| E::InvalidArtifact)?;
        let size = entry.size();
        total = total.checked_add(size).ok_or(E::InvalidArtifact)?;
        if total > MAX_ZIP_UNCOMPRESSED {
            return Err(E::InvalidArtifact);
        }
        let name = entry.name().map_err(|_| E::InvalidArtifact)?;
        has_types |= name == "[Content_Types].xml";
        has_model |= name.to_ascii_lowercase().ends_with(".model") && size > 0;
    }
    if !has_types || !has_model {
        return Err(E::InvalidArtifact);
    }
    Ok(())
}

fn check_existing_ordinal_conflict(
    rev_dir: &Path,
    ordinal: u32,
    expected: &str,
) -> Result<(), HandoffError> {
    let prefix = format!("plate-{ordinal}-");
    for entry in fs::read_dir(rev_dir).map_err(io_e("rev_read_dir"))? {
        let entry = entry.map_err(io_e("rev_dir_entry"))?;
        if let Some(name) = entry.file_name().to_str()
            && let Some(rest) = name.strip_prefix(&prefix)
            && let Some(other) = rest.strip_suffix(".3mf")
            && other != expected
        {
            return Err(E::StagingConflict);
        }
    }
    Ok(())
}

fn publish_private_file(
    dir: &Path,
    prefix: &str,
    dst: &Path,
    bytes: &[u8],
    replace: bool,
) -> Result<(), E> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = dir.join(format!(
        "{prefix}{}-{nanos}-{:08x}.tmp",
        std::process::id(),
        rand::random::<u32>()
    ));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(O_NOFOLLOW);
    }
    let mut file = opts.open(&tmp).map_err(io_e("create_tmp"))?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(io_e("tmp_write")(err));
    }
    let pub_res = if replace {
        fs::rename(&tmp, dst)
    } else {
        fs::hard_link(&tmp, dst)
    };
    if !replace || pub_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    match pub_res {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                OpenOptions::new()
                    .read(true)
                    .custom_flags(O_NOFOLLOW)
                    .open(dir)
                    .map_err(io_e("dir_open"))?
                    .sync_all()
                    .map_err(io_e("dir_sync"))?;
            }
            Ok(())
        }
        Err(err) if !replace && err.kind() == io::ErrorKind::AlreadyExists => {
            Err(E::StagingConflict)
        }
        Err(err) => Err(io_e("publish")(err)),
    }
}

fn verify_executable(
    spec: &DispatchSpec,
    check_names: bool,
) -> Result<(String, String), HandoffError> {
    let root = find_containing_root(&spec.executable, &spec.allowed_roots)?;
    if check_names {
        let name = spec
            .executable
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(E::InvalidExecutablePath)?;
        if is_denied_shell(name) {
            return Err(E::ShellForbidden);
        }
        if !is_allowlisted_name(name, &spec.extra_allowed_names) {
            return Err(E::NotAllowlisted);
        }
    }
    check_path_chain_safe(&root, &spec.executable, false, true)?;
    let file = open_nofollow_read(&spec.executable, false)?;
    let meta = file.metadata().map_err(io_e("exe_meta"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if (mode & 0o002) != 0 {
            return Err(E::UnsafePermissions);
        }
        if (mode & 0o111) == 0 {
            return Err(E::NotExecutable);
        }
    }
    hash_open_file(file, &meta)
}

fn find_containing_root(exe: &Path, roots: &[PathBuf]) -> Result<PathBuf, HandoffError> {
    if !exe.is_absolute() || exe.file_name().is_none() {
        return Err(E::InvalidExecutablePath);
    }
    if exe.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(E::OutsideRoot);
    }
    for root in roots {
        if root.is_absolute()
            && !root.components().any(|c| matches!(c, Component::ParentDir))
            && exe.starts_with(root)
            && exe != root
        {
            return Ok(root.clone());
        }
    }
    Err(E::OutsideRoot)
}

fn is_denied_shell(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SHELL_DENYLIST.split(' ').any(|s| s == lower)
        || SCRIPT_EXTS.split(' ').any(|ext| lower.ends_with(ext))
}

fn is_allowlisted_name(name: &str, extra: &[String]) -> bool {
    let builtins: &[&str] = if cfg!(windows) {
        &["OrcaSlicer.exe", "BambuStudio.exe", "Bambu Studio.exe"]
    } else {
        &["OrcaSlicer", "BambuStudio", "Bambu Studio"]
    };
    let eq = |a: &str, b: &str| {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    !is_denied_shell(name)
        && (builtins.iter().any(|b| eq(name, b))
            || extra.iter().any(|e| !is_denied_shell(e) && eq(name, e)))
}

fn verify_file_hash(path: &Path, expected: &str) -> Result<(), HandoffError> {
    let file = open_nofollow_read(path, true)?;
    let meta = file.metadata().map_err(io_e("file_meta"))?;
    let (_, actual) = hash_open_file(file, &meta)?;
    if actual != expected {
        return Err(E::HashMismatch {
            expected: expected.to_owned(),
            actual,
        });
    }
    Ok(())
}

fn hash_open_file(mut file: File, meta: &fs::Metadata) -> Result<(String, String), HandoffError> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).map_err(io_e("hash_read"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    #[cfg(unix)]
    let tok = {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}:{}", meta.dev(), meta.ino(), meta.len())
    };
    #[cfg(not(unix))]
    let tok = format!("len:{}", meta.len());
    Ok((tok, hex::encode(hasher.finalize())))
}

fn ensure_private_dir(path: &Path) -> Result<(), HandoffError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => check_dir_meta(&meta, true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(path)
                    .map_err(io_e("create_dir"))?;
            }
            #[cfg(not(unix))]
            fs::create_dir_all(path).map_err(io_e("create_dir"))?;
            check_dir_meta(&fs::symlink_metadata(path).map_err(io_e("dir_stat"))?, true)
        }
        Err(err) => Err(io_e("dir_stat")(err)),
    }
}

fn check_dir_meta(meta: &fs::Metadata, require_private: bool) -> Result<(), HandoffError> {
    if is_bad_ft(meta) {
        return Err(E::SymlinkOrReparse);
    }
    if !meta.is_dir() {
        return Err(E::NotDirectory);
    }
    if require_private {
        check_private_mode(meta)
    } else {
        Ok(())
    }
}

fn open_nofollow_read(path: &Path, require_private: bool) -> Result<File, HandoffError> {
    let lm = fs::symlink_metadata(path).map_err(io_e("file_lstat"))?;
    if is_bad_ft(&lm) {
        return Err(E::SymlinkOrReparse);
    }
    if !lm.is_file() {
        return Err(E::NotRegularFile);
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let f = opts.custom_flags(O_NOFOLLOW).open(path).map_err(|e| {
            if matches!(e.raw_os_error(), Some(40 | 62)) {
                E::SymlinkOrReparse
            } else {
                E::Io("open_nofollow", e.kind())
            }
        })?;
        let fm = f.metadata().map_err(io_e("file_fstat"))?;
        if !fm.is_file() || fm.dev() != lm.dev() || fm.ino() != lm.ino() {
            return Err(E::SymlinkOrReparse);
        }
        f
    };
    #[cfg(not(unix))]
    let file = opts.open(path).map_err(io_e("open_nofollow"))?;
    if require_private {
        check_private_mode(&file.metadata().map_err(io_e("file_fstat"))?)?;
    }
    Ok(file)
}

fn check_path_chain_safe(
    root: &Path,
    leaf: &Path,
    require_private: bool,
    check_leaf: bool,
) -> Result<(), HandoffError> {
    check_dir_meta(
        &fs::symlink_metadata(root).map_err(io_e("root_lstat"))?,
        require_private,
    )?;
    let rel = leaf.strip_prefix(root).map_err(|_| E::OutsideRoot)?;
    let mut cur = root.to_path_buf();
    let mut comps = rel.components().peekable();
    while let Some(comp) = comps.next() {
        match comp {
            Component::Normal(p) => cur.push(p),
            _ => return Err(E::OutsideRoot),
        }
        let is_dir_step = comps.peek().is_some();
        if is_dir_step || check_leaf {
            let meta = fs::symlink_metadata(&cur).map_err(io_e("chain_lstat"))?;
            if is_bad_ft(&meta) {
                return Err(E::SymlinkOrReparse);
            }
            if is_dir_step {
                check_dir_meta(&meta, require_private)?;
            }
        }
    }
    Ok(())
}

fn spawn_direct(executable: &Path, arg: &str) -> Result<(), HandoffError> {
    // ast-grep-ignore: runtime-process-command -- GRE-457: allowlisted direct native slicer argv dispatch without shell.
    let mut cmd = std::process::Command::new(executable);
    cmd.arg(arg).env_clear().stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for key in SAFE_ENV_KEYS.split(' ') {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    let out = cmd.output().map_err(|e| E::DispatchIo(e.kind()))?;
    out.status
        .success()
        .then_some(())
        .ok_or(E::NonZeroExit(out.status.code()))
}

#[cfg(unix)]
const O_NOFOLLOW: i32 = if cfg!(target_os = "macos") {
    0x0100
} else if !cfg!(target_os = "linux") {
    0
} else if cfg!(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "powerpc",
    target_arch = "powerpc64"
)) {
    0o100_000
} else {
    0o400_000
};

fn check_private_mode(m: &fs::Metadata) -> Result<(), E> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if (m.permissions().mode() & 0o077) != 0 || (m.is_file() && m.nlink() != 1) {
            return Err(E::UnsafePermissions);
        }
    }
    let _ = m;
    Ok(())
}

fn is_bad_ft(m: &fs::Metadata) -> bool {
    if m.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (m.file_attributes() & 0x0400) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}
