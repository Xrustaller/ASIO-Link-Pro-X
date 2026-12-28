//! Native About dialog. The banner and credit rows share the routing canvas palette.
use super::*;
use crate::dialog_template::DialogTemplate;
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
const DONATE: u16 = 304;
const PANEL: u32 = 0x151d29;
// Logical units in the owner-drawn body. The dialog template uses dialog units.
const BODY_WIDTH: i32 = 520;
const BODY_HEIGHT: i32 = 238;
const BANNER_HEIGHT: i32 = 94;
const ICON_SIZE: i32 = 48;
const CREDIT_HEIGHT: i32 = 31;

fn credits(driver: &str) -> [(&'static str, &str); 4] {
    [
        (tr!(RUST_PORT), "Xrustaller"),
        (tr!(ORIGINAL_SOFTWARE), "John Shield  /  O Deus Audio"),
        (tr!(RESAMPLER), "r8brain-free-src  ·  MIT"),
        ("ASIOVADPRO", driver),
    ]
}

fn template(driver: &str) -> Vec<u32> {
    let mut template = DialogTemplate::modal(tr!(ABOUT), 300, 184, 9);
    // Give the static control a textual equivalent for accessibility tools.
    let mut body = format!("ASIO Link Pro X  {VERSION}");
    for (name, value) in credits(driver) {
        body.push_str(&format!("\r\n{name}  {value}"));
    }
    for (id, x, y, width, height, label) in [
        (BODY, 0, 0, 300, 146, body.as_str()),
        (PROJECT, 12, 154, 53, 19, "GitHub"),
        (LICENSES, 70, 154, 63, 19, tr!(LICENSES)),
        (DONATE, 138, 154, 79, 19, tr!(DONATE)),
        (1, 225, 154, 63, 19, tr!(CLOSE)),
    ] {
        let (class, flags) = if id == BODY {
            (DialogTemplate::STATIC, 0x0d) // SS_OWNERDRAW
        } else {
            (DialogTemplate::BUTTON, WS_TABSTOP.0 | BS_OWNERDRAW as u32)
        };
        template.control(class, id, [x, y, width, height], flags, label);
    }
    template.finish()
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
    let _ = SetWindowExtEx(dc, BODY_WIDTH, BODY_HEIGHT, None);
    let _ = SetViewportExtEx(dc, width, height, None);
    let mut canvas = Canvas::new(
        dc,
        saved,
        [(14, 400), (14, 600), (13, 500), (25, 700), (12, 600)],
    );
    canvas.rect((0, 0, BODY_WIDTH, BODY_HEIGHT), PANEL, PANEL, 0);
    canvas.rect((0, 0, BODY_WIDTH, BANNER_HEIGHT), BG, BG, 0);
    // Two bell curves centered at bars 15 and 29 shape the static waveform.
    for i in 0..42 {
        let x = 337 + i * 4;
        let bar = i as f64;
        let envelope =
            (-(bar - 15.).powi(2) / 44.).exp() + 0.66 * (-(bar - 29.).powi(2) / 22.).exp();
        let half_height =
            2 + ((3. + envelope * 31.) * (0.37 + 0.63 * (bar * 1.83).sin().abs())).round() as i32;
        let ink = match i {
            0..=4 => 0x304065,
            5..=10 => 0x7663b7,
            11..=17 => 0xba92f8,
            18..=23 => 0x81b3ee,
            24..=33 => MINT,
            34..=38 => 0x388b85,
            _ => 0x245053,
        };
        canvas.rect(
            (
                x,
                BANNER_HEIGHT / 2 - half_height,
                x + 3,
                BANNER_HEIGHT / 2 + half_height,
            ),
            ink,
            ink,
            3,
        );
    }
    // Compensate for unequal horizontal and vertical scales so the icon stays square.
    let icon_height = (ICON_SIZE * width * BODY_HEIGHT / (height.max(1) * BODY_WIDTH)).clamp(1, 70);
    let _ = DrawIconEx(
        dc,
        22,
        BANNER_HEIGHT / 2 - icon_height / 2,
        theme::icon((width * ICON_SIZE / BODY_WIDTH).max(16)),
        ICON_SIZE,
        icon_height,
        0,
        None,
        DI_NORMAL,
    );
    canvas.label((87, 15, 332, 55), "ASIO Link Pro X", TEXT, 3, false);
    canvas.label((88, 53, 304, 77), VERSION, MINT, 2, false);
    for (i, (name, value)) in credits(driver).iter().enumerate() {
        let y = 104 + i as i32 * CREDIT_HEIGHT;
        canvas.label((22, y, 187, y + CREDIT_HEIGHT), name, DIM, 0, false);
        canvas.label(
            (190, y, 504, y + CREDIT_HEIGHT),
            value,
            if i == 0 { MINT } else { TEXT },
            1,
            false,
        );
        if i < 3 {
            canvas.line((22, y + CREDIT_HEIGHT), (498, y + CREDIT_HEIGHT), 0x253345);
        }
    }
    canvas.line(
        (0, BODY_HEIGHT - 1),
        (BODY_WIDTH, BODY_HEIGHT - 1),
        0x2d3b4d,
    );
}

unsafe extern "system" fn dialog(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_DRAWITEM && wp.0 == BODY as usize && lp.0 != 0 {
        let item = &*(lp.0 as *const DRAWITEMSTRUCT);
        if item.CtlType == ODT_STATIC {
            use vad_version::Version;
            let id = GetWindowLongPtrW(window, GWLP_USERDATA);
            let version = [Version::Fixed, Version::Legacy]
                .into_iter()
                .find(|&v| v as isize == id)
                .unwrap_or(Version::Other);
            paint(item, version.label());
            return 1;
        }
    }
    if let Some(result) = theme::handle(window, msg, wp, lp) {
        return result;
    }
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(window, GWLP_USERDATA, lp.0);
            SendMessageW(window, DM_SETDEFID, Some(WPARAM(1)), None);
            if let Ok(button) = GetDlgItem(Some(window), 1) {
                let _ = SetFocus(Some(button));
            }
            0
        }
        WM_COMMAND => {
            match wp.0 as u16 {
                1 | 2 => {
                    let _ = EndDialog(window, 1);
                }
                PROJECT => updates::open_github(window, ""),
                DONATE => updates::open_donation(window),
                LICENSES => updates::open_github(window, "blob/HEAD/THIRD_PARTY.md"),
                _ => return 0,
            }
            1
        }
        WM_CLOSE => {
            let _ = EndDialog(window, 1);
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
        return Err(tr!(COULD_NOT_OPEN_ABOUT).into());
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
    for id in [BODY, PROJECT, LICENSES, DONATE, 1] {
        assert!(GetDlgItem(Some(win), id as i32).is_ok());
    }
    assert_eq!(SendMessageW(win, DM_GETDEFID, None, None).0 & 65535, 1);
    if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
        crate::tests::capture(
            win,
            std::path::PathBuf::from(path).with_file_name(format!(
                "about-{}.bmp",
                asio_link_host::i18n::language().code()
            )),
            true,
        );
    }
    DestroyWindow(win).unwrap();
}

#[test]
fn about_dialog() {
    use asio_link_host::i18n;
    let old = i18n::language();
    unsafe {
        preview();
    }
    if std::env::var_os("ASIO_PREVIEW").is_some() {
        for index in 0..i18n::LANGUAGES.len() {
            let lang = i18n::Language::from_index(index).unwrap();
            if lang != old {
                i18n::set_language(lang);
                unsafe {
                    preview();
                }
            }
        }
        i18n::set_language(old);
    }
}
