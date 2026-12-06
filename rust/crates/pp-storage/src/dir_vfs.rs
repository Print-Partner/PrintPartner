//! Handle-anchored non-default SQLite VFS (`"pp_dir_vfs"`, GRE-1802).
//!
//! Opens SQLite files solely through an opened [`pp_os::Dir`] handle with
//! `O_NOFOLLOW` / `FILE_OPEN_REPARSE_POINT`, resolving zero OS pathnames and
//! keeping WAL shared-memory (`xShmMap`) in process memory so `-wal` replay
//! and `PRAGMA integrity_check` work on private stage or preflight copies
//! without touching disk outside the checked handle.

use anyhow::{Context, Result};
use rusqlite::{
    Connection, OpenFlags,
    ffi::{
        SQLITE_ACCESS_EXISTS, SQLITE_ACCESS_READWRITE, SQLITE_BUSY, SQLITE_CANTOPEN, SQLITE_ERROR,
        SQLITE_FCNTL_SIZE_HINT, SQLITE_IOERR_ACCESS, SQLITE_IOERR_DELETE,
        SQLITE_IOERR_DELETE_NOENT, SQLITE_IOERR_FSTAT, SQLITE_IOERR_FSYNC, SQLITE_IOERR_READ,
        SQLITE_IOERR_SHMMAP, SQLITE_IOERR_SHORT_READ, SQLITE_IOERR_TRUNCATE, SQLITE_IOERR_WRITE,
        SQLITE_LOCK_NONE, SQLITE_NOTFOUND, SQLITE_OK, SQLITE_OPEN_CREATE,
        SQLITE_OPEN_DELETEONCLOSE, SQLITE_OPEN_EXCLUSIVE, SQLITE_OPEN_MAIN_DB,
        SQLITE_OPEN_MAIN_JOURNAL, SQLITE_OPEN_READONLY, SQLITE_OPEN_READWRITE,
        SQLITE_OPEN_SUBJOURNAL, SQLITE_OPEN_SUPER_JOURNAL, SQLITE_OPEN_TEMP_DB,
        SQLITE_OPEN_TEMP_JOURNAL, SQLITE_OPEN_TRANSIENT_DB, SQLITE_OPEN_WAL, SQLITE_SHM_NLOCK,
        sqlite3_file, sqlite3_int64, sqlite3_io_methods, sqlite3_vfs, sqlite3_vfs_find,
        sqlite3_vfs_register,
    },
};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Deref,
    sync::{Arc, Mutex, OnceLock, atomic},
};

const VFS_NAME: &str = "pp_dir_vfs";
const DB_NAME: &str = "print-partner.db";
const WAL_NAME: &str = "print-partner.db-wal";
const SHM_NAME: &str = "print-partner.db-shm";
const JOURNAL_NAME: &str = "print-partner.db-journal";
const SECTOR_SIZE: c_int = 4096;

static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<pp_os::Dir>>>> = OnceLock::new();
static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, Arc<pp_os::Dir>>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

struct RegisteredDir(String);

impl Drop for RegisteredDir {
    fn drop(&mut self) {
        let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&self.0);
    }
}

/// A SQLite [`Connection`] backed exclusively by an opened [`pp_os::Dir`].
///
/// Fields drop in declaration order so `conn` closes and cleans up before
/// `_guard` unregisters the directory token.
pub(crate) struct HandleConnection {
    conn: Connection,
    _guard: RegisteredDir,
}

impl Deref for HandleConnection {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        &self.conn
    }
}

/// Opens `print-partner.db` directly inside `dir` via `"pp_dir_vfs"`.
pub(crate) fn open_in_dir(dir: &pp_os::Dir, flags: OpenFlags) -> Result<HandleConnection> {
    ensure_registered()?;
    let cloned = Arc::new(dir.try_clone().context("clone directory handle")?);
    let token = hex::encode(rand::random::<[u8; 16]>());
    {
        let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
        map.insert(token.clone(), cloned);
    }
    let guard = RegisteredDir(token.clone());
    let name = format!("{token}/{DB_NAME}");
    let conn = Connection::open_with_flags_and_vfs(&name, flags, VFS_NAME)
        .context("open handle-anchored SQLite database")?;
    conn.pragma_update(None, "temp_store", "MEMORY")
        .context("set handle-anchored SQLite temp_store=MEMORY")?;
    Ok(HandleConnection {
        conn,
        _guard: guard,
    })
}

