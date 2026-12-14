//! Owned Win32 icons converted from Tauri RGBA pixels.

use tauri_runtime::{Error, Icon, Result};

use crate::sys;

#[repr(C)]
#[derive(Default)]
struct BitmapInfo {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
    colors: [u32; 1],
}

#[repr(C)]
struct IconInfo {
    icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    mask: isize,
    color: isize,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateDIBSection(
        dc: isize,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut core::ffi::c_void,
        section: isize,
        offset: u32,
    ) -> isize;
    fn CreateBitmap(width: i32, height: i32, planes: u32, bits: u32, data: *const u8) -> isize;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateIconIndirect(info: *const IconInfo) -> isize;
    fn DestroyIcon(icon: isize) -> i32;
}

struct Bitmap(isize);

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe { sys::DeleteObject(self.0) };
    }
}

pub(crate) struct NativeIcon(isize);

impl NativeIcon {
    pub(crate) fn new(icon: Icon<'_>) -> Result<Self> {
        let length = (icon.width as usize)
            .checked_mul(icon.height as usize)
            .and_then(|pixels| pixels.checked_mul(4));
        if icon.width == 0
            || icon.height == 0
            || icon.width > i32::MAX as u32
            || icon.height > i32::MAX as u32
            || length != Some(icon.rgba.len())
        {
            return Err(Error::InvalidIcon(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "icon must have positive dimensions and exactly width * height * 4 RGBA bytes",
            ))));
        }
        let info = BitmapInfo {
            size: 40, // BITMAPINFOHEADER, excluding the color table.
            width: icon.width as i32,
            height: -(icon.height as i32), // Top-down rows, matching the RGBA input.
            planes: 1,
            bit_count: 32,
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let color = Bitmap(unsafe { CreateDIBSection(0, &info, 0, &mut bits, 0, 0) });
        if color.0 == 0 {
            return Err(Error::InvalidIcon(
                Box::new(std::io::Error::last_os_error()),
            ));
        }
        // SAFETY: The DIB owns width * height contiguous 32-bit pixels.
        let pixels = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), icon.rgba.len()) };
        // Monochrome mask scanlines are WORD-aligned. Alpha-zero pixels also
        // carry a transparent AND bit for consumers that ignore the alpha data.
        let stride = (icon.width as usize).div_ceil(16) * 2;
        let mut mask_data = vec![0u8; stride * icon.height as usize];
        for (index, (rgba, bgra)) in icon
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pixels.as_chunks_mut::<4>().0.iter_mut())
            .enumerate()
        {
            // CreateIconIndirect accepts straight-alpha BGRA and converts it
            // for the native icon renderer. Premultiplying here darkens twice.
            bgra.copy_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
            if rgba[3] == 0 {
                // With an entirely zero alpha plane, Windows falls back to
                // AND/XOR drawing. Transparent pixels must not XOR any color.
                bgra.fill(0);
                let x = index % icon.width as usize;
                let y = index / icon.width as usize;
                mask_data[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
        let mask =
            Bitmap(unsafe { CreateBitmap(info.width, -info.height, 1, 1, mask_data.as_ptr()) });
        if mask.0 == 0 {
            return Err(Error::InvalidIcon(
                Box::new(std::io::Error::last_os_error()),
            ));
        }
        // CreateIconIndirect copies the bitmaps; the temporary GDI objects can
        // be released as soon as the owned icon has been created.
        let handle = unsafe {
            CreateIconIndirect(&IconInfo {
                icon: 1,
                x_hotspot: 0,
                y_hotspot: 0,
                mask: mask.0,
                color: color.0,
            })
        };
        if handle == 0 {
            return Err(Error::InvalidIcon(
                Box::new(std::io::Error::last_os_error()),
            ));
        }
        Ok(Self(handle))
    }

    pub(crate) fn apply(&self, hwnd: isize) {
        unsafe {
            sys::SendMessageW(hwnd, sys::WM_SETICON, sys::ICON_SMALL, self.0);
            sys::SendMessageW(hwnd, sys::WM_SETICON, sys::ICON_BIG, self.0);
        }
    }

    pub(crate) fn unset(hwnd: isize) {
        unsafe {
            sys::SendMessageW(hwnd, sys::WM_SETICON, sys::ICON_SMALL, 0);
            sys::SendMessageW(hwnd, sys::WM_SETICON, sys::ICON_BIG, 0);
        }
    }
}

impl Drop for NativeIcon {
    fn drop(&mut self) {
        unsafe { DestroyIcon(self.0) };
    }
}
