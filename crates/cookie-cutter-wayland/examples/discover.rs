use cookie_cutter_wayland::WaylandDiscovery;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut discovery = WaylandDiscovery::connect_to_env()?;
    discovery.roundtrip()?;
    println!("{}", serde_json::to_string_pretty(&discovery.snapshot())?);
    Ok(())
}
