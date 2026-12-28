/// Offline model of the copy guard in ASIOVADPRO 2.4.3.1.
/// Assumes the counter starts at zero and the copy precedes each increment.
/// This is a diagnostic model only. The new mixer must never apply this gate.
fn main() {
    println!("rate,block,first_pass_frame,delay_ms,remaining_50ms_frames");
    for rate in [44100u64, 48000, 96000] {
        for block_frames in [64u64, 128, 256, 480, 512, 1024] {
            // The guard covers the first eighth of a second. A 50 ms notification
            // lasts one twentieth of a second at the selected sample rate.
            let mut muted_frames = 0;
            while muted_frames <= rate >> 3 {
                muted_frames += block_frames;
            }
            let audible_frames = (rate / 20).saturating_sub(muted_frames);
            println!(
                "{rate},{block_frames},{muted_frames},{:.3},{audible_frames}",
                muted_frames as f64 * 1000. / rate as f64
            );
        }
    }
}