fn ensure_registered() -> Result<()> {
    let status = REGISTERED.get_or_init(|| {
        let Ok(cname) = CString::new(VFS_NAME) else {
            return Err("invalid VFS name".into());
        };
        let vfs = Box::new(sqlite3_vfs {
            iVersion: 2,
            szOsFile: std::mem::size_of::<DirVfsFile>() as c_int,
            mxPathname: 256,
            pNext: std::ptr::null_mut(),
            zName: cname.into_raw(),
            pAppData: std::ptr::null_mut(),
            xOpen: Some(vfs_open),
            xDelete: Some(vfs_delete),
            xAccess: Some(vfs_access),
            xFullPathname: Some(vfs_full_pathname),
            xDlOpen: None,
            xDlError: None,
            xDlSym: None,
            xDlClose: None,
            xRandomness: Some(vfs_randomness),
            xSleep: Some(vfs_sleep),
            xCurrentTime: Some(vfs_current_time),
            xGetLastError: Some(vfs_get_last_error),
            xCurrentTimeInt64: Some(vfs_current_time_int64),
            xSetSystemCall: None,
            xGetSystemCall: None,
            xNextSystemCall: None,
        });
        let raw = Box::into_raw(vfs);
        // SAFETY: `raw` is a leaked heap allocation with valid `'static` pointers and
        // `makeDflt = 0` so it never alters the process default VFS.
        let rc = unsafe { sqlite3_vfs_register(raw, 0) };
        if rc == SQLITE_OK {
            Ok(())
        } else {
            Err(format!("sqlite3_vfs_register failed with code {rc}"))
        }
    });
    match status {
        Ok(()) => Ok(()),
        Err(detail) => anyhow::bail!("{detail}"),
    }
}

#[repr(C)]
struct DirVfsFile {
    base: sqlite3_file,
    state: *mut FileState,
}

struct ShmRegion {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: `ShmRegion` exclusively owns its heap slice; SQLite only moves `FileState`
// onto the caller-owned handle or drops it in `xClose`.
unsafe impl Send for ShmRegion {}

impl ShmRegion {
    fn zeroed(len: usize) -> Self {
        let raw = Box::into_raw(vec![0u8; len].into_boxed_slice());
        Self {
            ptr: raw.cast::<u8>(),
            len,
        }
    }
}

impl Drop for ShmRegion {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `len` originate from `Box::into_raw` on a boxed `[u8]` of `len`.
        let slice = std::ptr::slice_from_raw_parts_mut(self.ptr, self.len);
        unsafe { drop(Box::from_raw(slice)) };
    }
}

struct FileState {
    file: File,
    writable: bool,
    lock_level: c_int,
    shm_regions: Vec<ShmRegion>,
}

static IO_METHODS: sqlite3_io_methods = sqlite3_io_methods {
    iVersion: 2,
    xClose: Some(io_close),
    xRead: Some(io_read),
    xWrite: Some(io_write),
    xTruncate: Some(io_truncate),
    xSync: Some(io_sync),
    xFileSize: Some(io_file_size),
    xLock: Some(io_lock),
    xUnlock: Some(io_unlock),
    xCheckReservedLock: Some(io_check_reserved_lock),
    xFileControl: Some(io_file_control),
    xSectorSize: Some(io_sector_size),
    xDeviceCharacteristics: Some(io_device_characteristics),
    xShmMap: Some(io_shm_map),
    xShmLock: Some(io_shm_lock),
    xShmBarrier: Some(io_shm_barrier),
    xShmUnmap: Some(io_shm_unmap),
    xFetch: None,
    xUnfetch: None,
};

fn allowed_entry(entry: &str) -> Option<&'static str> {
    match entry {
        DB_NAME => Some(DB_NAME),
        WAL_NAME => Some(WAL_NAME),
        SHM_NAME => Some(SHM_NAME),
        JOURNAL_NAME => Some(JOURNAL_NAME),
        _ => None,
    }
}

