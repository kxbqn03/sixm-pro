use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets = manifest_dir.join("assets");
    let core_dll = assets.join("sixm.dll");
    let host_dll = assets.join("sixm_host.dll");

    println!("cargo:rerun-if-changed=assets/sixm.dll");
    println!("cargo:rerun-if-changed=assets/sixm_host.dll");
    println!("cargo:rerun-if-changed=assets/ui.html");

    let has_core = core_dll.is_file();
    let has_host = host_dll.is_file();

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let mut code = String::new();
    if has_core {
        let p = core_dll.display().to_string().replace('\\', "\\\\");
        code.push_str(&format!(
            "pub const EMBEDDED_CORE: Option<&'static [u8]> = Some(include_bytes!(\"{p}\"));\n"
        ));
    } else {
        code.push_str("pub const EMBEDDED_CORE: Option<&'static [u8]> = None;\n");
    }
    if has_host {
        let p = host_dll.display().to_string().replace('\\', "\\\\");
        code.push_str(&format!(
            "pub const EMBEDDED_HOST: Option<&'static [u8]> = Some(include_bytes!(\"{p}\"));\n"
        ));
    } else {
        code.push_str("pub const EMBEDDED_HOST: Option<&'static [u8]> = None;\n");
    }
    fs::write(out_dir.join("embedded_assets.rs"), code).unwrap();
}
