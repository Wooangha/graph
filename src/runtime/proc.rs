//! An agent's CLI process together with everything it starts (MCP servers, shells, builds), so
//! stopping the agent ends all of them, not just the top process.
//!
//! Windows: the process is put in a Job Object that kills its members when closed or
//! terminated. Unix: the process leads its own process group, which is killed as a whole.

use std::process::{Child, Command, ExitStatus};

/// Prepares `cmd` so its process can be tracked as a tree (Unix: its own process group).
pub(crate) fn tree_command(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Whether a process with this id is running.
pub(crate) fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only checks that the process exists and may be signalled.
        let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
        r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: plain Win32 calls; the handle is closed before returning.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code) != 0;
            CloseHandle(h);
            ok && code == STILL_ACTIVE as u32
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        true
    }
}

/// The running turns' process groups, for [`kill_all_turns`]. Locked only for a moment.
#[cfg(unix)]
static TURNS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// Kills the CLI of every running turn without waiting for any lock a turn or a save may hold.
/// For a backend that ends at once: on Windows the job objects close with it and do the same.
pub(crate) fn kill_all_turns() {
    #[cfg(unix)]
    for pid in TURNS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        // SAFETY: killpg only sends a signal. An id leaves the list right after its leader is
        // reaped, so it can't have gone to another group yet, short of all ids being used up.
        unsafe {
            libc::killpg(*pid as libc::pid_t, libc::SIGKILL);
        }
    }
}

/// Whether a CLI ended as one does that is told to by the system or by hand, not by itself: killed
/// by a signal that asks to end, or with the exit code for one.
pub(crate) fn ended_from_outside(status: &ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let asks = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];
        status.signal().is_some_and(|s| asks.contains(&s)) || status.code().is_some_and(|c| asks.contains(&(c - 128)))
    }
    #[cfg(windows)]
    {
        // DBG_TERMINATE_PROCESS (the session ends) and STATUS_CONTROL_C_EXIT.
        status.code().is_some_and(|c| [0x4001_0004, 0xC000_013A].contains(&(c as u32)))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = status;
        false
    }
}

/// A started CLI and its descendants.
pub(crate) struct ProcessTree {
    child: Child,
    #[cfg(windows)]
    job: Option<job::Job>,
}

impl ProcessTree {
    /// Takes over a child started with [`tree_command`].
    pub(crate) fn new(child: Child) -> Self {
        #[cfg(windows)]
        {
            // Without a job (very old Windows, or a parent job that forbids it) only the top
            // process can be killed; everything else still works.
            let job = job::Job::for_child(&child).ok();
            Self { child, job }
        }
        #[cfg(not(windows))]
        Self { child }
    }

    /// [`Self::new`] for an agent's turn, which [`kill_all_turns`] ends.
    pub(crate) fn for_turn(child: Child) -> Self {
        #[cfg(unix)]
        TURNS.lock().unwrap_or_else(|e| e.into_inner()).push(child.id());
        Self::new(child)
    }

    /// The process is gone and its id may be given to another.
    fn reaped(&self) {
        #[cfg(unix)]
        TURNS.lock().unwrap_or_else(|e| e.into_inner()).retain(|pid| *pid != self.child.id());
    }

    /// Kills the process and everything it started.
    pub(crate) fn kill(&mut self) -> std::io::Result<()> {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
        #[cfg(unix)]
        {
            // The group id is the leader's pid (process_group(0)).
            let pgid = self.child.id() as libc::pid_t;
            // SAFETY: killpg only sends a signal; a stale group id fails with ESRCH.
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
        self.child.kill()
    }

    pub(crate) fn wait(&mut self) -> std::io::Result<ExitStatus> {
        let status = self.child.wait();
        self.reaped();
        status
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait();
        if matches!(status, Ok(Some(_))) {
            self.reaped();
        }
        status
    }
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        TerminateJobObject,
    };

    /// A Job Object holding one CLI and its descendants; closing it kills them all.
    pub(super) struct Job(HANDLE);

    // SAFETY: a job handle may be used and closed from any thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        pub(super) fn for_child(child: &Child) -> std::io::Result<Self> {
            // SAFETY: plain Win32 calls on handles we own; failures are checked.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let job = Job(handle);
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(job)
            }
        }

        pub(super) fn terminate(&self) {
            // SAFETY: the handle is valid until drop.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closing our own handle once; KILL_ON_JOB_CLOSE ends any leftovers.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
