//! Standard Win32 DLGTEMPLATE with DWORD-aligned DLGITEMTEMPLATE children.
use windows::Win32::UI::WindowsAndMessaging::*;

pub(crate) struct DialogTemplate(Vec<u16>);

impl DialogTemplate {
    pub fn modal(title: &str, width: u16, height: u16, font: u16) -> Self {
        Self::new(title, [width, height], font, DS_MODALFRAME as u32, 0)
    }

    pub fn new(
        title: &str,
        [width, height]: [u16; 2],
        font: u16,
        style: u32,
        extended: u32,
    ) -> Self {
        let style =
            style | (WS_POPUP | WS_CAPTION | WS_SYSMENU).0 | (DS_CENTER | DS_SETFONT) as u32;
        // Count children as they are appended. No menu, default window class.
        let mut b = Self(vec![
            style as u16,
            (style >> 16) as u16,
            extended as u16,
            (extended >> 16) as u16,
            0,
            0,
            0,
            width,
            height,
            0,
            0,
        ]);
        b.text(title);
        b.0.push(font);
        b.text("Segoe UI");
        b
    }

    fn text(&mut self, value: &str) {
        self.0.extend(value.encode_utf16());
        self.0.push(0);
    }

    fn align(&mut self) {
        if self.0.len() % 2 == 1 {
            self.0.push(0)
        }
    }

    pub fn control(
        &mut self,
        class: u16,
        id: u16,
        [x, y, w, h]: [u16; 4],
        flags: u32,
        label: &str,
    ) {
        self.align();
        self.0[4] += 1;
        let style = (WS_CHILD | WS_VISIBLE).0 | flags;
        self.0.extend([
            style as u16,
            (style >> 16) as u16,
            0,
            0,
            x,
            y,
            w,
            h,
            id,
            0xffff,
            class,
        ]);
        self.text(label);
        self.0.push(0);
    }

    pub fn finish(mut self) -> Vec<u32> {
        self.align();
        self.0
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[lo, hi]| u32::from(lo) | (u32::from(hi) << 16))
            .collect()
    }
}
