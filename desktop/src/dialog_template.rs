//! Standard Win32 DLGTEMPLATE with DWORD-aligned DLGITEMTEMPLATE children.
use windows::Win32::UI::WindowsAndMessaging::*;

pub(crate) struct DialogTemplate(Vec<u16>);

impl DialogTemplate {
    // Predefined class ordinals understood by the Win32 dialog manager.
    pub const BUTTON: u16 = 0x80;
    pub const EDIT: u16 = 0x81;
    pub const STATIC: u16 = 0x82;
    pub const COMBO_BOX: u16 = 0x85;
    const CLASS_ORDINAL: u16 = 0xffff;
    // DLGTEMPLATE.cdit follows two 32-bit style fields, stored as four words.
    const CHILD_COUNT_WORD: usize = 4;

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
        let mut template = Self(vec![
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
        template.text(title);
        template.0.push(font);
        template.text("Segoe UI");
        template
    }

    fn text(&mut self, value: &str) {
        self.0.extend(value.encode_utf16());
        self.0.push(0);
    }

    // DLGITEMTEMPLATE starts on a DWORD boundary even after an odd-length UTF-16 label.
    fn align(&mut self) {
        if self.0.len() % 2 == 1 {
            self.0.push(0)
        }
    }

    pub fn control(
        &mut self,
        class: u16,
        id: u16,
        [x, y, width, height]: [u16; 4],
        flags: u32,
        label: &str,
    ) {
        self.align();
        self.0[Self::CHILD_COUNT_WORD] += 1;
        let style = (WS_CHILD | WS_VISIBLE).0 | flags;
        self.0.extend([
            style as u16,
            (style >> 16) as u16,
            0,
            0,
            x,
            y,
            width,
            height,
            id,
            Self::CLASS_ORDINAL,
            class,
        ]);
        self.text(label);
        self.0.push(0); // No control-specific creation data.
    }

    pub fn finish(mut self) -> Vec<u32> {
        // A Vec<u32> also guarantees the alignment of the first dialog header.
        self.align();
        self.0
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[lo, hi]| u32::from(lo) | (u32::from(hi) << 16))
            .collect()
    }
}
