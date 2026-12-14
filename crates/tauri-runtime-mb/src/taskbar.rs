//! Windows taskbar progress. COM interfaces stay on the calling UI thread.

use std::sync::OnceLock;

use tauri_runtime::{Error, ProgressBarState, ProgressBarStatus, Result};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::UI::Shell::{
    ITaskbarList3, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED,
    TBPFLAG, TaskbarList,
};

use crate::sys;

pub(crate) fn button_created_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe {
        sys::RegisterWindowMessageW(sys::wide("TaskbarButtonCreated").as_ptr())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Progress {
    status: TBPFLAG,
    progress: Option<u64>,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            status: TBPF_NOPROGRESS,
            progress: None,
        }
    }
}

impl Progress {
    pub(crate) fn updated(self, update: ProgressBarState) -> Self {
        let mut next = self;
        if let Some(value) = update.progress {
            next.progress = Some(value.min(100));
            // Match SetProgressValue: a value starts determinate progress when
            // the old state was hidden or indeterminate.
            if matches!(next.status, TBPF_NOPROGRESS | TBPF_INDETERMINATE) {
                next.status = TBPF_NORMAL;
            }
        }
        if let Some(status) = update.status {
            next.status = match status {
                ProgressBarStatus::None => TBPF_NOPROGRESS,
                ProgressBarStatus::Normal => TBPF_NORMAL,
                ProgressBarStatus::Indeterminate => TBPF_INDETERMINATE,
                ProgressBarStatus::Paused => TBPF_PAUSED,
                ProgressBarStatus::Error => TBPF_ERROR,
            };
        }
        next
    }

    pub(crate) fn apply(self, hwnd: isize) -> Result<()> {
        with_taskbar(|taskbar| self.apply_to(&NativeProgress { taskbar, hwnd }))
            .map_err(|error| Error::CreateWindow(Box::new(error)))
    }

    fn apply_to(self, taskbar: &impl ProgressApi) -> windows::core::Result<()> {
        // Setting a value after None/Indeterminate would show a normal bar.
        // Always apply the requested state last so explicit states take priority.
        if let Some(value) = self.progress {
            taskbar.value(value)?;
        }
        taskbar.state(self.status)
    }
}

trait ProgressApi {
    fn value(&self, value: u64) -> windows::core::Result<()>;
    fn state(&self, state: TBPFLAG) -> windows::core::Result<()>;
}

struct NativeProgress<'a> {
    taskbar: &'a ITaskbarList3,
    hwnd: isize,
}

impl ProgressApi for NativeProgress<'_> {
    fn value(&self, value: u64) -> windows::core::Result<()> {
        unsafe {
            self.taskbar
                .SetProgressValue(sys::to_win32_hwnd(self.hwnd), value, 100)
        }
    }

    fn state(&self, state: TBPFLAG) -> windows::core::Result<()> {
        unsafe {
            self.taskbar
                .SetProgressState(sys::to_win32_hwnd(self.hwnd), state)
        }
    }
}

fn with_taskbar(
    apply: impl FnOnce(&ITaskbarList3) -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    // Balance S_OK and S_FALSE, and respect an apartment the engine or host has
    // already initialized in another mode. Never move a COM interface across threads.
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if initialized != RPC_E_CHANGED_MODE {
        initialized.ok()?;
    }
    struct Apartment(bool);
    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _apartment = Apartment(initialized.is_ok());
    let taskbar: ITaskbarList3 =
        unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)? };
    unsafe { taskbar.HrInit()? };
    apply(&taskbar)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn update(status: Option<ProgressBarStatus>, progress: Option<u64>) -> ProgressBarState {
        ProgressBarState {
            status,
            progress,
            desktop_filename: None,
        }
    }

    #[test]
    fn partial_updates_preserve_values_and_explicit_states_take_priority() {
        let initial = Progress::default();
        let normal = initial.updated(update(None, Some(37)));
        assert_eq!(normal.status, TBPF_NORMAL);
        for (status, native) in [
            (ProgressBarStatus::None, TBPF_NOPROGRESS),
            (ProgressBarStatus::Normal, TBPF_NORMAL),
            (ProgressBarStatus::Indeterminate, TBPF_INDETERMINATE),
            (ProgressBarStatus::Paused, TBPF_PAUSED),
            (ProgressBarStatus::Error, TBPF_ERROR),
        ] {
            let next = normal.updated(update(Some(status), None));
            assert_eq!(next.status, native);
            assert_eq!(next.progress, Some(37));
            assert_eq!(next.updated(update(None, None)), next);
            let clamped = next.updated(update(Some(status), Some(u64::MAX)));
            assert_eq!(clamped.progress, Some(100));
            assert_eq!(clamped.status, native);
        }
        for state in [TBPF_NOPROGRESS, TBPF_INDETERMINATE] {
            let next = Progress {
                status: state,
                progress: Some(37),
            }
            .updated(update(None, Some(0)));
            assert_eq!(next.status, TBPF_NORMAL);
            assert_eq!(next.progress, Some(0));
        }
        let paused = normal.updated(update(Some(ProgressBarStatus::Paused), None));
        assert_eq!(paused.updated(update(None, Some(80))).status, TBPF_PAUSED);
    }

    #[derive(Debug, PartialEq)]
    enum Call {
        Value(u64),
        State(TBPFLAG),
    }

    #[derive(Default)]
    struct Recorder {
        calls: RefCell<Vec<Call>>,
        fail: bool,
    }

    impl ProgressApi for Recorder {
        fn value(&self, value: u64) -> windows::core::Result<()> {
            self.calls.borrow_mut().push(Call::Value(value));
            if self.fail {
                Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x80004005u32 as i32,
                )))
            } else {
                Ok(())
            }
        }

        fn state(&self, state: TBPFLAG) -> windows::core::Result<()> {
            self.calls.borrow_mut().push(Call::State(state));
            Ok(())
        }
    }

    #[test]
    fn native_call_order_keeps_hidden_and_indeterminate_states_and_propagates_failures() {
        for status in [TBPF_NOPROGRESS, TBPF_INDETERMINATE, TBPF_PAUSED, TBPF_ERROR] {
            let recorder = Recorder::default();
            let progress = Progress {
                status,
                progress: Some(45),
            };
            progress.apply_to(&recorder).unwrap();
            assert_eq!(
                *recorder.calls.borrow(),
                [Call::Value(45), Call::State(status)]
            );
            let failed = Recorder {
                fail: true,
                ..Default::default()
            };
            assert!(progress.apply_to(&failed).is_err());
            assert_eq!(*failed.calls.borrow(), [Call::Value(45)]);
        }
    }
}
