//! Verify window features against the actual Win32 state and drawing APIs.

use std::time::{Duration, Instant};

use super::*;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindowDisplayAffinity(hwnd: sys::HWND, affinity: *mut sys::DWORD) -> sys::BOOL;
    fn GetIconInfo(icon: isize, info: *mut TestIconInfo) -> i32;
    fn DrawIconEx(
        dc: isize,
        x: i32,
        y: i32,
        icon: isize,
        width: i32,
        height: i32,
        step: u32,
        brush: isize,
        flags: u32,
    ) -> i32;
}

#[repr(C)]
#[derive(Default)]
struct TestIconInfo {
    icon: i32,
    x: u32,
    y: u32,
    mask: isize,
    color: isize,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleBitmap(dc: isize, width: i32, height: i32) -> isize;
    fn SetPixel(dc: isize, x: i32, y: i32, color: u32) -> u32;
    fn GetPixel(dc: isize, x: i32, y: i32) -> u32;
}

fn icon_handle(window: &HiddenWindow) -> isize {
    let hwnd = window.0.inner.hwnd();
    let small = unsafe { sys::SendMessageW(hwnd, sys::WM_GETICON, sys::ICON_SMALL, 0) };
    let big = unsafe { sys::SendMessageW(hwnd, sys::WM_GETICON, sys::ICON_BIG, 0) };
    assert_ne!(small, 0);
    assert_eq!(small, big);
    small
}

fn icon_exists(icon: isize) -> bool {
    let mut info = TestIconInfo::default();
    if unsafe { GetIconInfo(icon, &mut info) } == 0 {
        return false;
    }
    unsafe {
        sys::DeleteObject(info.mask);
        sys::DeleteObject(info.color);
    }
    true
}

fn sample_icon() -> Icon<'static> {
    Icon {
        rgba: vec![
            255, 0, 0, 255, 0, 0, 255, 255, 0, 255, 0, 0, 0, 255, 0, 255, 255, 0, 0, 128, 255, 255,
            255, 255,
        ]
        .into(),
        width: 3,
        height: 2,
    }
}

fn assert_icon_pixels(icon: isize) {
    assert_icon_rendering(
        icon,
        [0x0000FF, 0xFF0000, 0xFFFFFF, 0x00FF00, 0x7F7FFF, 0xFFFFFF],
    );
}

fn assert_icon_rendering(icon: isize, expected: [u32; 6]) {
    unsafe {
        let screen = sys::GetDC(0);
        let dc = sys::CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, 3, 2);
        assert_ne!(dc, 0);
        assert_ne!(bitmap, 0);
        let previous = sys::SelectObject(dc, bitmap);
        for y in 0..2 {
            for x in 0..3 {
                SetPixel(dc, x, y, 0xFFFFFF);
            }
        }
        assert_ne!(DrawIconEx(dc, 0, 0, icon, 3, 2, 0, 0, 3), 0);
        // COLORREF is BGR. Check channel order, top-down rows, full transparency,
        // and alpha blending over white through Windows' actual icon renderer.
        for (index, color) in expected.into_iter().enumerate() {
            let x = index as i32 % 3;
            let y = index as i32 / 3;
            assert_eq!(GetPixel(dc, x, y), color, "icon pixel ({x}, {y})");
        }
        sys::SelectObject(dc, previous);
        sys::DeleteObject(bitmap);
        sys::DeleteDC(dc);
        sys::ReleaseDC(0, screen);
    }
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

fn progress_update(
    status: Option<tauri_runtime::ProgressBarStatus>,
    progress: Option<u64>,
) -> ProgressBarState {
    ProgressBarState {
        status,
        progress,
        desktop_filename: None,
    }
}

