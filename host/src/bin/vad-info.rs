fn main() {
    match asio_link_host::vad::discover() {
        Ok(d) => {
            let (n, c) = d.layout.settings();
            println!("ASIOVADPRO x64 | {n} x {c} | SetupAPI only, device not opened");
        }
        Err(e) => {
            eprintln!("ASIOVADPRO discovery failed: {e:?}");
            std::process::exit(1)
        }
    }
}
