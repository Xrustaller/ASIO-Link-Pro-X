//! The service timer still drains peaks and watches the device at its original
//! cadence. Compare only what it can change on screen, never the block counter.
use super::*;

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
    lost: [bool; 12],
    wdm: Option<[[WdmLabel; 16]; 2]>,
    width: u8,
}

impl Frame {
    fn read(a: &App, now: Instant) -> Option<Self> {
        let l = a.live.as_ref()?;
        let wdm = l.activity.wdm.as_ref().map(|m| {
            let rate = l.stream().rate();
            std::array::from_fn(|i| {
                std::array::from_fn(|p| {
                    let stream = m.streams[i][p];
                    WdmLabel {
                        code: stream.code,
                        mismatch: if i == 0 {
                            m.mismatched_hz[p]
                        } else {
                            m.mix_mismatched_hz[p]
                        },
                        latency: stream
                            .latency_ms(rate, a.delay(i as u32 + 2, p))
                            .map(|ms| ms as i32),
                    }
                })
            })
        });
        Some(Self {
            peak_hint: PeakHint::read(a, now),
            status: l
                .warnings
                .iter()
                .next()
                .cloned()
                .unwrap_or_else(|| l.status()),
            note: a.note.clone(),
            waiting: l.waiting(),
            reset: l.requested_driver().is_none()
                && matches!(l.activity.daw_progress, Some((1, _))),
            recording: recording(a),
            network: std::array::from_fn(|i| {
                l.jobs[1 + i].as_ref().map(|j| (j.status(), j.lost() != 0))
            }),
            lost: std::array::from_fn(|row| l.lost_row(row, now)),
            wdm,
            width: a.wdm_width(),
        })
    }
}

fn changes(a: &mut App, layout: Layout, now: Instant) -> Option<([u64; 12], Vec<Area>)> {
    let next = Frame::read(a, now)?;
    let l = a.live.as_mut()?;
    let previous = l.meters.previous.replace(next)?;
    let next = l.meters.previous.as_ref()?;
    if previous.width != next.width || previous.wdm.is_some() != next.wdm.is_some() {
        return None;
    }
    let mut dirty = std::mem::take(&mut l.meters.service_changes);
    // Expiration is time based, including when a previously overloaded channel
    // has fallen completely silent and no further peak reaches the fast timer.
    for (row, bits) in dirty.iter_mut().enumerate() {
        if previous.lost[row] != next.lost[row] {
            *bits = u64::MAX;
        }
        for (ch, at) in l.clips.0[row].iter_mut().enumerate() {
            if at.is_some_and(|t| now.saturating_duration_since(t) >= PEAK_HOLD) {
                *at = None;
                *bits |= 1 << ch;
            }
        }
    }
    let mut areas = Vec::new();
    if previous.recording != next.recording || previous.reset != next.reset {
        areas.push((0, 0, layout.w, 98));
    }
    let mut footer = previous.status != next.status
        || previous.note != next.note
        || previous.waiting != next.waiting
        || previous.recording != next.recording;
    let network = previous.network != next.network;
    let mut labels = [false; 2];
    if let (Some(before), Some(after)) = (&previous.wdm, &next.wdm) {
        for i in 0..2 {
            for p in 0..(32 / next.width) as usize {
                if before[i][p] != after[i][p] {
                    labels[i] = true;
                    if before[i][p].code != after[i][p].code
                        || before[i][p].mismatch != after[i][p].mismatch
                    {
                        dirty[i + 2] |= ((1u64 << next.width) - 1) << (p * usize::from(next.width));
                        footer = true;
                    }
                }
            }
        }
    }
    // The hint lies above the channel, outside the fast meter repaint region.
    if previous.peak_hint != next.peak_hint {
        if let Some(hint) = next.peak_hint.or(previous.peak_hint) {
            let top = layout.cell(hint.pin, a).1;
            areas.push((0, top - 34, layout.w, top + 2));
        }
    }
    for (i, changed) in labels.into_iter().enumerate() {
        if changed {
            let (_, z) = layout.row(i as u32 + 2, a);
            areas.push((10, z - 32, layout.w - 10, z));
        }
    }
    if network && a.tab() == 4 && a.tab_visible(4) {
        areas.push((
            layout.w - 350,
            layout.row(4, a).0,
            layout.w - 10,
            layout.row(5, a).1,
        ));
    }
    if footer {
        areas.push((0, layout.h - 44, layout.w, layout.h));
    }
    Some((dirty, areas))
}

pub(super) unsafe fn service(win: HWND) {
    let (layout, _, _) = layout(win);
    match app(|a| changes(a, layout, Instant::now())) {
        Some((dirty, areas)) => surface::refresh_areas(win, dirty, &areas),
        None => {
            let _ = InvalidateRect(Some(win), None, false);
        }
    }
}

#[cfg(test)]
mod tests;