#[test]
fn taskbar_progress_native_updates_are_isolated_and_handle_button_ready_messages() {
    use tauri_runtime::ProgressBarStatus;
    let first = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    let second = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    let mut expected = crate::taskbar::Progress::default();
    for status in [
        ProgressBarStatus::Normal,
        ProgressBarStatus::Paused,
        ProgressBarStatus::Error,
        ProgressBarStatus::Indeterminate,
        ProgressBarStatus::None,
    ] {
        first
            .0
            .set_progress_bar(progress_update(Some(status), Some(53)))
            .unwrap();
        expected = expected.updated(progress_update(Some(status), Some(53)));
        assert_eq!(*first.0.inner.taskbar_progress.lock().unwrap(), expected);
        assert_eq!(
            *second.0.inner.taskbar_progress.lock().unwrap(),
            crate::taskbar::Progress::default()
        );
        let message = crate::taskbar::button_created_message();
        assert!((0xC000..=0xFFFF).contains(&message));
        assert_eq!(
            handle_message(&first.0.inner, first.0.inner.hwnd(), message, 0, 0),
            Some(0)
        );
        assert_eq!(*first.0.inner.taskbar_progress.lock().unwrap(), expected);
    }
}

#[test]
fn taskbar_progress_dispatches_workers_and_rejects_destroyed_windows() {
    let window = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    let dispatcher = window.0.clone();
    let worker =
        std::thread::spawn(move || dispatcher.set_progress_bar(progress_update(None, Some(150))));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !worker.is_finished() {
        window.0.inner.shared.drain_tasks();
        assert!(
            Instant::now() < deadline,
            "taskbar progress dispatch timed out"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    worker.join().unwrap().unwrap();
    let expected = crate::taskbar::Progress::default().updated(progress_update(None, Some(100)));
    assert_eq!(*window.0.inner.taskbar_progress.lock().unwrap(), expected);
    window.0.destroy().unwrap();
    assert!(matches!(
        window.0.set_progress_bar(progress_update(None, Some(1))),
        Err(Error::WindowNotFound)
    ));
}

#[test]
fn taskbar_progress_respects_an_existing_multithreaded_com_apartment() {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    std::thread::spawn(|| {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .unwrap();
        let window = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
        window
            .0
            .set_progress_bar(progress_update(None, Some(50)))
            .unwrap();
        drop(window);
        unsafe { CoUninitialize() };
    })
    .join()
    .unwrap();
}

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

#[test]
fn window_icon_builder_clone_sets_both_slots_and_preserves_rgba_pixels() {
    assert!(!MbWindowBuilder::new().has_icon());
    let builder = MbWindowBuilder::new().icon(sample_icon()).unwrap();
    assert!(builder.has_icon());
    let shared = Arc::new(Shared::new("icon-test".into()));
    let pending = PendingWindow::new(builder.clone().visible(false), "icon").unwrap();
    let first = HiddenWindow(
        create_window(
            &shared,
            pending,
            Some(|raw: RawWindow<'_>| {
                for slot in [sys::ICON_SMALL, sys::ICON_BIG] {
                    let icon = unsafe { sys::SendMessageW(raw.hwnd, sys::WM_GETICON, slot, 0) };
                    assert_ne!(icon, 0, "icon must be installed before creation callback");
                }
            }),
        )
        .unwrap()
        .dispatcher,
    );
    let second = HiddenWindow::new(builder.clone(), sys::WDA_NONE);
    let icon = icon_handle(&first);
    assert_eq!(icon_handle(&second), icon);
    assert_icon_pixels(icon);
    drop(first);
    drop(builder);
    assert!(
        icon_exists(icon),
        "second window must retain the shared icon"
    );
    second.0.destroy().unwrap();
    assert!(second.0.inner.icon.lock().unwrap().is_none());
    assert!(
        !icon_exists(icon),
        "destroy must release icons even with a live dispatcher"
    );
}

#[test]
fn window_icon_updates_on_ui_thread_and_releases_replaced_handles() {
    let window = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    window.0.set_icon(sample_icon()).unwrap();
    let original = icon_handle(&window);
    assert_icon_pixels(original);
    let dispatcher = window.0.clone();
    let worker = std::thread::spawn(move || dispatcher.set_icon(sample_icon()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !worker.is_finished() {
        window.0.inner.shared.drain_tasks();
        assert!(Instant::now() < deadline, "icon dispatch timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    worker.join().unwrap().unwrap();
    let updated = icon_handle(&window);
    assert_ne!(updated, original);
    assert!(!icon_exists(original));
    assert_icon_pixels(updated);
    window.0.destroy().unwrap();
    assert!(!icon_exists(updated));
    assert!(matches!(
        window.0.set_icon(sample_icon()),
        Err(Error::WindowNotFound)
    ));
}

#[test]
fn window_icon_rejects_invalid_dimensions_without_replacing_current_icon() {
    let window = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    window.0.set_icon(sample_icon()).unwrap();
    let original = icon_handle(&window);
    for (width, height, data) in [
        (0, 1, vec![]),
        (1, 0, vec![]),
        (1, 1, vec![0; 3]),
        (1, 1, vec![0; 8]),
        (u32::MAX, u32::MAX, vec![]),
    ] {
        let icon = Icon {
            rgba: data.into(),
            width,
            height,
        };
        assert!(matches!(
            MbWindowBuilder::new().icon(icon.clone()),
            Err(Error::InvalidIcon(_))
        ));
        assert!(matches!(
            window.0.set_icon(icon),
            Err(Error::InvalidIcon(_))
        ));
        assert_eq!(icon_handle(&window), original);
    }
}

#[test]
fn window_icon_fully_transparent_pixels_preserve_the_background() {
    let window = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    let mut icon = sample_icon();
    for pixel in icon.rgba.to_mut().as_chunks_mut::<4>().0 {
        pixel[3] = 0;
    }
    window.0.set_icon(icon).unwrap();
    assert_icon_rendering(icon_handle(&window), [0xFFFFFF; 6]);
}

fn mouse_activation(window: &HiddenWindow) -> isize {
    unsafe {
        sys::SendMessageW(
            window.0.inner.hwnd(),
            sys::WM_MOUSEACTIVATE,
            window.0.inner.hwnd() as usize,
            (sys::WM_LBUTTONDOWN as isize) << 16 | sys::HTCLIENT as isize,
        )
    }
}

#[test]
fn focusable_builder_and_config_control_native_click_activation() {
    let default = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    assert_eq!(mouse_activation(&default), 1); // MA_ACTIVATE.
    for builder in [
        MbWindowBuilder::new().focusable(false).focused(true),
        MbWindowBuilder::with_config(&WindowConfig {
            focusable: false,
            focus: true,
            ..Default::default()
        }),
    ] {
        let window = HiddenWindow::new(builder, sys::WDA_NONE);
        let hwnd = window.0.inner.hwnd();
        let style = unsafe { sys::GetWindowLongPtrW(hwnd, sys::GWL_EXSTYLE) };
        assert_ne!(style & sys::WS_EX_NOACTIVATE as isize, 0);
        assert!(!window.0.inner.focused.load(Ordering::SeqCst));
        assert_eq!(mouse_activation(&window), sys::MA_NOACTIVATE);
        let previous = unsafe { sys::GetFocus() };
        window.0.set_focus().unwrap();
        assert_eq!(unsafe { sys::GetFocus() }, previous);
        window.0.set_focusable(true).unwrap();
        assert_eq!(mouse_activation(&window), 1);
        assert_eq!(
            unsafe { sys::GetWindowLongPtrW(hwnd, sys::GWL_EXSTYLE) },
            style & !(sys::WS_EX_NOACTIVATE as isize)
        );
        window.0.set_focusable(false).unwrap();
        assert_eq!(mouse_activation(&window), sys::MA_NOACTIVATE);
    }
}

#[test]
fn focusable_toggle_releases_keyboard_focus_and_can_be_reenabled() {
    let window = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    let hwnd = window.0.inner.hwnd();
    window.0.set_focus().unwrap();
    assert_eq!(unsafe { sys::GetFocus() }, hwnd);
    assert!(window.0.inner.focused.load(Ordering::SeqCst));
    window.0.set_focusable(false).unwrap();
    assert_ne!(unsafe { sys::GetFocus() }, hwnd);
    assert!(!window.0.inner.focused.load(Ordering::SeqCst));
    window.0.set_focus().unwrap();
    assert_ne!(unsafe { sys::GetFocus() }, hwnd);
    window.0.set_focusable(true).unwrap();
    assert_ne!(
        unsafe { sys::GetFocus() },
        hwnd,
        "reenabling must not steal focus"
    );
    window.0.set_focus().unwrap();
    assert_eq!(unsafe { sys::GetFocus() }, hwnd);
}

#[test]
fn focusable_worker_updates_preserve_other_styles_and_reject_destroyed_windows() {
    let window = HiddenWindow::new(MbWindowBuilder::new().skip_taskbar(true), sys::WDA_NONE);
    let hwnd = window.0.inner.hwnd();
    let initial = unsafe { sys::GetWindowLongPtrW(hwnd, sys::GWL_EXSTYLE) };
    for enabled in [false, true] {
        let dispatcher = window.0.clone();
        let worker = std::thread::spawn(move || dispatcher.set_focusable(enabled));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.is_finished() {
            window.0.inner.shared.drain_tasks();
            assert!(Instant::now() < deadline, "focusable dispatch timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
        worker.join().unwrap().unwrap();
        let style = unsafe { sys::GetWindowLongPtrW(hwnd, sys::GWL_EXSTYLE) };
        assert_eq!(style & !(sys::WS_EX_NOACTIVATE as isize), initial);
        assert_eq!(style & sys::WS_EX_NOACTIVATE as isize == 0, enabled);
    }
    window.0.destroy().unwrap();
    assert!(matches!(
        window.0.set_focusable(false),
        Err(Error::WindowNotFound)
    ));
    assert!(matches!(window.0.set_focus(), Err(Error::WindowNotFound)));
    assert!(matches!(window.0.show(), Err(Error::WindowNotFound)));
}

#[test]
fn focusable_false_show_and_maximized_creation_do_not_activate() {
    let controller = HiddenWindow::new(MbWindowBuilder::new(), sys::WDA_NONE);
    controller.0.set_focus().unwrap();
    let active = unsafe { sys::GetActiveWindow() };
    let focused = unsafe { sys::GetFocus() };
    let foreground = unsafe { sys::GetForegroundWindow() };
    let window = HiddenWindow::new(
        MbWindowBuilder::new()
            .focusable(false)
            .position(-32000.0, -32000.0),
        sys::WDA_NONE,
    );
    window.0.show().unwrap();
    assert_eq!(unsafe { sys::GetActiveWindow() }, active);
    assert_eq!(unsafe { sys::GetFocus() }, focused);
    assert_eq!(unsafe { sys::GetForegroundWindow() }, foreground);
    window.0.maximize().unwrap();
    assert!(window.0.is_maximized().unwrap());
    assert_eq!(unsafe { sys::GetActiveWindow() }, active);
    assert_eq!(unsafe { sys::GetFocus() }, focused);
    window.0.unmaximize().unwrap();
    assert!(!window.0.is_maximized().unwrap());
    assert_eq!(unsafe { sys::GetActiveWindow() }, active);
    assert_eq!(unsafe { sys::GetFocus() }, focused);
    window.0.minimize().unwrap();
    assert!(window.0.is_minimized().unwrap());
    window.0.unminimize().unwrap();
    assert!(!window.0.is_minimized().unwrap());
    assert_eq!(unsafe { sys::GetActiveWindow() }, active);
    assert_eq!(unsafe { sys::GetFocus() }, focused);
    // Minimizing can cause the shell to choose another foreground window.
    // Our nonfocusable window must never become that foreground window.
    assert_ne!(unsafe { sys::GetForegroundWindow() }, window.0.inner.hwnd());
    window.0.hide().unwrap();
    let foreground = unsafe { sys::GetForegroundWindow() };
    let shared = Arc::new(Shared::new("no-activate-maximized".into()));
    let pending = PendingWindow::new(
        MbWindowBuilder::new()
            .focusable(false)
            .focused(true)
            .maximized(true)
            .position(-32000.0, -32000.0),
        "no-activate-maximized",
    )
    .unwrap();
    let maximized = HiddenWindow(
        create_window(&shared, pending, None::<fn(RawWindow<'_>)>)
            .unwrap()
            .dispatcher,
    );
    assert!(maximized.0.is_maximized().unwrap());
    assert_eq!(unsafe { sys::GetActiveWindow() }, active);
    assert_eq!(unsafe { sys::GetFocus() }, focused);
    assert_eq!(unsafe { sys::GetForegroundWindow() }, foreground);
    drop(maximized);
    window.0.set_focusable(true).unwrap();
    window.0.set_focus().unwrap();
    assert_eq!(unsafe { sys::GetFocus() }, window.0.inner.hwnd());
}
