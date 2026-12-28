//! The service timer still drains peaks and watches the device at its original
//! cadence. Compare only what it can change on screen, never the block counter.
use super::*;

// Logical pixels. Extend the repaint beyond the cell to cover its label and border.
const TOOLBAR_BOTTOM: i32 = 98;
const HINT_HEIGHT: i32 = 34;
const LABEL_HEIGHT: i32 = 32;
const FOOTER_HEIGHT: i32 = 44;
const NETWORK_CONTROLS_WIDTH: i32 = 350;
const RACK_MARGIN: i32 = 10;
const WDM_ROWS: [u32; 2] = [SPEAKERS_IN, MIX_OUT];

#[derive(PartialEq)]
struct WdmLabel {
    code: u32,
    mismatch: Option<u32>,
    latency: Option<i32>,
}

pub(super) struct Frame {
    peak_hint: Option<PeakHint>,
    status: String,
    note: String,
    waiting: Option<&'static str>,
    reset: bool,
    recording: Recording,
    network: [Option<(u8, bool)>; 2],
    lost: [bool; METER_ROWS],
    wdm: Option<[[WdmLabel; 16]; 2]>,
    width: u8,
}

impl Frame {
    fn read(mixer: &App, now: Instant) -> Option<Self> {
        let live = mixer.live.as_ref()?;
        let wdm = live.activity.wdm.as_ref().map(|monitor| {
            let rate = live.stream().rate();
            std::array::from_fn(|direction| {
                std::array::from_fn(|device_index| {
                    let stream = monitor.streams[direction][device_index];
                    WdmLabel {
                        code: stream.code,
                        mismatch: if direction == 0 {
                            monitor.mismatched_hz[device_index]
                        } else {
                            monitor.mix_mismatched_hz[device_index]
                        },
                        latency: stream
                            .latency_ms(rate, mixer.delay(WDM_ROWS[direction], device_index))
                            .map(|milliseconds| milliseconds as i32),
                    }
                })
            })
        });
        Some(Self {
            peak_hint: PeakHint::read(mixer, now),
            status: live
                .warnings
                .iter()
                .next()
                .cloned()
                .unwrap_or_else(|| live.status()),
            note: mixer.note.clone(),
            waiting: live.waiting(),
            reset: live.requested_driver().is_none()
                && matches!(live.activity.daw_progress, Some((DAW_ACTIVE, _))),
            recording: recording(mixer),
            network: std::array::from_fn(|direction| {
                live.jobs[NETWORK_IN_JOB + direction]
                    .as_ref()
                    .map(|job| (job.status(), job.lost() != 0))
            }),
            lost: std::array::from_fn(|row| live.lost_row(row, now)),
            wdm,
            width: mixer.wdm_width(),
        })
    }
}

fn changes(
    mixer: &mut App,
    layout: Layout,
    now: Instant,
) -> Option<([u64; METER_ROWS], Vec<Area>)> {
    let next = Frame::read(mixer, now)?;
    let live = mixer.live.as_mut()?;
    let previous = live.meters.previous.replace(next)?;
    let next = live.meters.previous.as_ref()?;
    if previous.width != next.width || previous.wdm.is_some() != next.wdm.is_some() {
        return None;
    }
    let mut dirty = std::mem::take(&mut live.meters.service_changes);
    // Expiration is time based, including when a previously overloaded channel
    // has fallen completely silent and no further peak reaches the fast timer.
    for (row, bits) in dirty.iter_mut().enumerate() {
        if previous.lost[row] != next.lost[row] {
            *bits = u64::MAX;
        }
        for (channel, at) in live.clips.0[row].iter_mut().enumerate() {
            if at.is_some_and(|t| now.saturating_duration_since(t) >= PEAK_HOLD) {
                *at = None;
                *bits |= 1 << channel;
            }
        }
    }
    let mut areas = Vec::new();
    if previous.recording != next.recording || previous.reset != next.reset {
        areas.push((0, 0, layout.w, TOOLBAR_BOTTOM));
    }
    let mut footer = previous.status != next.status
        || previous.note != next.note
        || previous.waiting != next.waiting
        || previous.recording != next.recording;
    let network = previous.network != next.network;
    let mut labels = [false; 2];
    if let (Some(before), Some(after)) = (&previous.wdm, &next.wdm) {
        for direction in 0..2 {
            for device_index in 0..(32 / next.width) as usize {
                if before[direction][device_index] != after[direction][device_index] {
                    labels[direction] = true;
                    if before[direction][device_index].code != after[direction][device_index].code
                        || before[direction][device_index].mismatch
                            != after[direction][device_index].mismatch
                    {
                        // One endpoint changes all of its adjacent channel cells at once.
                        let device_mask = (1u64 << next.width) - 1;
                        let first_channel = device_index * usize::from(next.width);
                        dirty[WDM_ROWS[direction] as usize] |= device_mask << first_channel;
                        footer = true;
                    }
                }
            }
        }
    }
    // The hint lies above the channel, outside the fast meter repaint region.
    if previous.peak_hint != next.peak_hint {
        if let Some(hint) = next.peak_hint.or(previous.peak_hint) {
            let top = layout.cell(hint.pin, mixer).1;
            areas.push((0, top - HINT_HEIGHT, layout.w, top + 2));
        }
    }
    for (direction, changed) in labels.into_iter().enumerate() {
        if changed {
            let (_, bottom) = layout.row(WDM_ROWS[direction], mixer);
            areas.push((
                RACK_MARGIN,
                bottom - LABEL_HEIGHT,
                layout.w - RACK_MARGIN,
                bottom,
            ));
        }
    }
    if network && mixer.tab() == NETWORK_TAB && mixer.tab_visible(NETWORK_TAB) {
        areas.push((
            layout.w - NETWORK_CONTROLS_WIDTH,
            layout.row(AUX_IN, mixer).0,
            layout.w - RACK_MARGIN,
            layout.row(AUX_OUT, mixer).1,
        ));
    }
    if footer {
        areas.push((0, layout.h - FOOTER_HEIGHT, layout.w, layout.h));
    }
    Some((dirty, areas))
}

pub(super) unsafe fn service(window: HWND) {
    let (layout, _, _) = layout(window);
    match app(|mixer| changes(mixer, layout, Instant::now())) {
        Some((dirty, areas)) => surface::refresh_areas(window, dirty, &areas),
        None => {
            let _ = InvalidateRect(Some(window), None, false);
        }
    }
}

#[cfg(test)]
mod tests;
