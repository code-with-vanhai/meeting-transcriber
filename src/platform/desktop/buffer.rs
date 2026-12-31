use windows::Win32::{Foundation::RECT, Graphics::Gdi::*};

#[derive(Default)]
pub(super) struct Buffer {
    dc: HDC,
    image: HBITMAP,
    original: HGDIOBJ,
    size: (i32, i32),
}

impl Buffer {
    pub(super) unsafe fn ensure(&mut self, target: HDC, width: i32, height: i32) -> HDC {
        // SAFETY: target belongs to the current paint; the buffer exclusively owns its DC and bitmap.
        unsafe {
            if self.size != (width, height) {
                *self = Self::default();
                self.dc = CreateCompatibleDC(Some(target));
                self.image = CreateCompatibleBitmap(target, width, height);
                if !self.dc.0.is_null() && !self.image.0.is_null() {
                    self.original = SelectObject(self.dc, self.image.into());
                    self.size = (width, height);
                }
            }
            if self.size == (width, height) {
                self.dc
            } else {
                target
            }
        }
    }

    pub(super) unsafe fn present(&self, target: HDC, source: HDC, r: RECT) {
        if source != target {
            // SAFETY: both DCs are live and the source contains the composed rectangle.
            unsafe {
                let _ = BitBlt(
                    target,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    Some(source),
                    r.left,
                    r.top,
                    SRCCOPY,
                );
            }
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: the DC is exclusively owned; restore its stock bitmap before deleting ours.
        unsafe {
            if !self.dc.0.is_null() {
                if !self.original.0.is_null() {
                    SelectObject(self.dc, self.original);
                }
                let _ = DeleteDC(self.dc);
            }
            if !self.image.0.is_null() {
                let _ = DeleteObject(self.image.into());
            }
        }
    }
}
