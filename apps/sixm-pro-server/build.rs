use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let starter_save = manifest_dir.join("assets").join("starter-save.zip");

    println!("cargo:rerun-if-changed=assets/starter-save.zip");
    println!("cargo:rerun-if-changed=assets/ui.html");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let code = if starter_save.is_file() {
        let p = starter_save.display().to_string().replace('\\', "\\\\");
        format!("pub const EMBEDDED_STARTER_SAVE: Option<&'static [u8]> = Some(include_bytes!(\"{p}\"));\n")
    } else {
        "pub const EMBEDDED_STARTER_SAVE: Option<&'static [u8]> = None;\n".to_string()
    };
    fs::write(out_dir.join("embedded_assets.rs"), code).unwrap();
}
