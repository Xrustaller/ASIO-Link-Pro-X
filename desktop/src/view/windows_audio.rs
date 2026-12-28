//! WASAPI ports have fixed slot positions and their own live meter feed.
use super::*;
use asio_link_host::{local_format, tr, wasapi::PortStatus};

fn status_text(rate: u32, status: Option<PortStatus>, detail: bool) -> (String, u32) {
    let Some(stream) = status else {
        let text = match rate {
            0 => "—".to_owned(),
            _ => local_format!(FMT_WINDOWS_RATE, rate),
        };
        return (text, DIM);
    };
    let (mut text, color) = if stream.online {
        (
            format!(
                "{} · {}",
                local_format!(FMT_WINDOWS_RATE, stream.rate),
                local_format!(FMT_WINDOWS_LATENCY, stream.latency_ms)
            ),
            MINT,
        )
    } else {
        (tr!(DISCONNECTED).to_owned(), 0xff9385)
    };
    if stream.drops == 0 {
        return (text, color);
    }
    text.push_str(" · ");
    if detail {
        text.push_str(&local_format!(FMT_DROPPED_BLOCKS, stream.drops));
    } else {
        text.push_str(&format!("↓{}", stream.drops));
    }
    (text, if stream.online { 0xffc460 } else { color })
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

pub(super) fn hint(model: &App, pin: Pin) -> Option<String> {
    let endpoint = model.windows_port(pin)?;
    let (mut status, _) = status_text(endpoint.rate, model.windows_status(pin), true);
    if pin.0 == WINDOWS_OUT && model.windows.exclusive_outputs[usize::from(pin.1 / LANES_PER_SLOT)]
    {
        status.push_str(" · ");
        status.push_str(tr!(WINDOWS_EXCLUSIVE));
    }
    Some(format!(
        "{} · {} · {}",
        pin_text(pin, model.tab(), model.wdm_width()),
        status,
        endpoint.name
    ))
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
        let (left, top, _, bottom) = channels.windows_slot(first_lane / LANES_PER_SLOT);
        let right = channels.cell(first_lane).0 - 4;
        let middle = (top + bottom) / 2;
        let (status, color) = status_text(endpoint.rate, model.windows_status(pin), false);
        canvas.line((left, top + 1), (left, bottom - 1), 0x364659);
        canvas.label(
            (left + 6, top - 1, right, middle),
            &format!("{:02} · {}", first_lane / LANES_PER_SLOT + 1, endpoint.name),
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