unsafe fn lookup_dir(z_name: *const c_char) -> Option<(Arc<pp_os::Dir>, &'static str)> {
    if z_name.is_null() {
        return None;
    }
    // SAFETY: Caller passes a NUL-terminated SQLite filename pointer.
    let raw = unsafe { CStr::from_ptr(z_name) }.to_str().ok()?;
    let (token, entry) = raw.split_once('/')?;
    let entry = allowed_entry(entry)?;
    let map = registry().lock().unwrap_or_else(|e| e.into_inner());
    let dir = map.get(token).cloned()?;
    Some((dir, entry))
}

unsafe fn file_state<'a>(file: *mut sqlite3_file) -> Option<&'a mut FileState> {
    if file.is_null() {
        return None;
    }
    // SAFETY: `DirVfsFile` is `#[repr(C)]` with `sqlite3_file` as its first field.
    let wrapper = unsafe { &mut *file.cast::<DirVfsFile>() };
    if wrapper.state.is_null() {
        return None;
    }
    // SAFETY: `wrapper.state` stays allocated until `io_close`.
    Some(unsafe { &mut *wrapper.state })
}

fn io_kind_error(error: &io::Error, fallback: c_int) -> c_int {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::ResourceBusy
    ) {
        SQLITE_BUSY
    } else {
        fallback
    }
}

fn open_entry(dir: &pp_os::Dir, entry: &str, flags: c_int) -> Result<(File, bool, c_int), c_int> {
    let readonly = (flags & SQLITE_OPEN_READONLY) != 0;
    let readwrite = (flags & SQLITE_OPEN_READWRITE) != 0;
    let create = (flags & SQLITE_OPEN_CREATE) != 0;
    let exclusive = (flags & SQLITE_OPEN_EXCLUSIVE) != 0;
    if readonly {
        let file = dir
            .open_file(entry, pp_os::FileOpen::Read)
            .map_err(|_| SQLITE_CANTOPEN)?;
        return Ok((file, false, flags));
    }
    if !readwrite {
        return Err(SQLITE_CANTOPEN);
    }
    if create && exclusive {
        let file = dir
            .open_file(entry, pp_os::FileOpen::CreateReadWrite)
            .map_err(|_| SQLITE_CANTOPEN)?;
        return Ok((file, true, flags));
    }
    match dir.open_file(entry, pp_os::FileOpen::ReadWrite) {
        Ok(file) => Ok((file, true, flags)),
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
            let file = dir
                .open_file(entry, pp_os::FileOpen::CreateReadWrite)
                .map_err(|_| SQLITE_CANTOPEN)?;
            Ok((file, true, flags))
        }
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied && entry == DB_NAME => {
            let file = dir
                .open_file(entry, pp_os::FileOpen::Read)
                .map_err(|_| SQLITE_CANTOPEN)?;
            let out_flags = (flags & !SQLITE_OPEN_READWRITE) | SQLITE_OPEN_READONLY;
            Ok((file, false, out_flags))
        }
        Err(_) => Err(SQLITE_CANTOPEN),
    }
}

