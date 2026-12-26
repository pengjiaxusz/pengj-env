use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[cfg(target_os = "windows")]
const WINDOWS_SERVICE_NAME: &str = "pengj-env";

#[cfg(any(target_os = "windows", test))]
const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: i32 = 1063;

#[cfg(any(target_os = "windows", test))]
#[must_use]
pub const fn is_not_started_by_scm_error(raw_os_error: Option<i32>) -> bool {
    matches!(raw_os_error, Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScmLaunchOutcome {
    #[cfg_attr(not(target_os = "windows"), expect(dead_code))]
    HandledByScm,
    NotStartedByScm,
}

#[derive(Clone)]
pub struct ScmStopSignals {
    pub stop: Arc<AtomicBool>,
    pub os_shutdown: Arc<AtomicBool>,
}

#[cfg(target_os = "windows")]
pub fn try_run_as_windows_service<F>(runner: F) -> Result<ScmLaunchOutcome, String>
where
    F: FnOnce(ScmStopSignals) -> Result<(), String> + Send + 'static,
{
    use std::ffi::OsString;
    use std::sync::atomic::Ordering;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::{define_windows_service, service_dispatcher};

    type ServiceRunner = Box<dyn FnOnce(ScmStopSignals) -> Result<(), String> + Send + 'static>;

    static PENDING_RUNNER: OnceLock<Mutex<Option<ServiceRunner>>> = OnceLock::new();
    static RUN_RESULT: OnceLock<Mutex<Option<Result<(), String>>>> = OnceLock::new();

    let runner_slot = PENDING_RUNNER.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = runner_slot.lock() {
        *guard = Some(Box::new(runner));
    }

    fn service_main_impl(_args: Vec<OsString>) {
        let signals = ScmStopSignals {
            stop: Arc::new(AtomicBool::new(false)),
            os_shutdown: Arc::new(AtomicBool::new(false)),
        };
        let stop_signal = Arc::clone(&signals.stop);
        let os_shutdown_signal = Arc::clone(&signals.os_shutdown);

        let Ok(status_handle) =
            service_control_handler::register(WINDOWS_SERVICE_NAME, move |event| match event {
                ServiceControl::Stop => {
                    stop_signal.store(true, Ordering::SeqCst);
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Shutdown => {
                    os_shutdown_signal.store(true, Ordering::SeqCst);
                    stop_signal.store(true, Ordering::SeqCst);
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            })
        else {
            return;
        };

        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Running,
            controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });

        let task_fn = PENDING_RUNNER
            .get()
            .and_then(|m| m.lock().ok())
            .and_then(|mut g| g.take());
        let outcome = match task_fn {
            Some(f) => f(signals),
            None => Err(String::from(
                "windows SCM service runner was not initialized",
            )),
        };

        let exit_code = if outcome.is_ok() {
            ServiceExitCode::Win32(0)
        } else {
            ServiceExitCode::ServiceSpecific(1)
        };
        if let Ok(mut guard) = RUN_RESULT.get_or_init(|| Mutex::new(None)).lock() {
            *guard = Some(outcome);
        }

        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Stopped,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code,
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });
    }

    define_windows_service!(ffi_service_main, service_main_impl);

    match service_dispatcher::start(WINDOWS_SERVICE_NAME, ffi_service_main) {
        Ok(()) => {
            if let Some(lock) = RUN_RESULT.get()
                && let Ok(mut guard) = lock.lock()
                && let Some(Err(err)) = guard.take()
            {
                return Err(err);
            }
            Ok(ScmLaunchOutcome::HandledByScm)
        }
        Err(windows_service::Error::Winapi(io_err))
            if is_not_started_by_scm_error(io_err.raw_os_error()) =>
        {
            if let Ok(mut guard) = runner_slot.lock() {
                let _ = guard.take();
            }
            Ok(ScmLaunchOutcome::NotStartedByScm)
        }
        Err(err) => Err(format!("windows SCM dispatcher failed: {err}")),
    }
}

#[cfg(not(target_os = "windows"))]
pub fn try_run_as_windows_service<F>(_runner: F) -> Result<ScmLaunchOutcome, String>
where
    F: FnOnce(ScmStopSignals) -> Result<(), String> + Send + 'static,
{
    Ok(ScmLaunchOutcome::NotStartedByScm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_win32_error_1063_for_console_fallback() {
        assert!(is_not_started_by_scm_error(Some(1063)));
        assert!(!is_not_started_by_scm_error(Some(5)));
        assert!(!is_not_started_by_scm_error(None));
    }

    #[test]
    fn non_scm_environment_falls_back_cleanly() {
        let outcome = try_run_as_windows_service(|_stop| Ok(()))
            .expect("fallback should not error in test harness");
        assert_eq!(outcome, ScmLaunchOutcome::NotStartedByScm);
    }
}
