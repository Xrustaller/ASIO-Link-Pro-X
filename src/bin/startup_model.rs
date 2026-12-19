/// Offline model of the copy guard in ASIOVADPRO 2.4.3.1.
/// Assumes the counter starts at zero and the copy precedes each increment.
/// This is a diagnostic model only. The new mixer must never apply this gate.
fn main() {
    println!("rate,block,first_pass_frame,delay_ms,remaining_50ms_frames");
    for rate in [44100u64, 48000, 96000] {
        for block in [64u64, 128, 256, 480, 512, 1024] {
            let mut count = 0;
            while count <= rate >> 3 {
                count += block;
            }
            let remaining = (rate / 20).saturating_sub(count);
            println!(
                "{rate},{block},{count},{:.3},{remaining}",
                count as f64 * 1000. / rate as f64
            );
        }
    }
}
