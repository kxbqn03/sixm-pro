//! 一键导出适用于 i7-9750H + 16GB 笔记本的绿色免安装开服压缩包（无需任何 GTA6 游戏文件）。

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const START_CMD: &str = "\
@echo off\r\n\
chcp 65001 >nul\r\n\
title SixM Pro Dedicated Server\r\n\
set SIXM_UDP_BUF_MB=16\r\n\
start \"\" \"%~dp0SixM-Pro-Server.exe\"\r\n";

const README_TXT: &str = "\
SixM Pro 独立专服绿色包（适用于 i7-9750H / 16GB 笔记本纯中转开服）\r\n\
===================================================================\r\n\
\r\n\
1. 本压缩包不需要任何 GTA6 游戏本体，零显卡负载，内存仅约 15MB。\r\n\
2. 解压到笔记本任意目录后，双击「一键启动独立服务器.cmd」或「SixM-Pro-Server.exe」。\r\n\
3. 若与朋友在不同外网，请在同一台笔记本运行 EasyTier 或 ChmlFrp（frpc.exe），\r\n\
   并在控制台「穿透与开服包」填入公网地址与端口，点「复制邀请文案」发给好友。\r\n\
4. 若同一 Wi-Fi / 网线 / EasyTier 虚拟网内联机，朋友打开 SixM-Pro-Client.exe\r\n\
   会自动在「局域网发现」中看到你的房间。\r\n";

fn add_file(zip: &mut ZipWriter<File>, archive_name: &str, src: &Path, opts: SimpleFileOptions) -> Result<(), String> {
    let bytes = fs::read(src).map_err(|e| format!("读取 {} 失败：{e}", src.display()))?;
    zip.start_file(archive_name, opts).map_err(|e| e.to_string())?;
    zip.write_all(&bytes).map_err(|e| e.to_string())
}

fn add_dir_recursive(
    zip: &mut ZipWriter<File>,
    root: &Path,
    prefix: &str,
    opts: SimpleFileOptions,
) -> Result<(), String> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = fs::read_dir(&dir).map_err(|e| format!("读取目录 {} 失败：{e}", dir.display()))?;
        for entry in rd.flatten() {
            let p = entry.path();
            let rel = p
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            let archive_path = if prefix.is_empty() {
                rel
            } else {
                format!("{prefix}/{rel}")
            };
            if p.is_dir() {
                stack.push(p);
            } else {
                add_file(zip, &archive_path, &p, opts)?;
            }
        }
    }
    Ok(())
}

pub fn export_laptop_pack(server_dir: &Path, current_exe: &Path, out_zip: &Path) -> Result<(u64, usize), String> {
    let srv_exe = server_dir.join("sixm-server.exe");
    if !srv_exe.is_file() {
        return Err(format!("找不到 {}", srv_exe.display()));
    }
    if let Some(parent) = out_zip.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = File::create(out_zip).map_err(|e| format!("创建 {} 失败：{e}", out_zip.display()))?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let mut count = 0usize;
    if current_exe.is_file() {
        add_file(&mut zip, "SixM-Pro-Server.exe", current_exe, opts)?;
        count += 1;
    }
    add_file(&mut zip, "sixm-server.exe", &srv_exe, opts)?;
    count += 1;

    for optional in ["server.toml", "admins.txt", "frpc.exe", "frpc.ini", "room-save-seed.zip"] {
        let p = server_dir.join(optional);
        if p.is_file() {
            add_file(&mut zip, optional, &p, opts)?;
            count += 1;
        }
    }
    let res_dir = server_dir.join("resources");
    if res_dir.is_dir() {
        add_dir_recursive(&mut zip, &res_dir, "resources", opts)?;
        count += 1;
    }

    zip.start_file("一键启动独立服务器.cmd", opts).map_err(|e| e.to_string())?;
    zip.write_all(START_CMD.as_bytes()).map_err(|e| e.to_string())?;
    zip.start_file("笔记本开服说明.txt", opts).map_err(|e| e.to_string())?;
    zip.write_all(README_TXT.as_bytes()).map_err(|e| e.to_string())?;
    count += 2;

    zip.finish().map_err(|e| e.to_string())?;
    let size = fs::metadata(out_zip).map(|m| m.len()).unwrap_or(0);
    Ok((size, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_portable_laptop_bundle_zip() {
        let dir = std::env::temp_dir().join("sixm_pro_bundle_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("resources").join("save")).unwrap();
        fs::write(dir.join("sixm-server.exe"), b"MZ-dummy").unwrap();
        fs::write(dir.join("server.toml"), b"bind = \"0.0.0.0:30120\"\n").unwrap();
        fs::write(dir.join("resources").join("save").join("client.luau"), b"-- ok").unwrap();
        let zip_path = dir.join("out.zip");
        let fake_exe = dir.join("SixM-Pro-Server.exe");
        fs::write(&fake_exe, b"MZ-gui").unwrap();

        let (size, items) = export_laptop_pack(&dir, &fake_exe, &zip_path).unwrap();
        assert!(size > 0 && items >= 4);

        let arch = zip::ZipArchive::new(File::open(&zip_path).unwrap()).unwrap();
        let names: Vec<String> = (0..arch.len())
            .map(|i| arch.name_for_index(i).unwrap().to_string())
            .collect();
        assert!(names.contains(&"SixM-Pro-Server.exe".to_string()));
        assert!(names.contains(&"sixm-server.exe".to_string()));
        assert!(names.contains(&"resources/save/client.luau".to_string()));
        assert!(names.contains(&"一键启动独立服务器.cmd".to_string()));
        let _ = fs::remove_dir_all(&dir);
    }
}