unsafe extern "C" fn vfs_open(
    _vfs: *mut sqlite3_vfs,
    z_name: *const c_char,
    p_file: *mut sqlite3_file,
    flags: c_int,
    p_out_flags: *mut c_int,
) -> c_int {
    if p_file.is_null() {
        return SQLITE_CANTOPEN;
    }
    // SAFETY: `p_file` points to caller-allocated `DirVfsFile`-sized zeroed buffer.
    let wrapper = unsafe { &mut *p_file.cast::<DirVfsFile>() };
    wrapper.base.pMethods = std::ptr::null();
    wrapper.state = std::ptr::null_mut();

    let Some((dir, entry)) = (unsafe { lookup_dir(z_name) }) else {
        return SQLITE_CANTOPEN;
    };
    let temp_or_transient = SQLITE_OPEN_TEMP_DB
        | SQLITE_OPEN_TRANSIENT_DB
        | SQLITE_OPEN_TEMP_JOURNAL
        | SQLITE_OPEN_SUBJOURNAL
        | SQLITE_OPEN_SUPER_JOURNAL
        | SQLITE_OPEN_DELETEONCLOSE;
    if (flags & temp_or_transient) != 0 {
        return SQLITE_CANTOPEN;
    }
    let allowed_kind = match entry {
        DB_NAME => (flags & SQLITE_OPEN_MAIN_DB) != 0,
        WAL_NAME => (flags & SQLITE_OPEN_WAL) != 0,
        JOURNAL_NAME => (flags & SQLITE_OPEN_MAIN_JOURNAL) != 0,
        _ => false,
    };
    if !allowed_kind {
        return SQLITE_CANTOPEN;
    }
    let (file, writable, out_flags) = match open_entry(&dir, entry, flags) {
        Ok(opened) => opened,
        Err(rc) => return rc,
    };
    if !pp_os::status_of(&file).is_ok_and(|status| status.is_file()) {
        return SQLITE_CANTOPEN;
    }
    if !p_out_flags.is_null() {
        // SAFETY: Caller passes valid pointer when `p_out_flags` is non-null.
        unsafe { *p_out_flags = out_flags };
    }
    let state = Box::new(FileState {
        file,
        writable,
        lock_level: SQLITE_LOCK_NONE,
        shm_regions: Vec::new(),
    });
    wrapper.state = Box::into_raw(state);
    wrapper.base.pMethods = &raw const IO_METHODS;
    SQLITE_OK
}

unsafe extern "C" fn vfs_delete(
    _vfs: *mut sqlite3_vfs,
    z_name: *const c_char,
    _sync_dir: c_int,
) -> c_int {
    let Some((dir, entry)) = (unsafe { lookup_dir(z_name) }) else {
        return SQLITE_IOERR_DELETE;
    };
    if !matches!(entry, WAL_NAME | JOURNAL_NAME) {
        return SQLITE_IOERR_DELETE;
    }
    match dir.remove_file(entry) {
        Ok(()) => SQLITE_OK,
        Err(error) if error.kind() == io::ErrorKind::NotFound => SQLITE_IOERR_DELETE_NOENT,
        Err(_) => SQLITE_IOERR_DELETE,
    }
}

unsafe extern "C" fn vfs_access(
    _vfs: *mut sqlite3_vfs,
    z_name: *const c_char,
    flags: c_int,
    p_res_out: *mut c_int,
) -> c_int {
    if p_res_out.is_null() {
        return SQLITE_IOERR_ACCESS;
    }
    let Some((dir, entry)) = (unsafe { lookup_dir(z_name) }) else {
        // SAFETY: Checked `p_res_out` non-null above.
        unsafe { *p_res_out = 0 };
        return SQLITE_OK;
    };
    if entry == SHM_NAME {
        // SAFETY: Checked `p_res_out` non-null above.
        unsafe { *p_res_out = 0 };
        return SQLITE_OK;
    }
    let res = match dir.status_nofollow(entry) {
        Ok(status) if status.is_file() => {
            if flags == SQLITE_ACCESS_READWRITE {
                c_int::from(dir.open_file(entry, pp_os::FileOpen::ReadWrite).is_ok())
            } else {
                let _ = SQLITE_ACCESS_EXISTS;
                1
            }
        }
        Ok(_) => 0,
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(_) => return SQLITE_IOERR_ACCESS,
    };
    // SAFETY: Checked `p_res_out` non-null above.
    unsafe { *p_res_out = res };
    SQLITE_OK
}

unsafe extern "C" fn vfs_full_pathname(
    _vfs: *mut sqlite3_vfs,
    z_name: *const c_char,
    n_out: c_int,
    z_out: *mut c_char,
) -> c_int {
    if z_name.is_null() || z_out.is_null() || n_out <= 0 {
        return SQLITE_CANTOPEN;
    }
    // SAFETY: SQLite passes NUL-terminated `z_name` and output buffer of length `n_out`.
    let bytes = unsafe { CStr::from_ptr(z_name) }.to_bytes_with_nul();
    let Ok(limit) = usize::try_from(n_out) else {
        return SQLITE_CANTOPEN;
    };
    if bytes.len() > limit {
        return SQLITE_CANTOPEN;
    }
    // SAFETY: `z_out` has space for `limit >= bytes.len()` bytes; non-overlapping.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), z_out, bytes.len());
    }
    SQLITE_OK
}

