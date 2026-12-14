//! Correct mb132's CSS-pixel popup bounds before Windows creates its HWND.
//!
//! RenderWidgetHostImpl::ShowPopup adds unscaled Blink bounds to the physical
//! host origin. The engine's mbSetDeviceParameter is a stub, so fix that ABI
//! boundary while retaining the engine's native popup and input handling.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tauri_runtime::{Error, Result};

use crate::sys;

type Metrics = Rc<dyn Fn() -> Option<f64>>;

#[derive(Default)]
struct Popups {
    hook: isize,
    hosts: HashMap<isize, Metrics>,
    owners: HashMap<isize, isize>,
}

impl Drop for Popups {
    fn drop(&mut self) {
        if self.hook != 0 {
            unsafe { sys::UnhookWindowsHookEx(self.hook) };
        }
    }
}

thread_local! {
    static POPUPS: RefCell<Popups> = RefCell::new(Popups::default());
}

/// Called on the window's UI thread. Metrics use a weak view reference.
pub(crate) fn register(host: isize, metrics: impl Fn() -> Option<f64> + 'static) -> Result<()> {
    POPUPS.with(|state| {
        let mut state = state.borrow_mut();
        if state.hook == 0 {
            state.hook = unsafe {
                sys::SetWindowsHookExW(sys::WH_CBT, Some(on_create), 0, sys::current_thread_id())
            };
            if state.hook == 0 {
                return Err(Error::CreateWebview(Box::new(
                    std::io::Error::last_os_error(),
                )));
            }
        }
        state.hosts.insert(host, Rc::new(metrics));
        Ok(())
    })
}

pub(crate) fn unregister(host: isize) {
    POPUPS.with(|state| {
        let mut state = state.borrow_mut();
        state.hosts.remove(&host);
        state.owners.retain(|_, owner| *owner != host);
        if state.hosts.is_empty() && state.hook != 0 {
            unsafe { sys::UnhookWindowsHookEx(state.hook) };
            state.hook = 0;
        }
    });
}

pub(crate) fn belongs_to(host: isize, popup: isize) -> bool {
    POPUPS
        .try_with(|state| {
            state
                .try_borrow()
                .is_ok_and(|state| state.owners.get(&popup) == Some(&host))
        })
        .unwrap_or(false)
}

fn physical_bounds(create: &mut sys::CREATESTRUCTW, origin: sys::POINT, scale: f64) {
    // ShowPopup adds only ClientToScreen(host, 0), not mbSetHandleOffset
    // (which is also a stub in mb132). Scale relative to that same origin.
    create.x = origin
        .x
        .saturating_add(((f64::from(create.x) - f64::from(origin.x)) * scale).round() as i32);
    create.y = origin
        .y
        .saturating_add(((f64::from(create.y) - f64::from(origin.y)) * scale).round() as i32);
    create.cx = (create.cx as f64 * scale).round().max(1.0) as i32;
    create.cy = (create.cy as f64 * scale).round().max(1.0) as i32;
}

#[repr(C)]
struct CbtCreateWindow {
    create: *mut sys::CREATESTRUCTW,
    insert_after: isize,
}

unsafe extern "system" fn on_create(code: i32, wparam: usize, lparam: isize) -> isize {
    const HCBT_CREATEWND: i32 = 3;
    const HCBT_DESTROYWND: i32 = 4;
    if code == HCBT_DESTROYWND {
        let _ = POPUPS.try_with(|state| {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.owners.remove(&(wparam as isize));
            }
        });
    }
    if code == HCBT_CREATEWND && lparam != 0 {
        let cbt = unsafe { &mut *(lparam as *mut CbtCreateWindow) };
        if let Some(create) = unsafe { cbt.create.as_mut() } {
            let mut name = [0u16; 64];
            let len = unsafe {
                sys::GetClassNameW(wparam as isize, name.as_mut_ptr(), name.len() as i32)
            };
            // The engine also uses this class for normal web windows. Its
            // select popups specifically have WS_POPUP and WS_EX_NOACTIVATE.
            if create.style as u32 & sys::WS_POPUP != 0
                && create.dwExStyle & sys::WS_EX_NOACTIVATE != 0
                && name[..len.max(0) as usize]
                    .iter()
                    .copied()
                    .eq("_WebWindow_".encode_utf16())
            {
                let host = unsafe { sys::GetFocus() };
                let metrics = POPUPS
                    .try_with(|state| state.try_borrow().ok()?.hosts.get(&host).cloned())
                    .ok()
                    .flatten();
                if let Some(scale) = metrics.and_then(|metrics| metrics()) {
                    let mut origin = sys::POINT::default();
                    if scale.is_finite()
                        && scale > 0.0
                        && unsafe { sys::ClientToScreen(host, &mut origin) } != 0
                    {
                        physical_bounds(create, origin, scale);
                        let _ = POPUPS.try_with(|state| {
                            if let Ok(mut state) = state.try_borrow_mut() {
                                state.owners.insert(wparam as isize, host);
                            }
                        });
                    }
                }
            }
        }
    }
    unsafe { sys::CallNextHookEx(0, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_bounds_convert_from_css_to_physical_pixels() {
        let mut popup = sys::CREATESTRUCTW {
            x: 522,
            y: 612,
            cx: 180,
            cy: 147,
            ..Default::default()
        };
        physical_bounds(&mut popup, sys::POINT { x: 222, y: 227 }, 1.75);
        assert_eq!((popup.x, popup.y, popup.cx, popup.cy), (747, 901, 315, 257));

        let mut zoomed = sys::CREATESTRUCTW {
            x: 372,
            y: 512,
            cx: 90,
            cy: 74,
            ..Default::default()
        };
        physical_bounds(&mut zoomed, sys::POINT { x: 222, y: 227 }, 1.0);
        assert_eq!(
            (zoomed.x, zoomed.y, zoomed.cx, zoomed.cy),
            (372, 512, 90, 74)
        );
    }

    #[test]
    fn popup_bounds_support_negative_screen_and_relative_coordinates() {
        let mut popup = sys::CREATESTRUCTW {
            x: -1510,
            y: -480,
            cx: 101,
            cy: 55,
            ..Default::default()
        };
        physical_bounds(&mut popup, sys::POINT { x: -1500, y: -400 }, 1.25);
        assert_eq!(
            (popup.x, popup.y, popup.cx, popup.cy),
            (-1513, -500, 126, 69)
        );
    }
}
