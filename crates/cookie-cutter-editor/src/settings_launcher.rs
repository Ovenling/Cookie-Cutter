mod launcher;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    launcher::run(b"cookie_cutter_settings")
}
