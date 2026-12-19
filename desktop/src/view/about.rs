//! Native About dialog. The banner and credit rows share the routing canvas palette.
use super::*;
use crate::{theme, updates, vad_version};
use asio_link_host::tr;
use windows::Win32::UI::{
    Controls::{DRAWITEMSTRUCT, ODT_STATIC},
    Input::KeyboardAndMouse::SetFocus,
    WindowsAndMessaging::*,
};

const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"), "    /    Windows x64");
const BODY: u16 = 301;
const PROJECT: u16 = 302;
const LICENSES: u16 = 303;
const PANEL: u32 = 0x151d29;

fn credits(driver: &str) -> [(&'static str, &str); 4] {
    [
        (tr!("Порт на Rust", "Rust port"), "Xrustaller"),
        (
            tr!("Оригинал", "Original software"),
            "John Shield  /  O Deus Audio",
        ),
        (tr!("Ресемплер", "Resampler"), "r8brain-free-src  ·  MIT"),
        ("ASIOVADPRO", driver),
    ]
}

fn template(driver: &str) -> Vec<u32> {
    fn text(dst: &mut Vec<u16>, s: &str) {
        dst.extend(s.encode_utf16());
        dst.push(0);
    }
    let style =
        (WS_POPUP | WS_CAPTION | WS_SYSMENU).0 | (DS_MODALFRAME | DS_CENTER | DS_SETFONT) as u32;
    let mut b = vec![
        style as u16,
        (style >> 16) as u16,
        0,
        0,
        4,
        0,
        0,
        300,
        184,
        0,
        0,
    ];
    text(&mut b, tr!("О программе", "About"));
    b.push(9);
    text(&mut b, "Segoe UI");
    // Give the static control a textual equivalent for accessibility tools.
    let mut body = format!("ASIO Link Pro X  {VERSION}");
    for (name, value) in credits(driver) {
        body.push_str(&format!("\r\n{name}  {value}"));
    }
    for (id, x, y, width, h, label) in [
        (BODY, 0, 0, 300, 146, body.as_str()),
        (PROJECT, 12, 154, 70, 19, "GitHub"),
        (LICENSES, 87, 154, 82, 19, tr!("Лицензии", "Licenses")),
        (1, 212, 154, 76, 19, tr!("Закрыть", "Close")),
    ] {
        if b.len() % 2 == 1 {
            b.push(0);
        }
        let (class, flags) = if id == BODY {
            (0x82, 0x0d) // SS_OWNERDRAW
        } else {
            (0x80, WS_TABSTOP.0 | BS_OWNERDRAW as u32)
        };
        let style = (WS_CHILD | WS_VISIBLE).0 | flags;
        b.extend([
            style as u16,
            (style >> 16) as u16,
            0,
            0,
            x,
            y,
            width,
            h,
            id,
            65535,
            class,
        ]);
        text(&mut b, label);
        b.push(0);
    }
    b.push(0);
    b.chunks_exact(2)
        .map(|p| p[0] as u32 | ((p[1] as u32) << 16))
        .collect()
}

unsafe fn paint(item: &DRAWITEMSTRUCT, driver: &str) {
    let dc = item.hDC;
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let width = item.rcItem.right - item.rcItem.left;
    let height = item.rcItem.bottom - item.rcItem.top;
    let _ = SetMapMode(dc, MM_ANISOTROPIC);
    let _ = SetWindowExtEx(dc, 520, 238, None);
    let _ = SetViewportExtEx(dc, width, height, None);
    let _ = SetBkMode(dc, TRANSPARENT);
    let _ = SelectObject(dc, GetStockObject(DC_BRUSH));
    let _ = SelectObject(dc, GetStockObject(DC_PEN));
    let fonts = [(14, 400), (14, 600), (13, 500), (25, 700), (12, 600)].map(|(h, b)| {
        CreateFontW(
            -h,
            0,
            0,
            0,
            b,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    });
    let d = Canvas { dc, fonts };
    d.rect((0, 0, 520, 238), PANEL, PANEL, 0);
    d.rect((0, 0, 520, 94), BG, BG, 0);
    // Two interleaved channel colours in a static waveform, without an audio timer.
    for i in 0..42 {
        let x = 337 + i * 4;
        let u = i as f64;
        let envelope = (-(u - 15.).powi(2) / 44.).exp() + 0.66 * (-(u - 29.).powi(2) / 22.).exp();
        let h = 2 + ((3. + envelope * 31.) * (0.37 + 0.63 * (u * 1.83).sin().abs())).round() as i32;
        let ink = match i {
            0..=4 => 0x304065,
            5..=10 => 0x7663b7,
            11..=17 => 0xba92f8,
            18..=23 => 0x81b3ee,
            24..=33 => MINT,
            34..=38 => 0x388b85,
            _ => 0x245053,
        };
        d.rect((x, 47 - h, x + 3, 47 + h), ink, ink, 3);
    }
    let icon_h = (48 * width * 238 / (height.max(1) * 520)).clamp(1, 70);
    let _ = DrawIconEx(
        dc,
        22,
        47 - icon_h / 2,
        theme::icon((width * 48 / 520).max(16)),
        48,
        icon_h,
        0,
        None,
        DI_NORMAL,
    );
    d.label((87, 15, 332, 55), "ASIO Link Pro X", TEXT, 3, false);
    d.label((88, 53, 304, 77), VERSION, MINT, 2, false);
    for (i, (name, value)) in credits(driver).iter().enumerate() {
        let y = 104 + i as i32 * 31;
        d.label((22, y, 187, y + 31), name, DIM, 0, false);
        d.label(
            (190, y, 504, y + 31),
            value,
            if i == 0 { MINT } else { TEXT },
            1,
            false,
        );
        if i < 3 {
            d.line((22, y + 31), (498, y + 31), 0x253345);
        }
    }
    d.line((0, 237), (520, 237), 0x2d3b4d);
    let _ = RestoreDC(dc, saved);
    for font in fonts {
        let _ = DeleteObject(font.into());
    }
}

unsafe extern "system" fn dialog(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_DRAWITEM && wp.0 == BODY as usize && lp.0 != 0 {
        let item = &*(lp.0 as *const DRAWITEMSTRUCT);
        if item.CtlType == ODT_STATIC {
            use vad_version::Version;
            let id = GetWindowLongPtrW(w, GWLP_USERDATA);
            let version = [Version::Fixed, Version::Legacy]
                .into_iter()
                .find(|&v| v as isize == id)
                .unwrap_or(Version::Other);
            paint(item, version.label());
            return 1;
        }
    }
    if let Some(result) = theme::handle(w, msg, wp, lp) {
        return result;
    }
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(w, GWLP_USERDATA, lp.0);
            SendMessageW(w, DM_SETDEFID, Some(WPARAM(1)), None);
            if let Ok(button) = GetDlgItem(Some(w), 1) {
                let _ = SetFocus(Some(button));
            }
            0
        }
        WM_COMMAND => {
            match wp.0 as u16 {
                1 | 2 => {
                    let _ = EndDialog(w, 1);
                }
                PROJECT => updates::open_github(w, ""),
                LICENSES => updates::open_github(w, "blob/HEAD/THIRD_PARTY.md"),
                _ => return 0,
            }
            1
        }
        WM_CLOSE => {
            let _ = EndDialog(w, 1);
            1
        }
        _ => 0,
    }
}

