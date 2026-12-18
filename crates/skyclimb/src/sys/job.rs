//! One job object per server process, set to kill everything in it when its last handle closes.
//! UIA worker processes are put in it right after they start, so none can outlive the server, even
//! when the server itself is killed.

use std::os::windows::io::AsRawHandle;
use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};

struct Job(HANDLE);

// SAFETY: a job handle may be used from any thread; it is only passed to AssignProcessToJobObject.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

fn create() -> Result<Job, String> {
    unsafe {
        let h = CreateJobObjectW(None, None).map_err(|e| format!("CreateJobObject: {e}"))?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if let Err(e) = SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) {
            let _ = CloseHandle(h);
            return Err(format!("SetInformationJobObject: {e}"));
        }
        Ok(Job(h))
    }
}

/// The process-wide job. Its handle is never closed: the system closes it when this process exits,
/// and that kills every worker in it.
fn global() -> Result<&'static Job, String> {
    static JOB: OnceLock<Result<Job, String>> = OnceLock::new();
    JOB.get_or_init(create).as_ref().map_err(|e| e.clone())
}

/// Puts a child process in the kill-on-close job.
pub fn adopt(child: &std::process::Child) -> Result<(), String> {
    let job = global()?;
    let h = HANDLE(child.as_raw_handle());
    unsafe { AssignProcessToJobObject(job.0, h) }.map_err(|e| format!("AssignProcessToJobObject: {e}"))
}
