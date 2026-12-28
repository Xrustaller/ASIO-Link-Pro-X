fn main() {
    match asio_link_host::vad::discover() {
        Ok(device) => {
            let (endpoints, channels) = device.layout.settings();
            println!(
                "ASIOVADPRO x64 | {endpoints} x {channels} | SetupAPI only, device not opened"
            );
        }
        Err(error) => {
            eprintln!("ASIOVADPRO discovery failed: {error:?}");
            std::process::exit(1)
        }
    }
}
