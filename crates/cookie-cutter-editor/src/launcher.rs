//! Load only the private GUI shipped with this executable.
use std::{env, path::Path};

const LIBRARY: &str = "libcookie_cutter_gui.so";

#[allow(unsafe_code)]
pub fn run(symbol: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let exe = env::current_exe()?;
    let dir = exe.parent().ok_or("missing executable directory")?;
    // Native packages put Settings on PATH. Cargo keeps both
    // launchers together with the library.
    let path = if dir.ends_with(Path::new("bin")) {
        dir.join("../libexec/cookie-cutter").join(LIBRARY)
    } else {
        dir.join(LIBRARY)
    };
    // SAFETY: both packaged symbols are no-argument C functions returning
    // void. Keep the library mapped through process teardown because worker
    // threads and thread-local destructors may still execute its code.
    unsafe {
        let library = libloading::Library::new(path)?;
        let entry = *library.get::<extern "C" fn()>(symbol)?;
        std::mem::forget(library);
        entry();
    }
    Ok(())
}
