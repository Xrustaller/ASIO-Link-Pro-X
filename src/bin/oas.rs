use asio_link_core::oas::{Document, Profile, Route};

fn print_route(route: Route) {
    println!(
        "{},{},{},{},{}",
        route.group, route.bank, route.row, route.column, route.level
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os().nth(1).ok_or("oas <profile.OAS>")?;
    let data = std::fs::read(path)?;
    let document = Document::parse(data.clone())?;
    let mut profile = document.main;
    println!("group,bank,row,column,level");
    let mut route_count = 0;
    // Reapply main routes to check the writer. Auxiliary records must remain byte-exact.
    for route in profile.routes().collect::<Vec<_>>() {
        print_route(route);
        profile.set(route)?;
        route_count += 1;
    }
    for route in Profile::block_routes(&document.extra) {
        print_route(route);
        route_count += 1;
    }
    if Document::compose(profile.bytes(), &document.extra) != data {
        return Err("Round-trip mismatch".into());
    }
    eprintln!("{} routes, {} bytes verified", route_count, data.len());
    Ok(())
}
