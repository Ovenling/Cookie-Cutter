#![windows_subsystem = "windows"]

#[link(name = "cookie_cutter_windows", kind = "raw-dylib")]
unsafe extern "C" {
    fn cookie_cutter_settings() -> i32;
}

fn main() {
    // SAFETY: setup ships the corresponding no-argument C entry point beside this launcher.
    std::process::exit(unsafe { cookie_cutter_settings() });
}