pub(crate) unsafe fn show(owner: HWND) -> Result<(), String> {
    let version = vad_version::installed();
    let data = template(version.label());
    let result = DialogBoxIndirectParamW(
        None,
        data.as_ptr().cast(),
        Some(owner),
        Some(dialog),
        LPARAM(version as isize),
    );
    if result < 0 {
        return Err(tr!(
            "Не удалось открыть окно «О программе».",
            "Could not open About."
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
unsafe fn preview() {
    let version = vad_version::installed();
    let data = template(version.label());
    let win = CreateDialogIndirectParamW(
        None,
        data.as_ptr().cast(),
        None,
        Some(dialog),
        LPARAM(version as isize),
    )
    .unwrap();
    for id in [BODY, PROJECT, LICENSES, 1] {
        assert!(GetDlgItem(Some(win), id as i32).is_ok());
    }
    assert_eq!(SendMessageW(win, DM_GETDEFID, None, None).0 & 65535, 1);
    if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
        crate::tests::capture(
            win,
            std::path::PathBuf::from(path).with_file_name(if asio_link_host::english() {
                "about-en.bmp"
            } else {
                "about-ru.bmp"
            }),
            true,
        );
    }
    DestroyWindow(win).unwrap();
}
#[test]
fn about_dialog() {
    unsafe {
        preview();
    }
    if std::env::var_os("ASIO_PREVIEW").is_some() {
        let old = asio_link_host::english();
        asio_link_host::set_english(!old);
        unsafe {
            preview();
        }
        asio_link_host::set_english(old);
    }
}
