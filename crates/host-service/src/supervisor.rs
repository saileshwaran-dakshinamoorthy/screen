use std::{ffi::OsString, os::windows::ffi::OsStrExt, path::Path, sync::mpsc, time::Duration};
use windows::{
    core::{Result, PCWSTR, PWSTR},
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::{
            Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
            JobObjects::*,
            RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken},
            Threading::*,
        },
    },
};
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

const NAME: &str = "RemoteDesktopHost";
define_windows_service!(service_entry, entry);

pub fn dispatch() -> windows_service::Result<()> {
    service_dispatcher::start(NAME, service_entry)
}

fn entry(_: Vec<OsString>) {
    let _ = run();
}

fn status(state: ServiceState, exit: u32) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: if state == ServiceState::Running {
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: ServiceExitCode::Win32(exit),
        checkpoint: 0,
        wait_hint: Duration::ZERO,
        process_id: None,
    }
}

fn run() -> windows_service::Result<()> {
    let (stop, stopped) = mpsc::channel();
    let handle = service_control_handler::register(NAME, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    handle.set_service_status(status(ServiceState::StartPending, 0))?;
    let helper_path = match std::env::current_exe() {
        Ok(path) => path.with_file_name("remote-host.exe"),
        Err(_) => {
            handle.set_service_status(status(ServiceState::Stopped, 2))?;
            return Ok(());
        }
    };
    if !helper_path.is_file() {
        handle.set_service_status(status(ServiceState::Stopped, 2))?;
        return Ok(());
    }
    handle.set_service_status(status(ServiceState::Running, 0))?;
    let mut helper: Option<Helper> = None;
    loop {
        // SAFETY: This query has no pointer parameters or ownership effects.
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        if helper
            .as_ref()
            .is_some_and(|child| child.session != session || !child.running())
        {
            helper.take();
        }
        if helper.is_none() && session != u32::MAX {
            match Helper::launch(&helper_path, session) {
                Ok(child) => helper = Some(child),
                Err(error) => {
                    // Report a service failure instead of silently claiming supervision.
                    handle
                        .set_service_status(status(ServiceState::Stopped, error.code().0 as u32))?;
                    return Ok(());
                }
            }
        }
        match stopped.recv_timeout(Duration::from_secs(1)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    handle.set_service_status(status(ServiceState::StopPending, 0))?;
    drop(helper);
    handle.set_service_status(status(ServiceState::Stopped, 0))
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns one valid kernel handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Environment(*mut core::ffi::c_void);
impl Drop for Environment {
    fn drop(&mut self) {
        // SAFETY: This block came from CreateEnvironmentBlock.
        let _ = unsafe { DestroyEnvironmentBlock(self.0) };
    }
}

struct Helper {
    process: OwnedHandle,
    job: OwnedHandle,
    session: u32,
}

impl Helper {
    fn launch(path: &Path, session: u32) -> Result<Self> {
        let executable: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut command: Vec<_> = format!("\"{}\" --service-helper", path.display())
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut desktop: Vec<_> = "winsta0\\default".encode_utf16().chain(Some(0)).collect();
        // SAFETY: The service runs as SYSTEM. WTS supplies the active user's
        // token. No handles are inherited. The helper runs under that user's
        // identity, and its lifetime is bounded by the service-owned job.
        unsafe {
            let mut token = HANDLE::default();
            WTSQueryUserToken(session, &mut token)?;
            let token = OwnedHandle(token);
            let mut environment = std::ptr::null_mut();
            CreateEnvironmentBlock(&mut environment, Some(token.0), false)?;
            let environment = Environment(environment);
            let job = OwnedHandle(CreateJobObjectW(None, PCWSTR::null())?);
            let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )?;
            let startup = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desktop.as_mut_ptr()),
                ..Default::default()
            };
            let mut info = PROCESS_INFORMATION::default();
            CreateProcessAsUserW(
                Some(token.0),
                PCWSTR(executable.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
                Some(environment.0),
                PCWSTR::null(),
                &startup,
                &mut info,
            )?;
            let process = OwnedHandle(info.hProcess);
            let thread = OwnedHandle(info.hThread);
            if let Err(error) = AssignProcessToJobObject(job.0, process.0) {
                let _ = TerminateProcess(process.0, 1);
                return Err(error);
            }
            if ResumeThread(thread.0) == u32::MAX {
                return Err(windows::core::Error::from_thread());
            }
            Ok(Self {
                process,
                job,
                session,
            })
        }
    }

    fn running(&self) -> bool {
        // SAFETY: The process handle is live and this is a nonblocking wait.
        unsafe {
            WaitForSingleObject(self.process.0, 0) == windows::Win32::Foundation::WAIT_TIMEOUT
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // SAFETY: Terminating this owned job ends only the helper process tree.
        let _ = unsafe { TerminateJobObject(self.job.0, 0) };
    }
}
