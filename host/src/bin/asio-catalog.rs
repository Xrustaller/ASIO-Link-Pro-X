use asio_link_host::catalog::{drivers, Preset};
fn main() -> Result<(), String> {
    let list = drivers().map_err(|e| e.to_string())?;
    if let Some(path) = std::env::args_os().nth(1) {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        let p = Preset::parse(&data).map_err(|_| "Invalid ALP session")?;
        let d = list
            .iter()
            .find(|d| d.id == p.id)
            .ok_or("ASIO driver missing")?;
        println!(
            "{} | {} channels | {} routes | offline",
            d.name,
            p.channels,
            p.profile.routes().count()
        );
    } else {
        for d in list {
            println!("{:?}\t{}", d.id, d.name.replace(['\r', '\n', '\t'], " "))
        }
    }
    Ok(())
}
