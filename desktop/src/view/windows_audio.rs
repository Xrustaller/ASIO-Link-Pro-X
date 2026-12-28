//! WASAPI ports have fixed slot positions and their own live meter feed.
use super::*;
use asio_link_host::{local_format, tr, wasapi::PortStatus};

fn status_text(rate: u32, status: Option<PortStatus>, detail: bool) -> (String, u32) {
    let Some(s) = status else {
        let text = match rate {
            0 => "—".to_owned(),
            _ => local_format!(FMT_WINDOWS_RATE, rate),
        };
        return (text, DIM);
    };
    let (mut text, color) = if s.online {
        (
            format!(
                "{} · {}",
                local_format!(FMT_WINDOWS_RATE, s.rate),
                local_format!(FMT_WINDOWS_LATENCY, s.latency_ms)
            ),
            MINT,
        )
    } else {
        (tr!(DISCONNECTED).to_owned(), 0xff9385)
    };
    if s.drops == 0 {
        return (text, color);
    }
    text.push_str(" · ");
    if detail {
        text.push_str(&local_format!(FMT_DROPPED_BLOCKS, s.drops));
    } else {
        text.push_str(&format!("↓{}", s.drops));
    }
    (text, if s.online { 0xffc460 } else { color })
}

#[test]
fn unknown_device_rate_is_hidden_until_the_stream_opens() {
    let active = PortStatus {
        online: true,
        rate: 48000,
        ..Default::default()
    };
    for detail in [false, true] {
        assert_eq!(status_text(0, None, detail), ("—".to_owned(), DIM));
        assert!(status_text(0, Some(active), detail).0.contains("48000"));
    }
}

pub(super) fn hint(a: &App, pin: Pin) -> Option<String> {
    let endpoint = a.windows_port(pin)?;
    let (mut status, _) = status_text(endpoint.rate, a.windows_status(pin), true);
    if pin.0 == WINDOWS_OUT && a.windows.exclusive_outputs[usize::from(pin.1 / 2)] {
        status.push_str(" · ");
        status.push_str(tr!(WINDOWS_EXCLUSIVE));
    }
    Some(format!(
        "{} · {} · {}",
        pin_text(pin, a.tab(), a.wdm_width()),
        status,
        endpoint.name
    ))
}

pub(super) fn meter(a: &App, pin: Pin, now: std::time::Instant) -> WindowsMeter {
    let (Some(live), Some(status)) = (&a.live, a.windows_status(pin)) else {
        return WindowsMeter {
            lost: a.failed_stream.is_some(),
            ..Default::default()
        };
    };
    let lane = usize::from(pin.1 % 2);
    if !status.online || lane >= status.channels {
        return WindowsMeter {
            lost: true,
            ..Default::default()
        };
    }
    live.windows_meter(pin, status.peaks[lane], now)
}

pub(super) unsafe fn labels(d: &mut Canvas, a: &App, group: u32, channels: layout::ChannelRow) {
    for i in (0..channels.count).step_by(2) {
        let pin = Pin(group, i);
        let Some(endpoint) = a.windows_port(pin) else {
            continue;
        };
        let (left, top, _, bottom) = channels.windows_slot(i / 2);
        let right = channels.cell(i).0 - 4;
        let middle = (top + bottom) / 2;
        let (status, color) = status_text(endpoint.rate, a.windows_status(pin), false);
        d.line((left, top + 1), (left, bottom - 1), 0x364659);
        d.label(
            (left + 6, top - 1, right, middle),
            &format!("{:02} · {}", i / 2 + 1, endpoint.name),
            TEXT,
            0,
            false,
        );
        d.label(
            (left + 6, middle, right, bottom + 1),
            &status,
            color,
            4,
            false,
        );
    }
}
