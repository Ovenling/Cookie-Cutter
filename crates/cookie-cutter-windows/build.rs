// Embed a native application icon and version information in every Windows executable.
use std::{env, path::PathBuf, process::Command};

fn compile_resources(name: &str, version: &str) -> Result<(), Box<dyn std::error::Error>> {
    let directory = "../../packaging/windows";
    if version.split('.').count() != 3
        || !version.split('.').all(|part| part.parse::<u16>().is_ok())
    {
        return Err(format!("Expected a numeric Windows version X.Y.Z, got {version}").into());
    }
    let dll = name == "cookie_cutter_windows";
    let extension = if dll { "dll" } else { "exe" };
    let numbers = version.replace('.', ",");
    let resource = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join(format!("{name}.o"));
    let status = Command::new("x86_64-w64-mingw32-windres")
        .current_dir(directory)
        .arg(format!("-DAPP_VERSION={version}"))
        .arg(format!("-DAPP_VERSION_NUMBERS={numbers},0"))
        .arg(format!("-DAPP_FILENAME={name}.{extension}"))
        .arg(if dll {
            "-DAPP_FILETYPE=2"
        } else {
            "-DAPP_FILETYPE=1"
        })
        .args(["-i", "cookie-cutter.rc", "-O", "coff", "-o"])
        .arg(&resource)
        .status()?;
    if !status.success() {
        return Err(format!("Failed to compile Windows resources for {name}").into());
    }
    if dll {
        println!("cargo::rustc-link-arg-cdylib={}", resource.display());
    } else {
        println!("cargo::rustc-link-arg-bin={name}={}", resource.display());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if env::var("CARGO_CFG_TARGET_OS")? != "windows"
        || env::var("TARGET")? != "x86_64-pc-windows-gnu"
    {
        return Ok(());
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../packaging/windows/cookie-cutter.ico");
    println!("cargo:rerun-if-changed=../../packaging/windows/cookie-cutter.rc");
    for name in [
        "cookie_cutter_windows",
        "cookie-cutter",
        "cookie-cutterd",
        "cookie-cutter-editor",
        "cookie-cutter-settings",
    ] {
        compile_resources(name, env!("CARGO_PKG_VERSION"))?;
    }
    Ok(())
}
