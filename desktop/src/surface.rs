use super::*;
// The main window is owned by the UI thread. Cache only the drawing surface,
// never the frame contents: meters and routes are rendered on every WM_PAINT.
thread_local! {
    static SURFACE: RefCell<Option<Surface>> = const { RefCell::new(None) };
}
pub(super) struct Surface {
    pub(super) dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    size: (i32, i32),
}
impl Surface {
    pub(super) unsafe fn new(screen: HDC, w: i32, h: i32) -> Option<Self> {
        let dc = CreateCompatibleDC(Some(screen));
        if dc.0.is_null() {
            return None;
        }
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        if bitmap.0.is_null() {
            let _ = DeleteDC(dc);
            return None;
        }
        let original = SelectObject(dc, bitmap.into());
        if original.0.is_null() {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            return None;
        }
        Some(Self {
            dc,
            bitmap,
            original,
            size: (w, h),
        })
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.dc, self.original);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub(super) unsafe fn draw_scaled(dc: HDC, l: Layout, w: i32, h: i32) {
    let _ = SetMapMode(dc, MM_ANISOTROPIC);
    let _ = SetWindowExtEx(dc, l.w, l.h, None);
    let _ = SetViewportExtEx(dc, w, h, None);
    app(|a| draw(dc, l, a));
    let _ = SetMapMode(dc, MM_TEXT);
}
pub(super) unsafe fn paint(win: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let screen = BeginPaint(win, &mut ps);
    let (l, w, h) = layout(win);
    SURFACE.with_borrow_mut(|slot| {
        if slot.as_ref().is_none_or(|s| s.size != (w, h)) {
            *slot = Surface::new(screen, w, h);
        }
        if let Some(surface) = slot {
            draw_scaled(surface.dc, l, w, h);
            if BitBlt(screen, 0, 0, w, h, Some(surface.dc), 0, 0, SRCCOPY).is_ok() {
                return;
            }
            *slot = None;
        }
        // Allocation or copy failed. Paint directly and retry buffering next frame.
        draw_scaled(screen, l, w, h);
    });
    let _ = EndPaint(win, &ps);
}

pub(super) fn invalidate() {
    SURFACE.take();
}

#[cfg(test)]
pub(super) fn cached() -> Option<(HDC, HBITMAP, (i32, i32))> {
    SURFACE.with_borrow(|slot| slot.as_ref().map(|s| (s.dc, s.bitmap, s.size)))
}
