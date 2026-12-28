use asio_link_host::catalog::{drivers, Preset};

fn main() -> Result<(), String> {
    let catalog = drivers().map_err(|error| error.to_string())?;
    if let Some(path) = std::env::args_os().nth(1) {
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        let preset = Preset::parse(&bytes).map_err(|_| "Invalid ALP session")?;
        let driver = catalog
            .iter()
            .find(|driver| driver.id == preset.id)
            .ok_or("ASIO driver missing")?;
        println!(
            "{} | {} channels | {} routes | offline",
            driver.name,
            preset.channels,
            preset.profile.routes().count()
        );
    } else {
        for driver in catalog {
            println!(
                "{:?}\t{}",
                driver.id,
                driver.name.replace(['\r', '\n', '\t'], " ")
            )
        }
    }
    Ok(())
}
