//! Native HTML select popup placement regression.

use super::*;
use crate::window::{MbWindowBuilder, create_window};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tauri_runtime::WindowDispatch;
use tauri_runtime::webview::WebviewAttributes;
use tauri_runtime::window::{PendingWindow, RawWindow, WindowBuilder};
use tauri_utils::config::WebviewUrl;

type NativeWindow = (isize, String, (i32, i32, i32, i32));

struct CursorPosition(sys::POINT);

impl CursorPosition {
    fn save() -> Self {
        let mut point = sys::POINT::default();
        unsafe { sys::GetCursorPos(&mut point) };
        Self(point)
    }
}

impl Drop for CursorPosition {
    fn drop(&mut self) {
        unsafe { sys::SetCursorPos(self.0.x, self.0.y) };
    }
}

fn windows() -> Vec<NativeWindow> {
    unsafe extern "system" fn collect(hwnd: isize, param: isize) -> i32 {
        let mut process = 0;
        unsafe { sys::GetWindowThreadProcessId(hwnd, &mut process) };
        if process == std::process::id() && unsafe { sys::IsWindowVisible(hwnd) } != 0 {
            let mut name = [0u16; 256];
            let len = unsafe { sys::GetClassNameW(hwnd, name.as_mut_ptr(), 256) };
            let result = unsafe { &mut *(param as *mut Vec<NativeWindow>) };
            result.push((
                hwnd,
                String::from_utf16_lossy(&name[..len as usize]),
                sys::window_rect(hwnd),
            ));
        }
        1
    }
    let mut result: Vec<NativeWindow> = Vec::new();
    unsafe { sys::EnumWindows(Some(collect), &mut result as *mut _ as isize) };
    result
}

fn pump_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        unsafe {
            let mut message = sys::MSG::default();
            while sys::PeekMessageW(&mut message, 0, 0, 0, sys::PM_REMOVE) != 0 {
                sys::TranslateMessage(&message);
                sys::DispatchMessageW(&message);
            }
        }
        if condition() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "popup regression timed out; windows={:?}",
            windows()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn evaluate(view: &mb132::WebView, script: &str) -> String {
    let (tx, rx) = mpsc::channel();
    view.eval_with_callback(script, move |value| {
        let _ = tx.send(value);
    });
    let mut result = None;
    pump_until(|| {
        result = rx.try_recv().ok();
        result.is_some()
    });
    result.unwrap()
}