unsafe fn default_vfs() -> *mut sqlite3_vfs {
    // SAFETY: `sqlite3_vfs_find(NULL)` returns SQLite's built-in default VFS.
    unsafe { sqlite3_vfs_find(std::ptr::null()) }
}

unsafe extern "C" fn vfs_randomness(
    _vfs: *mut sqlite3_vfs,
    n_byte: c_int,
    z_out: *mut c_char,
) -> c_int {
    // SAFETY: Delegates directly to the default VFS when available.
    let base = unsafe { default_vfs() };
    if let Some(f) = unsafe { base.as_ref().and_then(|v| v.xRandomness) } {
        unsafe { f(base, n_byte, z_out) }
    } else {
        0
    }
}

unsafe extern "C" fn vfs_sleep(_vfs: *mut sqlite3_vfs, microseconds: c_int) -> c_int {
    // SAFETY: Delegates directly to the default VFS when available.
    let base = unsafe { default_vfs() };
    if let Some(f) = unsafe { base.as_ref().and_then(|v| v.xSleep) } {
        unsafe { f(base, microseconds) }
    } else {
        0
    }
}

unsafe extern "C" fn vfs_current_time(_vfs: *mut sqlite3_vfs, pr_now: *mut f64) -> c_int {
    // SAFETY: Delegates directly to the default VFS when available.
    let base = unsafe { default_vfs() };
    if let Some(f) = unsafe { base.as_ref().and_then(|v| v.xCurrentTime) } {
        unsafe { f(base, pr_now) }
    } else {
        SQLITE_ERROR
    }
}

unsafe extern "C" fn vfs_current_time_int64(
    _vfs: *mut sqlite3_vfs,
    pi_now: *mut sqlite3_int64,
) -> c_int {
    // SAFETY: Delegates directly to the default VFS when available.
    let base = unsafe { default_vfs() };
    if let Some(f) = unsafe { base.as_ref().and_then(|v| v.xCurrentTimeInt64) } {
        unsafe { f(base, pi_now) }
    } else {
        SQLITE_ERROR
    }
}

unsafe extern "C" fn vfs_get_last_error(
    _vfs: *mut sqlite3_vfs,
    n_buf: c_int,
    z_buf: *mut c_char,
) -> c_int {
    if !z_buf.is_null() && n_buf > 0 {
        // SAFETY: Zeroes first byte to leave an empty C string.
        unsafe { *z_buf = 0 };
    }
    0
}

unsafe extern "C" fn io_close(file: *mut sqlite3_file) -> c_int {
    if file.is_null() {
        return SQLITE_OK;
    }
    // SAFETY: `file` was initialized by `vfs_open` and holds an owned `Box<FileState>`.
    let wrapper = unsafe { &mut *file.cast::<DirVfsFile>() };
    if !wrapper.state.is_null() {
        // SAFETY: Ownership transfers cleanly back once; cleared immediately.
        let mut boxed = unsafe { Box::from_raw(wrapper.state) };
        wrapper.state = std::ptr::null_mut();
        boxed.shm_regions.clear();
        drop(boxed);
    }
    wrapper.base.pMethods = std::ptr::null();
    SQLITE_OK
}

unsafe extern "C" fn io_read(
    file: *mut sqlite3_file,
    buf: *mut c_void,
    i_amt: c_int,
    i_ofst: sqlite3_int64,
) -> c_int {
    let Some(state) = (unsafe { file_state(file) }) else {
        return SQLITE_IOERR_READ;
    };
    let (Ok(len), Ok(offset)) = (usize::try_from(i_amt), u64::try_from(i_ofst)) else {
        return SQLITE_IOERR_READ;
    };
    if buf.is_null() && len > 0 {
        return SQLITE_IOERR_READ;
    }
    if len == 0 {
        return SQLITE_OK;
    }
    // SAFETY: SQLite guarantees `buf` is writable for `len` bytes.
    let slice = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), len) };
    if state.file.seek(SeekFrom::Start(offset)).is_err() {
        return SQLITE_IOERR_READ;
    }
    let mut done = 0;
    while done < len {
        match state.file.read(&mut slice[done..]) {
            Ok(0) => {
                slice[done..].fill(0);
                return SQLITE_IOERR_SHORT_READ;
            }
            Ok(n) => done += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return io_kind_error(&error, SQLITE_IOERR_READ),
        }
    }
    SQLITE_OK
}

