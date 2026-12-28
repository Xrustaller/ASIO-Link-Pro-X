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
    pub(super) unsafe fn main_bitmap(screen: HDC, width: i32, height: i32) -> HBITMAP {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // A negative DIB height puts row zero at the top, like client coordinates.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .unwrap_or_else(|_| CreateCompatibleBitmap(screen, width, height))
    }

    pub(super) unsafe fn new(screen: HDC, width: i32, height: i32) -> Option<Self> {
        Self::with_bitmap(
            screen,
            width,
            height,
            CreateCompatibleBitmap(screen, width, height),
        )
    }

    unsafe fn with_bitmap(screen: HDC, width: i32, height: i32, bitmap: HBITMAP) -> Option<Self> {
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
            size: (width, height),
        })
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            // A selected bitmap cannot be deleted while the DC owns it.
            let _ = SelectObject(self.dc, self.original);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub(super) unsafe fn draw_scaled(dc: HDC, grid: Layout, width: i32, height: i32) {
    draw_region(dc, grid, width, height, None, false)
}

unsafe fn draw_region(
    dc: HDC,
    grid: Layout,
    width: i32,
    height: i32,
    region: Option<HRGN>,
    meters_only: bool,
) {
    let clipped = region.is_some() && SelectClipRgn(dc, region) != RGN_ERROR;
    let _ = SetMapMode(dc, MM_ANISOTROPIC);
    let _ = SetWindowExtEx(dc, grid.w, grid.h, None);
    let _ = SetViewportExtEx(dc, width, height, None);
    app(|model| draw_frame(dc, grid, model, clipped && meters_only, height));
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
    let windows_dirty = app(|model| {
        let changed = model
            .live
            .as_mut()
            .is_some_and(|live| std::mem::take(&mut live.windows_dirty));
        changed && model.tab() == WINDOWS_TAB
    });
    if changes == [0; 12] && areas.is_empty() && !windows_dirty {
        return;
    }
    // Never narrow a pending edit, resize or system repaint to a meter update.
    if GetUpdateRect(win, None, false).as_bool() {
        let _ = InvalidateRect(Some(win), None, false);
        return;
    }
    let (grid, width, height) = layout(win);
    let region = CreateRectRgn(0, 0, 0, 0);
    let cell = CreateRectRgn(0, 0, 0, 0);
    let mut valid = !region.0.is_null() && !cell.0.is_null();
    let mut dirty = false;
    let mut meters_only = areas.is_empty();
    app(|model| {
        let mut mark = |(left, top, right, bottom): Area| {
            dirty = true;
            // Round outward to include a partial pixel at the right and bottom edges.
            valid = valid
                && SetRectRgn(
                    cell,
                    left * width / grid.w,
                    top * height / grid.h,
                    (right * width + grid.w - 1) / grid.w,
                    (bottom * height + grid.h - 1) / grid.h,
                )
                .as_bool()
                && CombineRgn(Some(region), Some(region), Some(cell), RGN_OR) != RGN_ERROR;
        };
        meter_cells(model, grid, changes, &mut mark);
        if windows_dirty {
            for group in [WINDOWS_IN, WINDOWS_OUT] {
                if model.count(group) == 0 {
                    continue;
                }
                let (top, bottom) = grid.row(group, model);
                mark((10, top, grid.w - 10, bottom));
                if let Some(pin) = model.hover_pin.filter(|pin| pin.0 == group) {
                    // Hints extend above the meters and can cover controls.
                    let above = grid.cell(pin, model).1 - hint_repaint_height(pin);
                    mark((0, above, grid.w, top + 6));
                    meters_only = false;
                }
            }
        }
        for &area in areas {
            mark(area);
        }
    });
    let _ = DeleteObject(cell.into());
    if dirty && !(valid && blit_region(win, grid, width, height, region, meters_only)) {
        let _ = InvalidateRect(Some(win), None, false);
    }
    let _ = DeleteObject(region.into());
}

unsafe fn blit_region(
    win: HWND,
    grid: Layout,
    width: i32,
    height: i32,
    region: HRGN,
    meters_only: bool,
) -> bool {
    let screen = GetDC(Some(win));
    if screen.0.is_null() {
        return false;
    }
    let copied = SURFACE.with_borrow(|slot| {
        let Some(surface) = slot
            .as_ref()
            .filter(|surface| surface.size == (width, height))
        else {
            return false;
        };
        draw_region(surface.dc, grid, width, height, Some(region), meters_only);
        SelectClipRgn(screen, Some(region)) != RGN_ERROR
            && BitBlt(screen, 0, 0, width, height, Some(surface.dc), 0, 0, SRCCOPY).is_ok()
    });
    ReleaseDC(Some(win), screen);
    copied
}

pub(super) unsafe fn paint(win: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let screen = BeginPaint(win, &mut ps);
    let (grid, width, height) = layout(win);
    SURFACE.with_borrow_mut(|slot| {
        if slot
            .as_ref()
            .is_none_or(|cached| cached.size != (width, height))
        {
            *slot = Surface::with_bitmap(
                screen,
                width,
                height,
                Surface::main_bitmap(screen, width, height),
            );
        }
        if let Some(surface) = slot {
            draw_scaled(surface.dc, grid, width, height);
            if BitBlt(screen, 0, 0, width, height, Some(surface.dc), 0, 0, SRCCOPY).is_ok() {
                return;
            }
            *slot = None;
        }
        // Allocation or copy failed. Paint directly and retry buffering next frame.
        draw_scaled(screen, grid, width, height);
    });
    let _ = EndPaint(win, &ps);
}

pub(super) fn invalidate() {
    SURFACE.take();
}

#[cfg(test)]
pub(super) fn cached() -> Option<(HDC, HBITMAP, (i32, i32))> {
    SURFACE.with_borrow(|slot| {
        slot.as_ref()
            .map(|surface| (surface.dc, surface.bitmap, surface.size))
    })
}