#[test]
#[ignore = "loads the bundled DLL and opens a native select popup on the desktop"]
fn native_select_popup_tracks_control_screen_coordinates() {
    const CHILD: &str = "MB_POPUP_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let directory =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/native-popup-test");
        std::fs::create_dir_all(&directory).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "webview::popup_tests::native_select_popup_tracks_control_screen_coordinates",
                "--include-ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .current_dir(directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "popup regression failed ({}):\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    mb132::init(mb132::InitOptions {
        dll_path: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mb132-sys/vendor")
            .join(mb132::sys::DLL_NAME),
        ..Default::default()
    })
    .unwrap();
    let shared = Arc::new(Shared::<()>::new("select-popup-regression".into()));
    let pending = PendingWindow::new(
        MbWindowBuilder::new()
            .visible(false)
            .focused(false)
            .inner_size(720.0, 480.0)
            .position(120.0, 100.0),
        "popup",
    )
    .unwrap();
    let window = create_window(&shared, pending, None::<fn(RawWindow<'_>)>)
        .unwrap()
        .dispatcher;
    let url = "http://popup-test.localhost/";
    let mut pending = PendingWebview::new(
        WebviewAttributes::new(WebviewUrl::External(url.parse().unwrap())),
        crate::MbWebviewAttributes,
        "popup",
    )
    .unwrap();
    pending.url = url.into();
    pending.register_uri_scheme_protocol("popup-test", |_, _, respond| {
        respond(http::Response::builder().header("Content-Type", "text/html")
            .body(std::borrow::Cow::Borrowed(br#"<!doctype html><style>select {position:absolute;left:300px;top:220px;width:180px;height:40px;font:18px sans-serif}</style><select id="choice"><option>Normal</option><option>Working</option><option>Paused</option><option>Error</option><option>Clear</option></select>"#.as_slice())).unwrap());
    });
    let (tx, rx) = mpsc::channel();
    pending.on_page_load_handler = Some(Box::new(move |_, event| {
        if matches!(event, PageLoadEvent::Finished) {
            let _ = tx.send(());
        }
    }));
    let dispatcher = create_webview_in_window(&window.inner, pending).unwrap();
    pump_until(|| rx.try_recv().is_ok());
    window.show().unwrap();
    window.set_focus().unwrap();
    unsafe { sys::SetForegroundWindow(window.inner.hwnd()) };
    let ready = Instant::now() + Duration::from_millis(1000);
    pump_until(|| Instant::now() >= ready);
    // Wait for the engine's physical viewport resize and its DPR report.
    pump_until(|| {
        let metrics: Vec<f64> = serde_json::from_str(&evaluate(
            &dispatcher.inner.webview,
            "JSON.stringify([innerWidth,devicePixelRatio])",
        ))
        .unwrap();
        let (_, _, width, _) = sys::client_rect(window.inner.hwnd());
        (metrics[0] * metrics[1] - f64::from(width)).abs() <= 2.0
            && (dispatcher.inner.device_pixel_ratio() - metrics[1]).abs() < 0.01
    });
    let _cursor = CursorPosition::save();
    for selected_index in [2, 3] {
        window.set_focus().unwrap();
        let metrics: Vec<f64> = serde_json::from_str(&evaluate(&dispatcher.inner.webview,
        "JSON.stringify((function(){var r=document.getElementById('choice').getBoundingClientRect();return [r.x,r.y,r.width,r.height,devicePixelRatio,innerWidth,innerHeight]})())")).unwrap();
        let dpr = metrics[4];
        let mut origin = sys::POINT::default();
        unsafe { sys::ClientToScreen(window.inner.hwnd(), &mut origin) };
        eprintln!(
            "host origin=({},{}), dpi={}, metrics={metrics:?}",
            origin.x,
            origin.y,
            window.inner.scale_factor()
        );
        let before = windows();
        let x = ((metrics[0] + metrics[2] / 2.0) * dpr).round() as i32;
        let y = ((metrics[1] + metrics[3] / 2.0) * dpr).round() as i32;
        let point = (x as u16 as usize | ((y as u16 as usize) << 16)) as isize;
        unsafe {
            sys::SendMessageW(window.inner.hwnd(), sys::WM_LBUTTONDOWN, 1, point);
            sys::SendMessageW(window.inner.hwnd(), sys::WM_LBUTTONUP, 0, point);
        }
        let mut popup = None;
        pump_until(|| {
            popup = windows()
                .into_iter()
                .find(|(hwnd, _, _)| !before.iter().any(|(existing, _, _)| existing == hwnd));
            popup.is_some()
        });
        let popup = popup.unwrap();
        eprintln!("popup={popup:?}");
        assert!(crate::popup::belongs_to(window.inner.hwnd(), popup.0));
        let ready = Instant::now() + Duration::from_millis(500);
        pump_until(|| Instant::now() >= ready);
        let expected_left = origin.x + (metrics[0] * dpr).round() as i32;
        let expected_top = origin.y + ((metrics[1] + metrics[3]) * dpr).round() as i32;
        let expected_width = (metrics[2] * dpr).round() as i32;
        assert!(
            (popup.2.0 - expected_left).abs() <= 4,
            "popup left={} expected={expected_left}",
            popup.2.0
        );
        assert!(
            (popup.2.2 - expected_width).abs() <= 4,
            "popup width={} expected={expected_width}",
            popup.2.2
        );
        assert!(
            (popup.2.1 - expected_top).abs() <= 4,
            "popup top={} expected={expected_top}",
            popup.2.1
        );
        let row = popup.2.3 / 5;
        // Miniblink polls GetCursorPos for mouse-leave detection. Keep the cursor
        // in the popup even though input is sent directly to its native procedure.
        unsafe {
            sys::SetCursorPos(
                popup.2.0 + popup.2.2 / 2,
                popup.2.1 + row * selected_index + row / 2,
            );
        }
        let x = popup.2.2 / 2;
        let y = row * selected_index + row / 2;
        let point = (x as u16 as usize | ((y as u16 as usize) << 16)) as isize;
        for (message, flags) in [
            (sys::WM_MOUSEMOVE, 0),
            (sys::WM_LBUTTONDOWN, 1),
            (sys::WM_LBUTTONUP, 0),
        ] {
            unsafe { sys::SendMessageW(popup.0, message, flags, point) };
            let ready = Instant::now() + Duration::from_millis(150);
            pump_until(|| Instant::now() >= ready);
        }
        let selected = evaluate(
            &dispatcher.inner.webview,
            "String(document.getElementById('choice').selectedIndex)",
        );
        eprintln!("selected={selected}");
        assert_eq!(selected, selected_index.to_string());
        pump_until(|| !windows().iter().any(|(hwnd, _, _)| *hwnd == popup.0));
        // Move the host before reopening, so cached screen origins cannot pass.
        if selected_index == 2 {
            unsafe {
                sys::SetWindowPos(
                    window.inner.hwnd(),
                    0,
                    280,
                    200,
                    0,
                    0,
                    sys::SWP_NOSIZE | sys::SWP_NOZORDER | sys::SWP_NOACTIVATE,
                );
            }
        }
    }
    window.destroy().unwrap();
}
