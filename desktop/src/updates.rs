//! GitHub release checks run off the UI and ASIO threads.
use super::*;
use std::{
    cell::Cell,
    ffi::c_void,
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::Win32::{Networking::WinHttp::*, UI::Shell::ShellExecuteW};

pub const TIMER: usize = 77;
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const TAG_URL: &str = "https://github.com/Xrustaller/ASIO-Link-Pro-X/releases/tag/";
type Version = [u32; 3];

fn version(s: &str) -> Option<Version> {
    let mut parts = s.split('.');
    let mut out = [0; 3];
    for n in &mut out {
        let v = parts.next()?;
        if !v.bytes().all(|b| b.is_ascii_digit()) || (v.len() > 1 && v.starts_with('0')) {
            return None;
        }
        *n = v.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

fn release(location: &str) -> Option<Version> {
    version(location.strip_prefix(TAG_URL)?.strip_prefix('v')?)
}

struct Handle(*mut c_void);
impl Handle {
    fn new(raw: *mut c_void) -> Option<Self> {
        (!raw.is_null()).then(|| Self(raw))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

// Read only GitHub's redirect. Never follow a server-supplied link.
fn latest() -> Option<Version> {
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("ASIO-Link-Pro-X"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 3000, 3000, 4000, 5000).ok()?;
        let host = Handle::new(WinHttpConnect(session.0, w!("github.com"), 443, 0))?;
        let req = Handle::new(WinHttpOpenRequest(
            host.0,
            w!("HEAD"),
            w!("/Xrustaller/ASIO-Link-Pro-X/releases/latest"),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&(WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES).to_ne_bytes()),
        )
        .ok()?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).ok()?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).ok()?;
        let mut code = 0u32;
        let mut size = 4;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut code).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
        .ok()?;
        if !matches!(code, 301 | 302 | 303 | 307 | 308) {
            return None;
        }
        let mut buf = [0u16; 512];
        size = std::mem::size_of_val(&buf) as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(buf.as_mut_ptr().cast()),
            &mut size,
            std::ptr::null_mut(),
        )
        .ok()?;
        release(&String::from_utf16(buf.get(..size as usize / 2)?).ok()?)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Idle,
    Checking,
    Current,
    New(Version),
    Failed,
}
fn result(current: &str, latest: Option<Version>) -> State {
    match (version(current), latest) {
        (Some(a), Some(b)) if b > a => State::New(b),
        (Some(_), Some(_)) => State::Current,
        _ => State::Failed,
    }
}
struct Pending {
    rx: mpsc::Receiver<Option<Version>>,
    deadline: Instant,
}
thread_local! {
    static STATUS:Cell<State>=const{Cell::new(State::Idle)};
    static JOB:RefCell<Option<Pending>>=const{RefCell::new(None)};
}
pub fn available() -> Option<String> {
    match STATUS.get() {
        State::New([a, b, c]) => Some(format!("v{a}.{b}.{c}")),
        _ => None,
    }
}
pub fn labels() -> (String, String, bool) {
    use asio_link_host::tr;
    let state = STATUS.get();
    let status = match state {
        State::Current => tr!("Обновлений нет", "Up to date"),
        State::Failed => tr!("Ошибка проверки", "Check failed"),
        _ => "",
    };
    let label = if status.is_empty() {
        format!("v{CURRENT}")
    } else {
        format!("v{CURRENT} · {status}")
    };
    let button = if let Some(tag) = available() {
        format!("{} {tag} · GitHub", tr!("Открыть", "Open"))
    } else if state == State::Checking {
        tr!("Проверка…", "Checking…").into()
    } else {
        tr!("Проверить обновления", "Check for updates").into()
    };
    (label, button, state == State::Checking)
}
unsafe fn show(state: State) {
    STATUS.set(state);
    let w = tool::window();
    if !w.0.is_null() {
        tool::update_controls(w);
    }
}
pub unsafe fn start(main: HWND) {
    if STATUS.get() == State::Checking {
        return;
    }
    let (tx, rx) = mpsc::channel();
    if SetTimer(Some(main), TIMER, 250, None) == 0 {
        show(State::Failed);
        return;
    }
    if std::thread::Builder::new()
        .name("GitHub releases".into())
        .spawn(move || {
            let _ = tx.send(latest());
        })
        .is_err()
    {
        let _ = KillTimer(Some(main), TIMER);
        show(State::Failed);
        return;
    }
    JOB.replace(Some(Pending {
        rx,
        deadline: Instant::now() + Duration::from_secs(18),
    }));
    show(State::Checking);
}
pub unsafe fn poll(main: HWND) {
    let done = JOB.with_borrow(|job| {
        let p = job.as_ref()?;
        match p.rx.try_recv() {
            Ok(v) => Some(result(CURRENT, v)),
            Err(mpsc::TryRecvError::Empty) if Instant::now() < p.deadline => None,
            Err(_) => Some(State::Failed),
        }
    });
    if let Some(state) = done {
        JOB.replace(None);
        let _ = KillTimer(Some(main), TIMER);
        show(state);
        let _ = InvalidateRect(Some(main), None, false);
    }
}
pub unsafe fn open(w: HWND) {
    let Some(tag) = available() else { return };
    open_github(w, &format!("releases/tag/{tag}"));
}
pub(crate) unsafe fn open_github(w: HWND, path: &str) {
    open_link(
        w,
        &format!("https://github.com/Xrustaller/ASIO-Link-Pro-X/{path}"),
    );
}

pub(crate) unsafe fn open_donation(w: HWND) {
    open_link(w, "https://dalink.to/xrustaller");
}

unsafe fn open_link(w: HWND, url: &str) {
    let url = HSTRING::from(url);
    if ShellExecuteW(
        Some(w),
        w!("open"),
        &url,
        PCWSTR::null(),
        PCWSTR::null(),
        SW_SHOWNORMAL,
    )
    .0 as isize
        <= 32
    {
        alert(
            w,
            asio_link_host::tr!("Не удалось открыть ссылку.", "Could not open the link."),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn published_versions() {
        assert_eq!(release(&format!("{TAG_URL}v1.2.3")), Some([1, 2, 3]));
        for s in [
            "1.2.3",
            "v1.2.3-beta",
            "v1.2",
            "v1.2.3/other",
            "v1.2.03",
            "v1.2.+3",
            "v1.2.3?x",
        ] {
            assert!(release(&format!("{TAG_URL}{s}")).is_none());
        }
        assert!(release("https://example.com/v1.2.3").is_none());
        assert_eq!(result("0.1.9", Some([0, 1, 10])), State::New([0, 1, 10]));
        assert_eq!(result("0.1.4", Some([0, 1, 3])), State::Current);
        assert_eq!(result("0.1.4", Some([0, 1, 4])), State::Current);
        assert_eq!(result("0.1.4", None), State::Failed);
    }
    #[test]
    #[ignore = "contacts GitHub Releases"]
    fn github_release() {
        let v = latest().expect("GitHub release redirect");
        println!(
            "GitHub {v:?} current {CURRENT} {:?}",
            result(CURRENT, Some(v))
        );
    }
}
