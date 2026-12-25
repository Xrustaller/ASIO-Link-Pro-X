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
    // Keep frequent meter redraws in CPU-accessible memory. Menu rows still
    // use device-compatible bitmaps for their short-lived drawing contexts.
    pub(super) unsafe fn main_bitmap(screen: HDC, w: i32, h: i32) -> HBITMAP {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .unwrap_or_else(|_| CreateCompatibleBitmap(screen, w, h))
    }
    pub(super) unsafe fn new(screen: HDC, w: i32, h: i32) -> Option<Self> {
        Self::with_bitmap(screen, w, h, CreateCompatibleBitmap(screen, w, h))
    }
    unsafe fn with_bitmap(screen: HDC, w: i32, h: i32, bitmap: HBITMAP) -> Option<Self> {
        if bitmap.0.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(Some(screen));
        if dc.0.is_null() {
            let _ = DeleteObject(bitmap.into());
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
    draw_region(dc, l, w, h, None, false)
}
unsafe fn draw_region(dc: HDC, l: Layout, w: i32, h: i32, region: Option<HRGN>, meters_only: bool) {
    let clipped = region.is_some() && SelectClipRgn(dc, region) != RGN_ERROR;
    let _ = SetMapMode(dc, MM_ANISOTROPIC);
    let _ = SetWindowExtEx(dc, l.w, l.h, None);
    let _ = SetViewportExtEx(dc, w, h, None);
    app(|a| draw_frame(dc, l, a, clipped && meters_only, h));
    let _ = SetMapMode(dc, MM_TEXT);
    if clipped {
        let _ = SelectClipRgn(dc, None);
    }
}

pub(super) unsafe fn refresh_meters(win: HWND, changes: [u64; 12]) {
    refresh_areas(win, changes, &[]);
}

pub(super) unsafe fn refresh_areas(win: HWND, changes: [u64; 12], areas: &[Area]) {
    // Both the fast timer and service poll arrive here. WASAPI meters and
    // device state are independent of the twelve ASIO/WDM meter rows.
    let windows_dirty = app(|a| {
        let changed = a
            .live
            .as_mut()
            .is_some_and(|live| std::mem::take(&mut live.windows_dirty));
        changed && a.tab() == WINDOWS_TAB
    });
    if changes == [0; 12] && areas.is_empty() && !windows_dirty {
        return;
    }
    // Never narrow a pending edit, resize or system repaint to a meter update.
    if GetUpdateRect(win, None, false).as_bool() {
        let _ = InvalidateRect(Some(win), None, false);
        return;
    }
    let (l, w, h) = layout(win);
    let region = CreateRectRgn(0, 0, 0, 0);
    let cell = CreateRectRgn(0, 0, 0, 0);
    let mut valid = !region.0.is_null() && !cell.0.is_null();
    let mut dirty = false;
    let mut meters_only = areas.is_empty();
    app(|a| {
        let mut mark = |(left, top, right, bottom): Area| {
            dirty = true;
            valid = valid
                && SetRectRgn(
                    cell,
                    left * w / l.w,
                    top * h / l.h,
                    (right * w + l.w - 1) / l.w,
                    (bottom * h + l.h - 1) / l.h,
                )
                .as_bool()
                && CombineRgn(Some(region), Some(region), Some(cell), RGN_OR) != RGN_ERROR;
        };
        meter_cells(a, l, changes, &mut mark);
        if windows_dirty {
            for group in [WINDOWS_IN, WINDOWS_OUT] {
                if a.count(group) == 0 {
                    continue;
                }
                let (top, bottom) = l.row(group, a);
                mark((10, top, l.w - 10, bottom));
                if let Some(pin) = a.hover_pin.filter(|p| p.0 == group) {
                    // Hints extend above the meters and can cover controls.
                    mark((0, l.cell(pin, a).1 - 34, l.w, top + 6));
                    meters_only = false;
                }
            }
        }
        for &area in areas {
            mark(area);
        }
    });
    let _ = DeleteObject(cell.into());
    if dirty && !(valid && blit_region(win, l, w, h, region, meters_only)) {
        let _ = InvalidateRect(Some(win), None, false);
    }
    let _ = DeleteObject(region.into());
}

unsafe fn blit_region(
    win: HWND,
    l: Layout,
    w: i32,
    h: i32,
    region: HRGN,
    meters_only: bool,
) -> bool {
    let screen = GetDC(Some(win));
    if screen.0.is_null() {
        return false;
    }
    let copied = SURFACE.with_borrow(|slot| {
        let Some(s) = slot.as_ref().filter(|s| s.size == (w, h)) else {
            return false;
        };
        draw_region(s.dc, l, w, h, Some(region), meters_only);
        SelectClipRgn(screen, Some(region)) != RGN_ERROR
            && BitBlt(screen, 0, 0, w, h, Some(s.dc), 0, 0, SRCCOPY).is_ok()
    });
    ReleaseDC(Some(win), screen);
    copied
}
pub(super) unsafe fn paint(win: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let screen = BeginPaint(win, &mut ps);
    let (l, w, h) = layout(win);
    SURFACE.with_borrow_mut(|slot| {
        if slot.as_ref().is_none_or(|s| s.size != (w, h)) {
            *slot = Surface::with_bitmap(screen, w, h, Surface::main_bitmap(screen, w, h));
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
