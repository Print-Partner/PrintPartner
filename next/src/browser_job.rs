//! Own only dedicated browser processes. A slicer opened by the user stays independent.
use std::{
    io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{ChildExt, CommandExt},
    },
    process::{Child, Command},
    ptr::null,
    sync::LazyLock,
};
use windows_sys::Win32::System::{
    JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    },
    Threading::{CREATE_SUSPENDED, ResumeThread},
};

// Keep one non-inheritable handle for the host's lifetime, including tray reopen.
static JOB: LazyLock<io::Result<OwnedHandle>> = LazyLock::new(|| {
    // SAFETY: Both parameters are optional. The returned handle is uniquely
    // owned by this process and only wrapped after the documented null check.
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The information class, live buffer and its length agree.
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
});

pub fn spawn(command: &mut Command) -> io::Result<Child> {
    let job = JOB.as_ref().map_err(io::Error::other)?;
    let mut browser = command.creation_flags(CREATE_SUSPENDED).spawn()?;
    // SAFETY: Both handles are live. The main thread cannot launch any
    // descendants until the entire browser tree is covered by the job.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), browser.as_raw_handle()) } == 0
        || unsafe { ResumeThread(browser.main_thread_handle().as_raw_handle()) } == u32::MAX
    {
        let cause = io::Error::last_os_error();
        browser.kill()?;
        browser.wait()?;
        return Err(cause);
    }
    Ok(browser)
}
