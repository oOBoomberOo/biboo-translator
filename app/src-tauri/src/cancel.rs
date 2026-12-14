//! Cancelling provisioning: the installer's Cancel button, or the installer process going
//! away. The interactive installer creates a named event before it starts a step that can
//! be stopped and passes the name (`--cancel-event`); a click runs `Biboo.exe
//! --cancel-provision --cancel-event <name>`, which sets it. The event belongs to the
//! installer, so a click made before the step's process is listening is not lost.
//! Provisioning checks the token at the points where stopping is safe; a running build or
//! download is stopped by ending its whole process tree (compose starts the buildx plugin
//! as a child, and BuildKit cancels a build when its client disconnects).

use std::future::Future;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

const OPEN: u8 = 0;
const REQUESTED: u8 = 1;
const LOCKED: u8 = 2;

/// Open (can be cancelled), requested, or locked (too late to stop; requests are
/// ignored). One state, so a request and the lock can't both win.
#[derive(Clone, Default, Debug)]
pub struct Cancel {
    state: Arc<AtomicU8>,
    notify: Arc<Notify>,
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks to stop. Ignored once `lock` succeeded.
    pub fn request(&self) {
        match self
            .state
            .compare_exchange(OPEN, REQUESTED, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => {
                tracing::warn!(target: "setup", "cancel requested");
                self.notify.notify_waiters();
            }
            Err(LOCKED) => {
                tracing::warn!(target: "setup", "cancel requested too late; ignored");
            }
            Err(_) => {}
        }
    }

    pub fn is_requested(&self) -> bool {
        self.state.load(Ordering::SeqCst) == REQUESTED
    }

    /// From here on stopping isn't safe. False when a request got in first: the caller
    /// stops instead.
    pub fn lock(&self) -> bool {
        match self
            .state
            .compare_exchange(OPEN, LOCKED, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) | Err(LOCKED) => true,
            Err(_) => false,
        }
    }

    /// Completes when cancelling was requested.
    pub async fn requested(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_requested() {
                return;
            }
            notified.await;
        }
    }
}

// ---------------------------------------------------------------- child processes

/// A started child process tree, as far as cancelling is concerned.
pub trait Tree {
    /// Ends the child and every process it started.
    fn kill_tree(&mut self);
}

#[derive(Debug, PartialEq, Eq)]
pub enum Ended<T> {
    Finished(T),
    Cancelled,
}

/// Runs `work` (reading the child's output until it exits); a cancel request ends the
/// whole tree and returns `Cancelled` without waiting for `work`.
pub async fn supervise<T, W: Future<Output = T>>(
    tree: &mut impl Tree,
    cancel: &Cancel,
    work: W,
) -> Ended<T> {
    if cancel.is_requested() {
        tree.kill_tree();
        return Ended::Cancelled;
    }
    tokio::select! {
        r = work => Ended::Finished(r),
        _ = cancel.requested() => {
            tree.kill_tree();
            Ended::Cancelled
        }
    }
}

/// The process tree of a child, held in a Windows job object: ending the job ends the
/// child and everything it started (compose's buildx plugin, `wsl` and its docker). The
/// job also ends the tree if this process itself dies.
pub struct JobTree {
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
    child: Option<u32>,
}

// SAFETY: the job handle is only used through Win32 calls that are thread-safe.
unsafe impl Send for JobTree {}

impl JobTree {
    /// Puts a just-started child into a new job. Without a job (it couldn't be created)
    /// `kill_tree` still ends the direct child.
    pub fn adopt(child: &tokio::process::Child) -> JobTree {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::JobObjects::*;
            // SAFETY: plain Win32 calls with valid arguments; the handle is owned here.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if !job.is_null() {
                    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                    SetInformationJobObject(
                        job,
                        JobObjectExtendedLimitInformation,
                        &info as *const _ as *const _,
                        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    );
                    if let Some(h) = child.raw_handle() {
                        AssignProcessToJobObject(job, h as _);
                    }
                }
                return JobTree {
                    job,
                    child: child.id(),
                };
            }
        }
        #[cfg(not(windows))]
        JobTree { child: child.id() }
    }
}

