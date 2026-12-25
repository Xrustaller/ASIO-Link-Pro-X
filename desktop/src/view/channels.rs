use super::*;

pub fn name(g: u32, rack: u8) -> &'static str {
    match g {
        1 => "ASIO DRIVER IN",
        2 => "ASIOVADPRO SPEAKERS IN",
        3 => "ASIOVADPRO MIX OUT",
        4 if rack == 6 => "LOOPER IN",
        5 if rack == 6 => "LOOPER OUT",
        4 if rack == 8 => "NETWORK 2 IN",
        5 if rack == 8 => "NETWORK 2 OUT",
        4 => "NETWORK IN",
        5 => "NETWORK OUT",
        6 => "ASIO HOST IN",
        7 => "ASIO HOST OUT",
        WINDOWS_IN => "WINDOWS IN",
        WINDOWS_OUT => "WINDOWS OUT",
        DRIVER_OUT => "ASIO DRIVER OUT",
        _ => unreachable!(),
    }
}

/// WDM rows use one flat OAS index, but their tiles are numbered within
/// each Windows device. Keep both layouts and the alias lookup in sync.
#[derive(Clone, Copy)]
pub(crate) struct WdmChannel {
    pub slot: u8,
    pub channel: u8,
}

impl WdmChannel {
    pub fn new(index: u8, width: u8) -> Self {
        Self {
            slot: index / width,
            channel: index % width + 1,
        }
    }

    pub fn label(self) -> String {
        format!(
            "{:02} · {} {}",
            self.slot + 1,
            asio_link_host::tr!(WDM_CHANNEL),
            self.channel
        )
    }
}

pub(crate) fn pin_text(Pin(group, index): Pin, rack: u8, width: u8) -> String {
    let title = name(group, rack);
    if matches!(group, WINDOWS_IN | WINDOWS_OUT) {
        format!("{title} {}", WdmChannel::new(index, 2).label())
    } else if matches!(group, 2 | 3) {
        format!("{title} {}", WdmChannel::new(index, width).label())
    } else {
        format!("{title} {:02}", index + 1)
    }
}

pub(crate) fn route_text(r: Route, rack: u8, width: u8) -> String {
    // OAS stores the rack end first even when it receives the signal.
    let [rack_pin, bus] = ends(r);
    let (from, to) = match r.group {
        1 | 2 | 4 | WINDOWS_IN => (rack_pin, bus),
        3 | 5 | DRIVER_OUT | WINDOWS_OUT => (bus, rack_pin),
        _ => unreachable!(),
    };
    format!(
        "{} → {}",
        pin_text(from, rack, width),
        pin_text(to, rack, width)
    )
}

// The three banks in Probe::measure are driver input, WDM and DAW return.
pub(crate) const TEST_SOURCES: [u32; 3] = [1, 2, 7];

pub(crate) fn src_label(source: Option<usize>, width: u8) -> String {
    match source {
        Some(n) => pin_text(Pin(TEST_SOURCES[n / 32], (n % 32) as u8), 4, width),
        None => asio_link_host::tr!(OFF).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wdm_device_and_channel_match_the_tiles_and_test_sources() {
        let channel = asio_link_host::tr!(WDM_CHANNEL);
        for (devices, width) in [(16, 2), (4, 8)] {
            let mut index = 0;
            for device in 1..=devices {
                for sub in 1..=width {
                    let suffix = format!("{device:02} · {channel} {sub}");
                    let speakers = format!("ASIOVADPRO SPEAKERS IN {suffix}");
                    assert_eq!(pin_text(Pin(2, index), 4, width), speakers);
                    assert_eq!(src_label(Some(32 + usize::from(index)), width), speakers);
                    assert_eq!(
                        pin_text(Pin(3, index), 4, width),
                        format!("ASIOVADPRO MIX OUT {suffix}")
                    );
                    index += 1;
                }
            }
            assert_eq!(index, 32);
        }
        assert_eq!(src_label(Some(0), 2), "ASIO DRIVER IN 01");
        assert_eq!(src_label(Some(95), 2), "ASIO HOST OUT 32");
    }

    #[test]
    fn route_follows_the_signal_for_both_banks_and_all_racks() {
        let channel = asio_link_host::tr!(WDM_CHANNEL);
        let mix = Route {
            group: 3,
            bank: 1,
            row: 5,
            column: 7,
            level: 256,
        };
        assert_eq!(
            route_text(mix, 4, 2),
            format!("ASIO HOST OUT 08 → ASIOVADPRO MIX OUT 03 · {channel} 2")
        );
        assert_eq!(
            route_text(mix, 4, 8),
            format!("ASIO HOST OUT 08 → ASIOVADPRO MIX OUT 01 · {channel} 6")
        );
        for (bank, host) in [(0, "ASIO HOST IN 64"), (1, "ASIO HOST OUT 64")] {
            let route = Route {
                bank,
                row: 0,
                column: 63,
                ..mix
            };
            let text = |group, rack| route_text(Route { group, ..route }, rack, 2);
            assert_eq!(text(1, 4), format!("ASIO DRIVER IN 01 → {host}"));
            assert_eq!(
                text(2, 4),
                format!("ASIOVADPRO SPEAKERS IN 01 · {channel} 1 → {host}")
            );
            assert_eq!(
                text(3, 4),
                format!("{host} → ASIOVADPRO MIX OUT 01 · {channel} 1")
            );
            assert_eq!(text(DRIVER_OUT, 4), format!("{host} → ASIO DRIVER OUT 01"));
            assert_eq!(
                text(WINDOWS_IN, 4),
                format!("WINDOWS IN 01 · {channel} 1 → {host}")
            );
            assert_eq!(
                text(WINDOWS_OUT, 4),
                format!("{host} → WINDOWS OUT 01 · {channel} 1")
            );
            for (rack, title) in [(4, "NETWORK"), (6, "LOOPER"), (8, "NETWORK 2")] {
                assert_eq!(text(4, rack), format!("{title} IN 01 → {host}"));
                assert_eq!(text(5, rack), format!("{host} → {title} OUT 01"));
            }
        }
    }
}
