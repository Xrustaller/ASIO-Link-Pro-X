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
const POLL_INTERVAL_MS: u32 = 250;
// Bound the UI wait independently of the per-operation WinHTTP timeouts.
const CHECK_DEADLINE: Duration = Duration::from_secs(18);
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const TAG_URL: &str = "https://github.com/Xrustaller/ASIO-Link-Pro-X/releases/tag/";
type Version = [u32; 3];

fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text.split('.');
    let mut version_parts = [0; 3];
    for part in &mut version_parts {
        let digits = parts.next()?;
        if !digits.bytes().all(|byte| byte.is_ascii_digit())
            || (digits.len() > 1 && digits.starts_with('0'))
        {
            return None;
        }
        *part = digits.parse().ok()?;
    }
    parts.next().is_none().then_some(version_parts)
}

fn parse_release_location(location: &str) -> Option<Version> {
    parse_version(location.strip_prefix(TAG_URL)?.strip_prefix('v')?)
}

struct WinHttpHandle(*mut c_void);
impl WinHttpHandle {
    fn new(raw: *mut c_void) -> Option<Self> {
        (!raw.is_null()).then(|| Self(raw))
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

// Read only GitHub's redirect. Never follow a server-supplied link.
fn fetch_latest_version() -> Option<Version> {
    unsafe {
        let session = WinHttpHandle::new(WinHttpOpen(
            w!("ASIO-Link-Pro-X"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        // Name resolution, connection, send and receive timeouts, in milliseconds.
        WinHttpSetTimeouts(session.0, 3_000, 3_000, 4_000, 5_000).ok()?;
        let host = WinHttpHandle::new(WinHttpConnect(session.0, w!("github.com"), 443, 0))?;
        let request = WinHttpHandle::new(WinHttpOpenRequest(
            host.0,
            w!("HEAD"),
            w!("/Xrustaller/ASIO-Link-Pro-X/releases/latest"),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&(WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES).to_ne_bytes()),
        )
        .ok()?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).ok()?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).ok()?;
        let mut code = 0u32;
        let mut byte_count = size_of_val(&code) as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut code).cast()),
            &mut byte_count,
            std::ptr::null_mut(),
        )
        .ok()?;
        if !matches!(code, 301 | 302 | 303 | 307 | 308) {
            return None;
        }
        let mut location_buffer = [0u16; 512];
        byte_count = std::mem::size_of_val(&location_buffer) as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(location_buffer.as_mut_ptr().cast()),
            &mut byte_count,
            std::ptr::null_mut(),
        )
        .ok()?;
        parse_release_location(
            &String::from_utf16(location_buffer.get(..byte_count as usize / size_of::<u16>())?)
                .ok()?,
        )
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

fn compare_versions(current: &str, latest: Option<Version>) -> State {
    match (parse_version(current), latest) {
        (Some(installed), Some(published)) if published > installed => State::New(published),
        (Some(_), Some(_)) => State::Current,
        _ => State::Failed,
    }
}

struct Pending {
    rx: mpsc::Receiver<Option<Version>>,
    deadline: Instant,
}

thread_local! {
    static STATUS: Cell<State> = const { Cell::new(State::Idle) };
    static JOB: RefCell<Option<Pending>> = const { RefCell::new(None) };
}
pub fn available() -> Option<String> {
    match STATUS.get() {
        State::New([major, minor, patch]) => Some(format!("v{major}.{minor}.{patch}")),
        _ => None,
    }
}

pub fn labels() -> (String, String, bool) {
    use asio_link_host::tr;
    let state = STATUS.get();
    let status = match state {
        State::Current => tr!(UP_TO_DATE),
        State::Failed => tr!(CHECK_FAILED),
        _ => "",
    };
    let label = if status.is_empty() {
        format!("v{CURRENT}")
    } else {
        format!("v{CURRENT} · {status}")
    };
    let button = if let Some(tag) = available() {
        format!("{} {tag} · GitHub", tr!(OPEN_ACTION))
    } else if state == State::Checking {
        tr!(CHECKING).into()
    } else {
        tr!(CHECK_FOR_UPDATES).into()
    };
    (label, button, state == State::Checking)
}

unsafe fn show(state: State) {
    STATUS.set(state);
    let window = tool::window();
    if !window.0.is_null() {
        tool::update_controls(window);
    }
}

pub unsafe fn start(main: HWND) {
    if STATUS.get() == State::Checking {
        return;
    }
    let (tx, rx) = mpsc::channel();
    if SetTimer(Some(main), TIMER, POLL_INTERVAL_MS, None) == 0 {
        show(State::Failed);
        return;
    }
    if std::thread::Builder::new()
        .name("GitHub releases".into())
        .spawn(move || {
            let _ = tx.send(fetch_latest_version());
        })
        .is_err()
    {
        let _ = KillTimer(Some(main), TIMER);
        show(State::Failed);
        return;
    }
    JOB.replace(Some(Pending {
        rx,
        deadline: Instant::now() + CHECK_DEADLINE,
    }));
    show(State::Checking);
}

pub unsafe fn poll(main: HWND) {
    let done = JOB.with_borrow(|job| {
        let pending = job.as_ref()?;
        match pending.rx.try_recv() {
            Ok(version) => Some(compare_versions(CURRENT, version)),
            Err(mpsc::TryRecvError::Empty) if Instant::now() < pending.deadline => None,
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

pub unsafe fn open(window: HWND) {
    let Some(tag) = available() else { return };
    open_github(window, &format!("releases/tag/{tag}"));
}

pub(crate) unsafe fn open_github(window: HWND, path: &str) {
    open_link(
        window,
        &format!("https://github.com/Xrustaller/ASIO-Link-Pro-X/{path}"),
    );
}

pub(crate) unsafe fn open_donation(window: HWND) {
    open_link(window, "https://dalink.to/xrustaller");
}

unsafe fn open_link(window: HWND, url: &str) {
    let url = HSTRING::from(url);
    // ShellExecuteW returns an error code at or below 32, despite its handle return type.
    if ShellExecuteW(
        Some(window),
        w!("open"),
        &url,
        PCWSTR::null(),
        PCWSTR::null(),
        SW_SHOWNORMAL,
    )
    .0 as isize
        <= 32
    {
        alert(window, asio_link_host::tr!(COULD_NOT_OPEN_THE_LINK));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn published_versions() {
        assert_eq!(
            parse_release_location(&format!("{TAG_URL}v1.2.3")),
            Some([1, 2, 3])
        );
        for suffix in [
            "1.2.3",
            "v1.2.3-beta",
            "v1.2",
            "v1.2.3/other",
            "v1.2.03",
            "v1.2.+3",
            "v1.2.3?x",
        ] {
            assert!(parse_release_location(&format!("{TAG_URL}{suffix}")).is_none());
        }
        assert!(parse_release_location("https://example.com/v1.2.3").is_none());
        assert_eq!(
            compare_versions("0.1.9", Some([0, 1, 10])),
            State::New([0, 1, 10])
        );
        assert_eq!(compare_versions("0.1.4", Some([0, 1, 3])), State::Current);
        assert_eq!(compare_versions("0.1.4", Some([0, 1, 4])), State::Current);
        assert_eq!(compare_versions("0.1.4", None), State::Failed);
    }

    #[test]
    #[ignore = "contacts GitHub Releases"]
    fn github_release() {
        let version = fetch_latest_version().expect("GitHub release redirect");
        println!(
            "GitHub {version:?} current {CURRENT} {:?}",
            compare_versions(CURRENT, Some(version))
        );
    }
}
