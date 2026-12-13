use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets = manifest_dir.join("assets");
    let core_dll = assets.join("sixm.dll");
    let host_dll = assets.join("sixm_host.dll");
    let freemode_dll = assets.join("larp_freemode.dll");
    let starter_save = assets.join("starter-save.zip");

    println!("cargo:rerun-if-changed=assets/sixm.dll");
    println!("cargo:rerun-if-changed=assets/sixm_host.dll");
    println!("cargo:rerun-if-changed=assets/larp_freemode.dll");
    println!("cargo:rerun-if-changed=assets/starter-save.zip");
    println!("cargo:rerun-if-changed=assets/ui.html");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let mut code = String::new();
    for (const_name, path) in [
        ("EMBEDDED_CORE", &core_dll),
        ("EMBEDDED_HOST", &host_dll),
        ("EMBEDDED_FREEMODE", &freemode_dll),
        ("EMBEDDED_STARTER_SAVE", &starter_save),
    ] {
        if path.is_file() {
            if const_name == "EMBEDDED_CORE" {
                let sz = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                assert!(
                    sz >= 13_000_000,
                    "sixm.dll ({sz} B) missing SixM NUI helper; build with --features sixm/nui-release and SIXM_NUI_HOST_EXE + SIXM_COMPOSITION_DLL"
                );
            }
            let p = path.display().to_string().replace('\\', "\\\\");
            code.push_str(&format!(
                "pub const {const_name}: Option<&'static [u8]> = Some(include_bytes!(\"{p}\"));\n"
            ));
        } else {
            code.push_str(&format!(
                "pub const {const_name}: Option<&'static [u8]> = None;\n"
            ));
        }
    }
    fs::write(out_dir.join("embedded_assets.rs"), code).unwrap();
}
