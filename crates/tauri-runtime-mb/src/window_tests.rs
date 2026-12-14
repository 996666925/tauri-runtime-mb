//! Verify content protection against the actual Win32 window state.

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