unsafe extern "C" fn io_write(
    file: *mut sqlite3_file,
    buf: *const c_void,
    i_amt: c_int,
    i_ofst: sqlite3_int64,
) -> c_int {
    let Some(state) = (unsafe { file_state(file) }) else {
        return SQLITE_IOERR_WRITE;
    };
    if !state.writable {
        return SQLITE_IOERR_WRITE;
    }
    let (Ok(len), Ok(offset)) = (usize::try_from(i_amt), u64::try_from(i_ofst)) else {
        return SQLITE_IOERR_WRITE;
    };
    if buf.is_null() && len > 0 {
        return SQLITE_IOERR_WRITE;
    }
    if len == 0 {
        return SQLITE_OK;
    }
    // SAFETY: SQLite guarantees `buf` is readable for `len` bytes.
    let slice = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) };
    if state.file.seek(SeekFrom::Start(offset)).is_err() {
        return SQLITE_IOERR_WRITE;
    }
    match state.file.write_all(slice) {
        Ok(()) => SQLITE_OK,
        Err(error) => io_kind_error(&error, SQLITE_IOERR_WRITE),
    }
}

unsafe extern "C" fn io_truncate(file: *mut sqlite3_file, size: sqlite3_int64) -> c_int {
    let Some(state) = (unsafe { file_state(file) }) else {
        return SQLITE_IOERR_TRUNCATE;
    };
    if !state.writable {
        return SQLITE_IOERR_TRUNCATE;
    }
    let Ok(size) = u64::try_from(size) else {
        return SQLITE_IOERR_TRUNCATE;
    };
    match state.file.set_len(size) {
        Ok(()) => SQLITE_OK,
        Err(error) => io_kind_error(&error, SQLITE_IOERR_TRUNCATE),
    }
}

fn sync_result(result: io::Result<()>) -> c_int {
    match result {
        Ok(()) => SQLITE_OK,
        Err(error) => io_kind_error(&error, SQLITE_IOERR_FSYNC),
    }
}

unsafe extern "C" fn io_sync(file: *mut sqlite3_file, _flags: c_int) -> c_int {
    let Some(state) = (unsafe { file_state(file) }) else {
        return SQLITE_IOERR_FSYNC;
    };
    if !state.writable {
        return SQLITE_OK;
    }
    sync_result(state.file.sync_all())
}

unsafe extern "C" fn io_file_size(file: *mut sqlite3_file, p_size: *mut sqlite3_int64) -> c_int {
    if p_size.is_null() {
        return SQLITE_IOERR_FSTAT;
    }
    let Some(state) = (unsafe { file_state(file) }) else {
        return SQLITE_IOERR_FSTAT;
    };
    let Ok(metadata) = state.file.metadata() else {
        return SQLITE_IOERR_FSTAT;
    };
    let Ok(size) = sqlite3_int64::try_from(metadata.len()) else {
        return SQLITE_IOERR_FSTAT;
    };
    // SAFETY: Checked non-null above.
    unsafe { *p_size = size };
    SQLITE_OK
}

unsafe extern "C" fn io_lock(file: *mut sqlite3_file, level: c_int) -> c_int {
    if let Some(state) = unsafe { file_state(file) } {
        state.lock_level = level;
    }
    SQLITE_OK
}

unsafe extern "C" fn io_unlock(file: *mut sqlite3_file, level: c_int) -> c_int {
    if let Some(state) = unsafe { file_state(file) } {
        state.lock_level = level;
    }
    SQLITE_OK
}

unsafe extern "C" fn io_check_reserved_lock(
    _file: *mut sqlite3_file,
    p_res_out: *mut c_int,
) -> c_int {
    if !p_res_out.is_null() {
        // SAFETY: Only one private `HandleConnection` exists per registered token.
        unsafe { *p_res_out = 0 };
    }
    SQLITE_OK
}

