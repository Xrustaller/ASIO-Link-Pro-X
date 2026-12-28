//! WASAPI ports have fixed slot positions and their own live meter feed.
use super::*;
use asio_link_host::{local_format, tr, wasapi::PortStatus};
use std::fmt::Write;

fn status_text(rate: u32, status: Option<PortStatus>, warning: bool) -> (String, u32) {
    let Some(stream) = status else {
        let text = match rate {
            0 => "—".to_owned(),
            _ => local_format!(FMT_WINDOWS_RATE, rate),
        };
        return (text, DIM);
    };
    if !stream.online {
        return (tr!(DISCONNECTED).to_owned(), 0xff9385);
    }
    let mut text = format!(
        "{} · {}",
        local_format!(FMT_WINDOWS_RATE, stream.rate),
        local_format!(FMT_WINDOWS_LATENCY, stream.latency_ms)
    );
    if warning {
        text.push_str(" · !");
        (text, 0xffc460)
    } else {
        (text, MINT)
    }
}

fn append_events(
    lines: &mut [String; 3],
    stream: PortStatus,
    width: i32,
    readout: i32,
    mut measure: impl FnMut(&str) -> i32,
) {
    // Keep each counter next to its label. Two complete pairs fit on a
    // full-width line even at the minimum logical window width.
    let mut row = 0;
    let events = stream.events;
    for (label, count) in [
        (tr!(WINDOWS_UNDERRUNS), events.underruns),
        (tr!(WINDOWS_OVERFLOWS), events.overflows),
        (tr!(WINDOWS_TRIMS), events.trims),
        (tr!(WINDOWS_DISCONTINUITIES), events.discontinuities),
    ] {
        if count == 0 {
            continue;
        }
        let previous = lines[row].len();
        let _ = write!(lines[row], " · {label} {count}");
        let available = if row == 0 { width - readout } else { width };
        if row + 1 < lines.len() && measure(&lines[row]) > available {
            lines[row].truncate(previous);
            row += 1;
            let _ = write!(lines[row], "{label} {count}");
        }
    }
}

#[test]
fn windows_history_is_shown_on_hover_without_permanent_warning() {
    let mut status = PortStatus {
        online: true,
        rate: 48000,
        ..Default::default()
    };
    status.events.underruns = 3;
    status.events.discontinuities = 2;
    status.drops = status.events.total();
    let (text, color) = status_text(0, Some(status), false);
    assert_eq!(color, MINT);
    assert!(!text.contains('!'));
    let mut lines = [text, String::new(), String::new()];
    append_events(&mut lines, status, 942, 146, |s| {
        s.chars().count() as i32 * 7
    });
    let text = &lines[0];
    assert!(lines[1].is_empty());
    assert!(text.contains(&format!("{} 3", tr!(WINDOWS_UNDERRUNS))));
    assert!(text.contains(&format!("{} 2", tr!(WINDOWS_DISCONTINUITIES))));
    assert!(!text.contains(tr!(WINDOWS_OVERFLOWS)));
    assert!(!text.contains(tr!(WINDOWS_TRIMS)));
    assert_eq!(status_text(0, Some(status), true).1, 0xffc460);
    status.online = false;
    assert_eq!(status_text(0, Some(status), true).1, 0xff9385);
}

#[test]
fn narrow_hint_keeps_each_reason_with_its_count_and_reserves_the_peak() {
    let mut status = PortStatus::default();
    status.events.underruns = 1_000_000_000_000_000_001;
    status.events.overflows = 2_000_000_000_000_000_002;
    status.events.trims = 3_000_000_000_000_000_003;
    status.events.discontinuities = 4_000_000_000_000_000_004;
    status.drops = status.events.total();
    // At minimum window width allow an unusually wide font and 19-digit counts.
    let width = 1000 - 2 * layout::GRID_MARGIN - 26;
    let measure = |s: &str| s.chars().count() as i32 * 11;
    // The first cause fits next to the name only when no peak is shown.
    let title = "USB · ".repeat(7);
    let mut lines = [title.clone(), String::new(), String::new()];
    append_events(&mut lines, status, width, 146, measure);
    assert_eq!(lines[0], title);
    let mut without_peak = [title, String::new(), String::new()];
    append_events(&mut without_peak, status, width, 0, measure);
    assert!(without_peak[0].contains(tr!(WINDOWS_UNDERRUNS)));
    for line in &lines[1..] {
        assert!(measure(line) <= width);
        assert_eq!(line.split(" · ").count(), 2);
    }
    for (row, label, count) in [
        (1, tr!(WINDOWS_UNDERRUNS), status.events.underruns),
        (1, tr!(WINDOWS_OVERFLOWS), status.events.overflows),
        (2, tr!(WINDOWS_TRIMS), status.events.trims),
        (
            2,
            tr!(WINDOWS_DISCONTINUITIES),
            status.events.discontinuities,
        ),
    ] {
        assert!(lines[row].contains(&format!("{label} {count}")));
    }
    assert_eq!(
        hint_repaint_height(Pin(WINDOWS_OUT, 7)),
        HINT_HEIGHT + 2 * HINT_LINE
    );
    assert_eq!(hint_repaint_height(Pin(HOST_OUT, 7)), HINT_HEIGHT);
}

