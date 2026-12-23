use asio_link_core::oas::Document;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os().nth(1).ok_or("oas <profile.OAS>")?;
    let data = std::fs::read(path)?;
    let doc = Document::parse(data.clone())?;
    let mut p = doc.main;
    let routes: Vec<_> = p.routes().collect();
    println!("group,bank,row,column,level");
    for r in &routes {
        println!("{},{},{},{},{}", r.group, r.bank, r.row, r.column, r.level);
        p.set(*r)?;
    }
    let mut n = routes.len();
    for b in doc
        .extra
        .as_chunks::<{ asio_link_core::oas::RECORD_SIZE }>()
        .0
    {
        for (i, v) in b[16..0x8010].as_chunks::<4>().0.iter().enumerate() {
            let level = i32::from_le_bytes(*v);
            if level >= 0 {
                println!(
                    "{},{},{},{},{}",
                    b[8],
                    i / 4096,
                    (i / 64) % 64,
                    i % 64,
                    level
                );
                n += 1
            }
        }
    }
    if Document::compose(p.bytes(), &doc.extra) != data {
        return Err("Round-trip mismatch".into());
    }
    eprintln!("{} routes, {} bytes verified", n, data.len());
    Ok(())
}
