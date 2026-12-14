//! Verify content protection against the actual Win32 window state.

use std::time::{Duration, Instant};

use super::*;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindowDisplayAffinity(hwnd: sys::HWND, affinity: *mut sys::DWORD) -> sys::BOOL;
}

fn affinity(hwnd: isize) -> u32 {
    let mut value = u32::MAX;
    assert_ne!(
        unsafe { GetWindowDisplayAffinity(hwnd, &mut value) },
        0,
        "GetWindowDisplayAffinity: {}",
        std::io::Error::last_os_error()
    );
    value
}

struct HiddenWindow(MbWindowDispatcher<()>);

impl HiddenWindow {
    fn new(builder: MbWindowBuilder, expected: u32) -> Self {
        let shared = Arc::new(Shared::new("content-protection-test".into()));
        let pending =
            PendingWindow::new(builder.visible(false).focused(false), "protected").unwrap();
        let window = create_window(
            &shared,
            pending,
            Some(move |window: RawWindow<'_>| {
                assert_eq!(affinity(window.hwnd), expected);
                assert_eq!(unsafe { sys::IsWindowVisible(window.hwnd) }, 0);
            }),
        )
        .unwrap();
        Self(window.dispatcher)
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        if !self.0.inner.destroyed.load(Ordering::SeqCst) {
            unsafe { sys::DestroyWindow(self.0.inner.hwnd()) };
        }
    }
}

#[test]
fn content_protection_applies_before_creation_callback_and_toggles_per_window() {
    let protected = if sys::windows_build_number() >= 19041 {
        sys::WDA_EXCLUDEFROMCAPTURE
    } else {
        1 // WDA_MONITOR on older Windows.
    };
    let default = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    for builder in [
        MbWindowBuilder::new().content_protected(true),
        MbWindowBuilder::with_config(&WindowConfig {
            content_protected: true,
            ..Default::default()
        }),
    ] {
        let window = HiddenWindow::new(builder, protected);
        for enabled in [false, true, true, false] {
            window.0.set_content_protected(enabled).unwrap();
            assert_eq!(
                affinity(window.0.inner.hwnd()),
                if enabled { protected } else { sys::WDA_NONE }
            );
            assert_eq!(affinity(default.0.inner.hwnd()), sys::WDA_NONE);
        }
    }
}

#[test]
fn content_protection_from_worker_thread_reaches_native_window() {
    let window = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    for enabled in [true, false] {
        let dispatcher = window.0.clone();
        let worker = std::thread::spawn(move || dispatcher.set_content_protected(enabled));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.is_finished() {
            window.0.inner.shared.drain_tasks();
            assert!(
                Instant::now() < deadline,
                "window thread dispatch timed out"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        worker.join().unwrap().unwrap();
        assert_eq!(affinity(window.0.inner.hwnd()) != sys::WDA_NONE, enabled);
    }
}

#[test]
fn content_protection_reports_native_errors_and_rejects_destroyed_windows() {
    // A null HWND cannot be protected; propagate the native failure to callers.
    assert!(matches!(
        set_content_protection(0, true),
        Err(Error::CreateWindow(_))
    ));
    let window = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    window.0.destroy().unwrap();
    for enabled in [true, false] {
        assert!(matches!(
            window.0.set_content_protected(enabled),
            Err(Error::WindowNotFound)
        ));
    }
}
