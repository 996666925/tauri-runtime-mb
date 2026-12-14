//! Check the engine's actual painted background, without showing a window.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use tauri_runtime::WindowDispatch;
use tauri_runtime::webview::{PendingWebview, WebviewAttributes};
use tauri_runtime::window::{PendingWindow, RawWindow, WindowBuilder};
use tauri_utils::config::WebviewUrl;

use super::*;
use crate::window::{MbWindowBuilder, create_window};

#[link(name = "gdi32")]
unsafe extern "system" {
    fn GetPixel(hdc: isize, x: i32, y: i32) -> u32;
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
        assert!(Instant::now() < deadline, "background regression timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn assert_background(dispatcher: &MbWebviewDispatcher<()>, Color(r, g, b, _): Color) {
    // GetPixel returns COLORREF (0x00BBGGRR), unlike mbViewSettings (0x00RRGGBB).
    let expected = u32::from_le_bytes([r, g, b, 0]);
    let mut actual = None;
    pump_until(|| {
        dispatcher.inner.window.shared.drain_tasks();
        actual = dispatcher
            .inner
            .webview
            .with_locked_dc(|hdc| unsafe { GetPixel(hdc, 20, 20) });
        actual == Some(expected)
    });
    assert_eq!(actual, Some(expected));
}

fn eval(dispatcher: &MbWebviewDispatcher<()>, script: &str) {
    let (tx, rx) = mpsc::channel();
    dispatcher
        .inner
        .webview
        .eval_with_callback(script, move |value| {
            let _ = tx.send(value);
        });
    pump_until(|| rx.try_recv().is_ok());
}

#[test]
#[ignore = "loads the bundled mb132 DLL and reads its painted pixels"]
fn native_background_color_creation_update_reset_and_css() {
    // Each engine test needs its own process because initialization is bound
    // to the first UI thread, while the harness creates a new thread per test.
    const CHILD_ENV: &str = "MB_BACKGROUND_TEST_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/native-background-test");
        std::fs::create_dir_all(&directory).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "webview::tests::native_background_color_creation_update_reset_and_css",
                "--include-ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .current_dir(directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "background regression failed ({}):\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dll_path = mb132::sys::dll_path_from_env().unwrap_or_else(|| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mb132-sys/vendor")
            .join(mb132::sys::DLL_NAME)
    });
    mb132::init(mb132::InitOptions {
        dll_path,
        ..Default::default()
    })
    .unwrap();
    let shared = Arc::new(Shared::<()>::new("background-regression".into()));
    let pending = PendingWindow::new(
        MbWindowBuilder::new()
            .visible(false)
            .focused(false)
            .inner_size(160.0, 120.0),
        "background-regression",
    )
    .unwrap();
    let window = create_window(&shared, pending, None::<fn(RawWindow<'_>)>)
        .unwrap()
        .dispatcher;
    let url = "http://background-test.localhost/";
    let initial = Color(23, 79, 151, 255);
    let attributes = WebviewAttributes::new(WebviewUrl::External(url.parse().unwrap()))
        .background_color(initial);
    let mut pending =
        PendingWebview::new(attributes, crate::MbWebviewAttributes, "background").unwrap();
    pending.url = url.into();
    pending.register_uri_scheme_protocol("background-test", |_, _, respond| {
        respond(
            http::Response::builder()
                .header("Content-Type", "text/html")
                .body(std::borrow::Cow::Borrowed(
                    b"<!doctype html><title>Background regression</title>".as_slice(),
                ))
                .unwrap(),
        );
    });
    let (loaded_tx, loaded_rx) = mpsc::channel();
    pending.on_page_load_handler = Some(Box::new(move |_, event| {
        if matches!(event, tauri_runtime::webview::PageLoadEvent::Finished) {
            let _ = loaded_tx.send(());
        }
    }));
    let dispatcher = create_webview_in_window(&window.inner, pending).unwrap();
    pump_until(|| loaded_rx.try_recv().is_ok());
    assert_background(&dispatcher, initial);

    let changed = Color(181, 47, 93, 255);
    dispatcher.set_background_color(Some(changed)).unwrap();
    assert_background(&dispatcher, changed);
    // Nonzero alpha follows Tauri's Windows behavior: use an opaque color.
    dispatcher
        .set_background_color(Some(Color(31, 137, 67, 80)))
        .unwrap();
    assert_background(&dispatcher, Color(31, 137, 67, 255));
    dispatcher.set_background_color(None).unwrap();
    assert_background(&dispatcher, Color(255, 255, 255, 255));

    eval(
        &dispatcher,
        "document.documentElement.style.background = 'rgb(11, 37, 83)'",
    );
    dispatcher.set_background_color(Some(changed)).unwrap();
    assert_background(&dispatcher, Color(11, 37, 83, 255));
    eval(
        &dispatcher,
        "document.documentElement.style.background = ''",
    );
    assert_background(&dispatcher, changed);

    // Exercise calls from a worker while the owning thread drains dispatches.
    let worker_dispatcher = dispatcher.clone();
    let worker = std::thread::spawn(move || worker_dispatcher.set_background_color(Some(initial)));
    pump_until(|| {
        shared.drain_tasks();
        worker.is_finished()
    });
    worker.join().unwrap().unwrap();
    assert_background(&dispatcher, initial);

    dispatcher.reload().unwrap();
    pump_until(|| loaded_rx.try_recv().is_ok());
    assert_background(&dispatcher, initial);

    let error = dispatcher
        .set_background_color(Some(Color(0, 0, 0, 0)))
        .unwrap_err();
    assert!(error.to_string().contains("not supported"));
    assert_background(&dispatcher, initial);
    dispatcher.set_background_color(None).unwrap();
    dispatcher.reload().unwrap();
    pump_until(|| loaded_rx.try_recv().is_ok());
    assert_background(&dispatcher, Color(255, 255, 255, 255));
    // The engine's focus API must respect the owning window's focus policy.
    for focusable in [false, true, false] {
        window.set_focusable(focusable).unwrap();
        dispatcher.set_focus().unwrap();
        let (tx, rx) = mpsc::channel();
        dispatcher
            .inner
            .webview
            .eval_with_callback("String(document.hasFocus())", move |value| {
                tx.send(value).unwrap();
            });
        let mut actual = None;
        pump_until(|| {
            actual = rx.try_recv().ok();
            actual.is_some()
        });
        assert_eq!(
            actual.as_deref(),
            Some(if focusable { "true" } else { "false" })
        );
    }
    dispatcher.inner.webview.destroy();
    unsafe {
        sys::DestroyWindow(window.inner.hwnd());
    }
}