impl Tree for JobTree {
    fn kill_tree(&mut self) {
        tracing::warn!(target: "setup", pid = ?self.child, "ending the running build or download");
        #[cfg(windows)]
        {
            // SAFETY: the job handle was created by `adopt` and is still open.
            unsafe {
                if !self.job.is_null() {
                    windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job, 1);
                }
            }
        }
    }
}

impl Drop for JobTree {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            // SAFETY: closing our own handle once. KILL_ON_JOB_CLOSE ends what is left.
            unsafe {
                if !self.job.is_null() {
                    windows_sys::Win32::Foundation::CloseHandle(self.job);
                }
            }
        }
    }
}

/// Runs a command, handing every output line (stdout and stderr) to `on_line`, until it
/// exits (`Ok(Some)`, the last 200 lines in `stdout`) or `cancel` is requested
/// (`Ok(None)`: the child's whole process tree has been ended).
pub async fn run_streaming(
    mut cmd: tokio::process::Command,
    timeout: Duration,
    cancel: &Cancel,
    mut on_line: impl FnMut(&str) + Send,
) -> Result<Option<crate::process::CmdOutput>, crate::process::CmdError> {
    use crate::process::{CmdError, CmdOutput};
    use tokio::io::{AsyncBufReadExt, BufReader};

    if cancel.is_requested() {
        return Ok(None);
    }
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CmdError::NotFound
        } else {
            CmdError::Io(e)
        }
    })?;
    let mut tree = JobTree::adopt(&child);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    fn read<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
        r: R,
        tx: tokio::sync::mpsc::UnboundedSender<String>,
    ) {
        tokio::spawn(async move {
            // Bytes, not `lines()`: a line that isn't valid UTF-8 must not end reading.
            let mut reader = BufReader::new(r);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                while matches!(buf.last(), Some(b'\n' | b'\r')) {
                    buf.pop();
                }
                if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(s) = child.stdout.take() {
        read(s, tx.clone());
    }
    if let Some(s) = child.stderr.take() {
        read(s, tx.clone());
    }
    drop(tx);
    let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let work = async {
        while let Some(line) = rx.recv().await {
            on_line(&line);
            tail.push_back(line);
            if tail.len() > 200 {
                tail.pop_front();
            }
        }
        child.wait().await
    };
    let ended = supervise(&mut tree, cancel, tokio::time::timeout(timeout, work)).await;
    match ended {
        Ended::Cancelled => Ok(None),
        Ended::Finished(Ok(Ok(status))) => Ok(Some(CmdOutput {
            code: status.code(),
            stdout: tail.into_iter().collect::<Vec<_>>().join("\n"),
            stderr: String::new(),
        })),
        Ended::Finished(Ok(Err(e))) => Err(CmdError::Io(e)),
        Ended::Finished(Err(_)) => {
            tree.kill_tree();
            Err(CmdError::TimedOut(timeout))
        }
    }
}

// ---------------------------------------------------------------- signals

/// `Biboo.exe --cancel-provision --cancel-event <name>`: sets the installer's event.
/// Returns whether the event was there.
pub fn signal(event: &str) -> bool {
    imp::signal(event)
}

/// Requests `cancel` when the installer's event is set (its Cancel button); at once if it
/// already is.
pub fn watch_event(cancel: &Cancel, event: &str) {
    imp::watch_event(cancel.clone(), event);
}

/// Requests `cancel` when the process that started this one ends (an installer that was
/// closed or killed must not leave a download running in the background).
pub fn watch_parent(cancel: &Cancel) {
    imp::watch_parent(cancel.clone(), Duration::from_millis(500));
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcessId, OpenEventW, OpenProcess, SetEvent, WaitForSingleObject,
        INFINITE,
    };

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const EVENT_MODIFY_STATE: u32 = 0x0002;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn signal(event: &str) -> bool {
        let name = wide(event);
        // SAFETY: valid name; the handle is closed right away.
        unsafe {
            let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            if h.is_null() {
                return false;
            }
            let ok = SetEvent(h) != 0;
            CloseHandle(h);
            ok
        }
    }

    pub fn watch_event(cancel: Cancel, event: &str) {
        let name = wide(event);
        // SAFETY: valid name; opens the installer's manual-reset event (or creates it,
        // not signalled, when run without one); it lives as long as the waiting thread
        // (the process).
        let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        if h.is_null() {
            return;
        }
        let h = h as usize;
        std::thread::spawn(move || {
            // SAFETY: the handle stays open for the life of the process.
            if unsafe { WaitForSingleObject(h as _, INFINITE) } == WAIT_OBJECT_0 {
                cancel.request();
            }
        });
    }

    fn parent_pid() -> Option<u32> {
        // SAFETY: snapshot of the process list, walked with a correctly sized entry and
        // closed afterwards.
        unsafe {
            let me = GetCurrentProcessId();
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap as isize == -1 {
                return None;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut found = None;
            if Process32FirstW(snap, &mut e) != 0 {
                loop {
                    if e.th32ProcessID == me {
                        found = Some(e.th32ParentProcessID);
                        break;
                    }
                    if Process32NextW(snap, &mut e) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
            found
        }
    }

    pub fn watch_parent(cancel: Cancel, _poll: Duration) {
        let Some(pid) = parent_pid() else {
            return;
        };
        // SAFETY: a wait-only handle to the parent, opened while it is alive (it just
        // started us); kept for the life of the watching thread.
        let h = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if h.is_null() {
            return;
        }
        let h = h as usize;
        std::thread::spawn(move || {
            // SAFETY: valid process handle owned by this thread.
            if unsafe { WaitForSingleObject(h as _, INFINITE) } == WAIT_OBJECT_0 {
                tracing::warn!(target: "setup", "the installer is gone; cancelling");
                cancel.request();
            }
        });
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn signal(_event: &str) -> bool {
        false
    }
    pub fn watch_event(_cancel: Cancel, _event: &str) {}
    pub fn watch_parent(_cancel: Cancel, _poll: Duration) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeTree {
        killed: u32,
    }

    impl Tree for FakeTree {
        fn kill_tree(&mut self) {
            self.killed += 1;
        }
    }

    #[tokio::test]
    async fn cancel_ends_the_whole_tree_of_a_running_build() {
        let cancel = Cancel::new();
        let mut tree = FakeTree::default();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            c.request();
        });
        // A build that would run for an hour.
        let out = supervise(
            &mut tree,
            &cancel,
            tokio::time::sleep(Duration::from_secs(3600)),
        )
        .await;
        assert_eq!(out, Ended::Cancelled);
        assert_eq!(tree.killed, 1);
    }

    #[tokio::test]
    async fn a_finished_build_is_not_killed() {
        let cancel = Cancel::new();
        let mut tree = FakeTree::default();
        assert_eq!(
            supervise(&mut tree, &cancel, async { 7 }).await,
            Ended::Finished(7)
        );
        assert_eq!(tree.killed, 0);
        // Cancelled before it started: nothing runs on.
        cancel.request();
        assert_eq!(
            supervise(&mut tree, &cancel, async { 7 }).await,
            Ended::Cancelled
        );
        assert_eq!(tree.killed, 1);
    }

    #[test]
    fn a_request_and_the_lock_cannot_both_win() {
        // Locked first: a later click is ignored, the switch runs to its end.
        let c = Cancel::new();
        assert!(c.lock());
        c.request();
        assert!(!c.is_requested());
        assert!(c.lock());
        // Requested first: the lock is refused, so the caller stops.
        let c = Cancel::new();
        c.request();
        assert!(!c.lock());
        assert!(c.is_requested());
    }

    #[cfg(windows)]
    #[test]
    fn a_click_made_before_the_step_listens_is_not_lost() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::CreateEventW;
        let name = format!(
            "Local\\app.biboo.desktop.test.cancel.{}",
            std::process::id()
        );
        assert!(!signal(&name), "no installer event: nothing to set");
        // The installer's event, as installer.nsi creates it: manual reset, not set.
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: valid name; the handle is closed below.
        let installer = unsafe { CreateEventW(std::ptr::null(), 1, 0, wide.as_ptr()) };
        assert!(!installer.is_null());
        assert!(signal(&name));
        let c = Cancel::new();
        watch_event(&c, &name);
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while !c.is_requested() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(c.is_requested());
        // SAFETY: our own handle.
        unsafe { CloseHandle(installer) };
    }
}