#[test]
fn unknown_device_rate_is_hidden_until_the_stream_opens() {
    let active = PortStatus {
        online: true,
        rate: 48000,
        ..Default::default()
    };
    for warning in [false, true] {
        assert_eq!(status_text(0, None, warning), ("—".to_owned(), DIM));
        assert!(status_text(0, Some(active), warning).0.contains("48000"));
    }
}

pub(super) fn hint(
    model: &App,
    pin: Pin,
    width: i32,
    readout: i32,
    measure: impl FnMut(&str) -> i32,
) -> Option<[String; 3]> {
    let endpoint = model.windows_port(pin)?;
    let stream = model.windows_status(pin);
    let (mut status, _) = status_text(endpoint.rate, stream, false);
    if pin.0 == WINDOWS_OUT && model.windows.exclusive_outputs[usize::from(pin.1 / LANES_PER_SLOT)]
    {
        status.push_str(" · ");
        status.push_str(tr!(WINDOWS_EXCLUSIVE));
    }
    let history = stream.filter(|s| s.drops != 0);
    if let Some(stream) = history {
        let _ = write!(status, " · {} {}", tr!(WINDOWS_EVENTS), stream.drops);
    }
    let title = format!(
        "{} · {} · {}",
        pin_text(pin, model.tab(), model.wdm_width()),
        status,
        endpoint.name
    );
    let mut lines = [title, String::new(), String::new()];
    if let Some(stream) = history {
        append_events(&mut lines, stream, width, readout, measure);
    }
    Some(lines)
}

pub(super) fn meter(model: &App, pin: Pin, now: std::time::Instant) -> WindowsMeter {
    let (Some(live), Some(status)) = (&model.live, model.windows_status(pin)) else {
        return WindowsMeter {
            lost: model.failed_stream.is_some(),
            ..Default::default()
        };
    };
    let lane = usize::from(pin.1 % LANES_PER_SLOT);
    if !status.online || lane >= status.channels {
        return WindowsMeter {
            lost: true,
            ..Default::default()
        };
    }
    live.windows_meter(pin, status.peaks[lane], now)
}

pub(super) unsafe fn labels(
    canvas: &mut Canvas,
    model: &App,
    group: u32,
    channels: layout::ChannelRow,
) {
    for first_lane in (0..channels.count).step_by(usize::from(LANES_PER_SLOT)) {
        let pin = Pin(group, first_lane);
        let Some(endpoint) = model.windows_port(pin) else {
            continue;
        };
        let slot = first_lane / LANES_PER_SLOT;
        let (left, top, _, bottom) = channels.windows_slot(slot);
        let right = channels.cell(first_lane).0 - 4;
        let middle = (top + bottom) / 2;
        let warning = model
            .live
            .as_ref()
            .is_some_and(|live| live.windows_warning(group, usize::from(slot)));
        let (status, color) = status_text(endpoint.rate, model.windows_status(pin), warning);
        canvas.line((left, top + 1), (left, bottom - 1), 0x364659);
        canvas.label(
            (left + 6, top - 1, right, middle),
            &format!("{:02} · {}", slot + 1, endpoint.name),
            TEXT,
            0,
            false,
        );
        canvas.label(
            (left + 6, middle, right, bottom + 1),
            &status,
            color,
            4,
            false,
        );
    }
}