unsafe extern "C" fn io_file_control(
    _file: *mut sqlite3_file,
    op: c_int,
    _p_arg: *mut c_void,
) -> c_int {
    if op == SQLITE_FCNTL_SIZE_HINT {
        SQLITE_OK
    } else {
        SQLITE_NOTFOUND
    }
}

unsafe extern "C" fn io_sector_size(_file: *mut sqlite3_file) -> c_int {
    SECTOR_SIZE
}

unsafe extern "C" fn io_device_characteristics(_file: *mut sqlite3_file) -> c_int {
    0
}

unsafe extern "C" fn io_shm_map(
    file: *mut sqlite3_file,
    i_pg: c_int,
    pgsz: c_int,
    is_write: c_int,
    pp: *mut *mut c_void,
) -> c_int {
    if pp.is_null() {
        return SQLITE_IOERR_SHMMAP;
    }
    let Some(state) = (unsafe { file_state(file) }) else {
        return SQLITE_IOERR_SHMMAP;
    };
    let (Ok(idx), Ok(page_len)) = (usize::try_from(i_pg), usize::try_from(pgsz)) else {
        return SQLITE_IOERR_SHMMAP;
    };
    if page_len == 0 {
        return SQLITE_IOERR_SHMMAP;
    }
    if idx >= state.shm_regions.len() {
        if is_write == 0 {
            // SAFETY: SQLite contract requires `*pp = NULL` with `SQLITE_OK` when `isWrite == 0`
            // and the requested page does not yet exist.
            unsafe { *pp = std::ptr::null_mut() };
            return SQLITE_OK;
        }
        while state.shm_regions.len() <= idx {
            state.shm_regions.push(ShmRegion::zeroed(page_len));
        }
    }
    if state.shm_regions[idx].len != page_len {
        return SQLITE_IOERR_SHMMAP;
    }
    unsafe { *pp = state.shm_regions[idx].ptr.cast() };
    SQLITE_OK
}

unsafe extern "C" fn io_shm_lock(
    _file: *mut sqlite3_file,
    offset: c_int,
    n: c_int,
    _flags: c_int,
) -> c_int {
    if offset < 0 || n <= 0 || offset + n > SQLITE_SHM_NLOCK {
        return SQLITE_ERROR;
    }
    SQLITE_OK
}

unsafe extern "C" fn io_shm_barrier(_file: *mut sqlite3_file) {
    atomic::fence(atomic::Ordering::SeqCst);
}

