use gpui::RenderImage;
use image::{Frame, RgbaImage};
use std::{ptr, sync::Arc};
use windows_sys::Win32::{
    Graphics::Gdi::*,
    System::Registry::*,
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        WindowsAndMessaging::*,
    },
};
use windows_sys::w;

fn effects_enabled() -> bool {
    unsafe {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            (&raw mut contrast).cast(),
            0,
        );
        let mut enabled = 1u32;
        let mut bytes = 4;
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&raw mut enabled).cast(),
            &mut bytes,
        );
        contrast.dwFlags & HCF_HIGHCONTRASTON == 0 && enabled != 0
    }
}

// Take a low-resolution optical sample before showing the flyout. No desktop
// pixels are written to disk. DWM supplies the live backdrop beneath the wash.
pub(super) fn backdrop([x, y, w, h]: [i32; 4]) -> Option<Arc<RenderImage>> {
    if !effects_enabled() || !(48..=4096).contains(&w) || !(48..=4096).contains(&h) {
        return None;
    }
    let (sw, sh) = ((w + 7) / 8, (h + 7) / 8);
    unsafe {
        let dc = GetDC(ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let mem = CreateCompatibleDC(dc);
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: sw,
            biHeight: -sh,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut bits = ptr::null_mut();
        let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        let source = if !mem.is_null() && !bmp.is_null() {
            let previous = SelectObject(mem, bmp);
            SetStretchBltMode(mem, HALFTONE);
            SetBrushOrgEx(mem, 0, 0, ptr::null_mut());
            let ok = StretchBlt(mem, 0, 0, sw, sh, dc, x, y, w, h, SRCCOPY) != 0;
            GdiFlush();
            let source = if ok {
                RgbaImage::from_raw(
                    sw as u32,
                    sh as u32,
                    std::slice::from_raw_parts(bits.cast::<u8>(), (sw * sh * 4) as usize).to_vec(),
                )
            } else {
                None
            };
            SelectObject(mem, previous);
            source
        } else {
            None
        };
        if !bmp.is_null() {
            DeleteObject(bmp);
        }
        if !mem.is_null() {
            DeleteDC(mem);
        }
        ReleaseDC(ptr::null_mut(), dc);
        source.map(|source| Arc::new(RenderImage::new([Frame::new(refract(&source))])))
    }
}

fn refract(source: &RgbaImage) -> RgbaImage {
    use image::imageops::{blur, interpolate_bilinear};
    let soft = blur(source, 1.85);
    let (w, h) = source.dimensions();
    RgbaImage::from_fn(w, h, |x, y| {
        // A shallow continuous lens keeps diagonals continuous across the face.
        // Deflection tends to zero at the boundary, with no separate rim.
        let u = 2. * x as f32 / (w - 1) as f32 - 1.;
        let v = 2. * y as f32 / (h - 1) as f32 - 1.;
        let curve = (1. - u * u) * (1. - v * v);
        let sx = x as f32 - 0.10 * w as f32 * u * curve;
        let sy = y as f32 - 0.12 * h as f32 * v * curve;
        let mut color = interpolate_bilinear(&soft, sx, sy).unwrap_or(soft[(x, y)]);
        color[3] = 104;
        color
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bends_the_background_without_painting_an_outline() {
        let ramp = RgbaImage::from_fn(101, 101, |x, y| image::Rgba([x as u8, y as u8, 60, 255]));
        let result = refract(&ramp);
        assert!(result[(20, 50)][0] > ramp[(20, 50)][0] + 2);
        assert!(result[(80, 50)][0] < ramp[(80, 50)][0] - 2);
        assert!(result.pixels().all(|p| p[2] == 60 && p[3] == 104));
    }
}