unsafe extern "C" fn io_shm_unmap(file: *mut sqlite3_file, _delete_flag: c_int) -> c_int {
    if let Some(state) = unsafe { file_state(file) } {
        state.shm_regions.clear();
    }
    SQLITE_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_in_dir_replays_wal_without_disk_shm_and_ignores_symlink_swap() {
        let work = tempfile::tempdir().unwrap();
        let seed = work.path().join("seed");
        let stage = work.path().join("stage");
        let moved = work.path().join("moved");
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(&seed).unwrap();
        std::fs::create_dir(&stage).unwrap();

        {
            let conn = Connection::open(seed.join(DB_NAME)).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
            conn.execute_batch(
                "CREATE TABLE items(id INTEGER PRIMARY KEY, val TEXT);
                 INSERT INTO items VALUES (1, 'from-wal');",
            )
            .unwrap();
            // Copy db + uncheckpointed -wal while `conn` keeps -wal unmerged.
            std::fs::copy(seed.join(DB_NAME), stage.join(DB_NAME)).unwrap();
            std::fs::copy(seed.join(WAL_NAME), stage.join(WAL_NAME)).unwrap();
        }
        assert!(stage.join(WAL_NAME).exists());
        assert!(!stage.join(SHM_NAME).exists());

        // Populate `outside` with a different DB so any pathname resolution is caught.
        {
            let conn = Connection::open(outside.path().join(DB_NAME)).unwrap();
            conn.execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, val TEXT); INSERT INTO items VALUES (99, 'outside');")
                .unwrap();
        }
        std::fs::write(outside.path().join("sentinel"), b"untouched").unwrap();

        let handle = pp_os::Dir::open(&stage).unwrap();
        std::fs::rename(&stage, &moved).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), &stage).unwrap();

        {
            let conn = open_in_dir(&handle, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
            let val: String = conn
                .query_row("SELECT val FROM items WHERE id = 1", [], |row| row.get(0))
                .unwrap();
            assert_eq!(val, "from-wal");
            let integrity: String = conn
                .query_row("PRAGMA integrity_check", [], |row| row.get(0))
                .unwrap();
            assert_eq!(integrity, "ok");
        }
        assert!(!moved.join(SHM_NAME).exists());
        assert!(!outside.path().join(SHM_NAME).exists());
        assert_eq!(
            std::fs::read(outside.path().join("sentinel")).unwrap(),
            b"untouched"
        );
    }

    #[test]
    fn io_sync_propagates_flush_errors_and_invalid_handles() {
        assert_eq!(sync_result(Ok(())), SQLITE_OK);
        assert_eq!(
            sync_result(Err(io::Error::other("flush failed"))),
            SQLITE_IOERR_FSYNC
        );
        assert_eq!(
            sync_result(Err(io::Error::from(io::ErrorKind::WouldBlock))),
            SQLITE_BUSY
        );
        // SAFETY: Passing null exercises the invalid-handle guard in `io_sync`.
        assert_eq!(
            unsafe { io_sync(std::ptr::null_mut(), 0) },
            SQLITE_IOERR_FSYNC
        );

        let dir = tempfile::tempdir().unwrap();
        let file = File::options()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(dir.path().join("flush.db"))
            .unwrap();
        let state = Box::new(FileState {
            file,
            writable: true,
            lock_level: SQLITE_LOCK_NONE,
            shm_regions: Vec::new(),
        });
        let mut wrapper = DirVfsFile {
            base: unsafe { std::mem::zeroed() },
            state: Box::into_raw(state),
        };
        let ptr: *mut sqlite3_file = (&raw mut wrapper.base).cast();
        // SAFETY: `wrapper` holds an initialized `FileState` pointer.
        assert_eq!(unsafe { io_sync(ptr, 0) }, SQLITE_OK);
        // SAFETY: Matching cleanup for `wrapper`.
        assert_eq!(unsafe { io_close(ptr) }, SQLITE_OK);

        // Read-only handles report SQLITE_OK without flushing.
        let ro_file = File::open(dir.path().join("flush.db")).unwrap();
        let ro_state = Box::new(FileState {
            file: ro_file,
            writable: false,
            lock_level: SQLITE_LOCK_NONE,
            shm_regions: Vec::new(),
        });
        let mut ro_wrapper = DirVfsFile {
            base: unsafe { std::mem::zeroed() },
            state: Box::into_raw(ro_state),
        };
        let ro_ptr: *mut sqlite3_file = (&raw mut ro_wrapper.base).cast();
        // SAFETY: `ro_wrapper` holds an initialized `FileState` pointer.
        assert_eq!(unsafe { io_sync(ro_ptr, 0) }, SQLITE_OK);
        // SAFETY: Matching cleanup for `ro_wrapper`.
        assert_eq!(unsafe { io_close(ro_ptr) }, SQLITE_OK);

        // Exercise a real OS flush error through `io_sync` (`/dev/null` rejects fsync with EINVAL).
        #[cfg(target_os = "linux")]
        {
            let null_file = File::options().write(true).open("/dev/null").unwrap();
            let err_state = Box::new(FileState {
                file: null_file,
                writable: true,
                lock_level: SQLITE_LOCK_NONE,
                shm_regions: Vec::new(),
            });
            let mut err_wrapper = DirVfsFile {
                base: unsafe { std::mem::zeroed() },
                state: Box::into_raw(err_state),
            };
            let err_ptr: *mut sqlite3_file = (&raw mut err_wrapper.base).cast();
            // SAFETY: `err_wrapper` holds an initialized `FileState` pointer.
            assert_eq!(unsafe { io_sync(err_ptr, 0) }, SQLITE_IOERR_FSYNC);
            // SAFETY: Matching cleanup for `err_wrapper`.
            assert_eq!(unsafe { io_close(err_ptr) }, SQLITE_OK);
        }
    }
}
