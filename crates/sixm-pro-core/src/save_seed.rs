//! 房间开局基准存档（`room-save-seed.zip`）+ 每位玩家独立云存档（`player-saves/<key>.zip`）打包、校验、HTTP 种子服务与客户端同步。

use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const SEED_HTTP_PORT: u16 = 30122;
pub const CLIENT_SEED_FORWARD_PORT: u16 = 30127;
pub const SEED_FILENAME: &str = "room-save-seed.zip";
pub const PLAYER_SAVES_DIR: &str = "player-saves";
pub const MAX_SEED_BYTES: usize = 16 * 1024 * 1024;
const MAX_ZIP_FILES: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedMeta {
    pub tag: String,
    pub files: usize,
    pub zip_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerSaveEntry {
    pub key: String,
    pub name: String,
    pub tag: String,
    pub files: usize,
    pub size: u64,
    pub updated_secs: u64,
}

#[derive(Clone, Debug)]
pub struct PulledSave {
    pub bytes: Vec<u8>,
    pub kind: String,
    pub tag: String,
    pub updated_secs: u64,
    pub source_base: String,
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// 两轮 64-bit FNV-1a + 字节长度生成 12 位确定性十六进制标识。
pub fn seed_tag(bytes: &[u8]) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0xaf63_bd4c_8601_b7df;
    for &b in bytes {
        h1 ^= b as u64;
        h1 = h1.wrapping_mul(0x0100_0000_01b3);
        h2 = h2.wrapping_mul(0x0100_0000_01b3);
        h2 ^= (b as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    }
    let mixed = h1 ^ h2.rotate_left(17) ^ ((bytes.len() as u64).wrapping_mul(0x9e37_79b1));
    format!("{:012x}", mixed & 0x0000_ffff_ffff_ffff)
}

pub fn sanitize_player_key(raw: &str) -> Option<String> {
    let s = raw.trim();
    if !(6..=64).contains(&s.len()) {
        return None;
    }
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Some(s.to_string())
    } else {
        None
    }
}

/// 智能定位存档根目录（允许玩家选 `<root>`、`data`、`<tid>`、`saves` 或 `0009000000000001` 任意层级）。
pub fn locate_saves_root(input: &Path) -> Result<PathBuf, String> {
    if !input.is_dir() {
        return Err(format!("所选路径不是有效目录：{}", input.display()));
    }
    let name = input
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if name == "saves" {
        return Ok(input.to_path_buf());
    }
    if input.join("0009000000000001").is_dir() {
        return Ok(input.to_path_buf());
    }
    if name.starts_with("0009") {
        if let Some(parent) = input.parent() {
            return Ok(parent.to_path_buf());
        }
    }
    if input.join("saves").is_dir() {
        return Ok(input.join("saves"));
    }
    if let Ok(rd) = fs::read_dir(input) {
        for e in rd.flatten() {
            let sub = e.path();
            if sub.is_dir() && sub.join("saves").is_dir() {
                return Ok(sub.join("saves"));
            }
        }
    }
    for sub_name in ["data-online", "data"] {
        let base = input.join(sub_name);
        if let Ok(rd) = fs::read_dir(&base) {
            for e in rd.flatten() {
                let sub = e.path();
                if sub.is_dir() && sub.join("saves").is_dir() {
                    return Ok(sub.join("saves"));
                }
            }
        }
    }
    Err("所选目录下未找到 saves 存档目录（请选择包含 saves 或 0009... 槽位的文件夹）".into())
}

fn should_skip_save_file(name_lower: &str) -> bool {
    name_lower.ends_with(".dmp")
        || name_lower.ends_with(".log")
        || name_lower == "telemetrycache.dat"
        || name_lower.ends_with(".tmp")
}

pub fn pack_saves_dir_to_bytes(src: &Path) -> Result<(Vec<u8>, SeedMeta), String> {
    let root = locate_saves_root(src)?;
    let mut files_to_pack: Vec<(String, PathBuf)> = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                let fname = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if should_skip_save_file(&fname) {
                    continue;
                }
                if let Ok(rel) = p.strip_prefix(&root) {
                    let norm = rel.to_string_lossy().replace('\\', "/");
                    if !norm.is_empty() {
                        files_to_pack.push((norm, p));
                    }
                }
            }
        }
    }
    if files_to_pack.is_empty() {
        return Err("存档目录为空，没有可打包的存档文件".into());
    }
    if files_to_pack.len() > MAX_ZIP_FILES {
        return Err(format!("存档文件数量过多（{} > {MAX_ZIP_FILES}）", files_to_pack.len()));
    }
    files_to_pack.sort_by(|a, b| a.0.cmp(&b.0));

    let mut cur = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (rel, path) in &files_to_pack {
            let data = fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
            zw.start_file(rel, opts).map_err(|e| e.to_string())?;
            zw.write_all(&data).map_err(|e| e.to_string())?;
        }
        zw.finish().map_err(|e| e.to_string())?;
    }
    let bytes = cur.into_inner();
    if bytes.len() > MAX_SEED_BYTES {
        return Err(format!(
            "打包体积过大（{} > 16 MB 上限），请确认未包含非存档大文件",
            crate::human_size(bytes.len() as u64)
        ));
    }
    let meta = SeedMeta {
        tag: seed_tag(&bytes),
        files: files_to_pack.len(),
        zip_bytes: bytes.len() as u64,
    };
    Ok((bytes, meta))
}

pub fn pack_saves_dir_to_zip(src: &Path, dst_zip: &Path) -> Result<SeedMeta, String> {
    let (bytes, meta) = pack_saves_dir_to_bytes(src)?;
    if let Some(parent) = dst_zip.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("建目录 {} 失败：{e}", parent.display()))?;
    }
    let tmp = dst_zip.with_extension("zip.tmp");
    fs::write(&tmp, &bytes).map_err(|e| format!("写入 {} 失败：{e}", tmp.display()))?;
    if dst_zip.exists() {
        let _ = fs::remove_file(dst_zip);
    }
    fs::rename(&tmp, dst_zip).map_err(|e| format!("落盘 {} 失败：{e}", dst_zip.display()))?;
    Ok(meta)
}

fn clean_rel_zip_entry(raw: &str) -> Result<Option<PathBuf>, String> {
    let norm = raw.replace('\\', "/");
    let trimmed = norm.trim_start_matches("./");
    if trimmed.is_empty() || trimmed.ends_with('/') {
        return Ok(None);
    }
    if trimmed.starts_with('/') || trimmed.contains(':') || trimmed.contains('\0') {
        return Err(format!("ZIP 条目路径非法：{raw}"));
    }
    let mut pb = PathBuf::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("ZIP 含目录穿越条目：{raw}"));
        }
        pb.push(seg);
    }
    if pb.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(pb))
}

pub fn validate_save_zip_bytes(bytes: &[u8]) -> Result<SeedMeta, String> {
    if bytes.len() < 22 || bytes[0] != 0x50 || bytes[1] != 0x4B {
        return Err("无效的 ZIP 压缩包".into());
    }
    if bytes.len() > MAX_SEED_BYTES {
        return Err("存档压缩包超过 16 MB 限制".into());
    }
    let mut arch = ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("ZIP 解析失败：{e}"))?;
    let mut files = 0usize;
    let mut total_unpacked: u64 = 0;
    for i in 0..arch.len() {
        let entry = arch.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        if clean_rel_zip_entry(entry.name())?.is_none() {
            continue;
        }
        files += 1;
        if files > MAX_ZIP_FILES {
            return Err(format!("存档条目超过上限 {MAX_ZIP_FILES}"));
        }
        total_unpacked = total_unpacked.saturating_add(entry.size());
        if total_unpacked > (MAX_SEED_BYTES as u64) * 4 {
            return Err("存档解压后体积异常过大".into());
        }
    }
    if files == 0 {
        return Err("ZIP 压缩包内没有有效存档文件".into());
    }
    Ok(SeedMeta {
        tag: seed_tag(bytes),
        files,
        zip_bytes: bytes.len() as u64,
    })
}

pub fn import_seed_zip(src_zip: &Path, dst_zip: &Path) -> Result<SeedMeta, String> {
    let bytes = fs::read(src_zip).map_err(|e| format!("读取 {} 失败：{e}", src_zip.display()))?;
    let meta = validate_save_zip_bytes(&bytes)?;
    if let Some(parent) = dst_zip.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("建目录 {} 失败：{e}", parent.display()))?;
    }
    fs::write(dst_zip, &bytes).map_err(|e| format!("保存 {} 失败：{e}", dst_zip.display()))?;
    Ok(meta)
}

pub fn inspect_seed_zip(zip_path: &Path) -> Option<SeedMeta> {
    let bytes = fs::read(zip_path).ok()?;
    validate_save_zip_bytes(&bytes).ok()
}

/// 若 ZIP 顶层全部套了 `saves/` 前缀，自动剥离 `saves/`，对齐 `<tid>\saves\...`。
pub fn extract_seed_zip_to_saves(zip_bytes: &[u8], saves_dir: &Path) -> Result<usize, String> {
    let meta = validate_save_zip_bytes(zip_bytes)?;
    let mut arch = ZipArchive::new(Cursor::new(zip_bytes)).map_err(|e| e.to_string())?;
    let mut items: Vec<(PathBuf, Vec<u8>)> = Vec::with_capacity(meta.files);
    for i in 0..arch.len() {
        let mut entry = arch.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        let Some(rel) = clean_rel_zip_entry(entry.name())? else {
            continue;
        };
        let mut buf = Vec::with_capacity(entry.size().min(MAX_SEED_BYTES as u64) as usize);
        entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        items.push((rel, buf));
    }
    let all_prefixed_saves = !items.is_empty()
        && items.iter().all(|(p, _)| {
            p.components()
                .next()
                .is_some_and(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("saves"))
        });

    if saves_dir.exists() {
        fs::remove_dir_all(saves_dir).map_err(|e| format!("清理旧联机存档失败：{e}"))?;
    }
    fs::create_dir_all(saves_dir).map_err(|e| format!("重建联机存档目录失败：{e}"))?;

    let mut written = 0usize;
    for (rel, data) in items {
        let rel_final = if all_prefixed_saves {
            rel.strip_prefix("saves").map(Path::to_path_buf).unwrap_or(rel)
        } else {
            rel
        };
        if rel_final.as_os_str().is_empty() {
            continue;
        }
        let target = saves_dir.join(&rel_final);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&target, &data).map_err(|e| format!("写入 {} 失败：{e}", target.display()))?;
        written += 1;
    }
    if let Some(tid_dir) = saves_dir.parent() {
        let _ = fs::write(tid_dir.join("seed-tag.txt"), &meta.tag);
    }
    Ok(written)
}

pub fn saves_dir_has_files(saves_dir: &Path) -> bool {
    let mut stack = vec![saves_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                let fname = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !should_skip_save_file(&fname) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn newest_save_mtime_secs(saves_dir: &Path) -> u64 {
    let mut newest = 0u64;
    let mut stack = vec![saves_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                if let Ok(md) = e.metadata() {
                    if let Ok(t) = md.modified() {
                        let s = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                        if s > newest {
                            newest = s;
                        }
                    }
                }
            }
        }
    }
    newest
}

fn player_index_path(server_dir: &Path) -> PathBuf {
    server_dir.join(PLAYER_SAVES_DIR).join("index.json")
}

pub fn list_player_saves(server_dir: &Path) -> Vec<PlayerSaveEntry> {
    let p = player_index_path(server_dir);
    let Ok(txt) = fs::read_to_string(&p) else {
        return Vec::new();
    };
    let mut entries: Vec<PlayerSaveEntry> = serde_json::from_str(&txt).unwrap_or_default();
    let base = server_dir.join(PLAYER_SAVES_DIR);
    entries.retain(|e| base.join(format!("{}.zip", e.key)).is_file());
    entries.sort_by(|a, b| b.updated_secs.cmp(&a.updated_secs));
    entries
}

pub fn delete_player_save(server_dir: &Path, key: &str) -> Result<(), String> {
    let clean = sanitize_player_key(key).ok_or_else(|| "玩家 ID 无效".to_string())?;
    let base = server_dir.join(PLAYER_SAVES_DIR);
    let zip_p = base.join(format!("{clean}.zip"));
    let bak_p = base.join(format!("{clean}.zip.bak"));
    if zip_p.exists() {
        fs::remove_file(&zip_p).map_err(|e| format!("删除存档失败：{e}"))?;
    }
    if bak_p.exists() {
        let _ = fs::remove_file(&bak_p);
    }
    let idx_p = player_index_path(server_dir);
    if let Ok(txt) = fs::read_to_string(&idx_p) {
        if let Ok(mut entries) = serde_json::from_str::<Vec<PlayerSaveEntry>>(&txt) {
            entries.retain(|e| e.key != clean);
            if let Ok(new_txt) = serde_json::to_string_pretty(&entries) {
                let _ = fs::write(&idx_p, new_txt);
            }
        }
    }
    Ok(())
}

static PLAYER_INDEX_LOCK: Mutex<()> = Mutex::new(());

fn store_player_save(
    server_dir: &Path,
    key: &str,
    name: &str,
    bytes: &[u8],
) -> Result<PlayerSaveEntry, String> {
    let clean_key = sanitize_player_key(key).ok_or_else(|| "玩家 ID 无效（需 6~64 位字母数字_-）".to_string())?;
    let meta = validate_save_zip_bytes(bytes)?;
    let _guard = PLAYER_INDEX_LOCK.lock().unwrap();
    let dir = server_dir.join(PLAYER_SAVES_DIR);
    fs::create_dir_all(&dir).map_err(|e| format!("创建 player-saves 目录失败：{e}"))?;

    let target = dir.join(format!("{clean_key}.zip"));
    let bak = dir.join(format!("{clean_key}.zip.bak"));
    let tmp = dir.join(format!("{clean_key}.zip.tmp"));
    fs::write(&tmp, bytes).map_err(|e| format!("写入临时云存档失败：{e}"))?;
    if target.exists() {
        let _ = fs::remove_file(&bak);
        let _ = fs::rename(&target, &bak);
    }
    fs::rename(&tmp, &target).map_err(|e| format!("保存云存档失败：{e}"))?;

    let clean_name = name
        .chars()
        .filter(|c| !c.is_control())
        .take(32)
        .collect::<String>()
        .trim()
        .to_string();
    let entry = PlayerSaveEntry {
        key: clean_key.clone(),
        name: if clean_name.is_empty() {
            clean_key.clone()
        } else {
            clean_name
        },
        tag: meta.tag,
        files: meta.files,
        size: meta.zip_bytes,
        updated_secs: now_epoch_secs(),
    };
    let idx_p = player_index_path(server_dir);
    let mut list: Vec<PlayerSaveEntry> = fs::read_to_string(&idx_p)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    list.retain(|e| e.key != clean_key);
    list.push(entry.clone());
    list.sort_by(|a, b| b.updated_secs.cmp(&a.updated_secs));
    if let Ok(json_txt) = serde_json::to_string_pretty(&list) {
        let _ = fs::write(&idx_p, json_txt);
    }
    Ok(entry)
}

pub struct SeedHttpServer {
    local_port: u16,
    server_dir: Arc<Mutex<PathBuf>>,
    stop: Arc<AtomicBool>,
}

impl SeedHttpServer {
    pub fn start(bind_addr: &str, server_dir: PathBuf) -> Result<Self, String> {
        let listener =
            TcpListener::bind(bind_addr).map_err(|e| format!("启动基准存档服务 ({bind_addr}) 失败：{e}"))?;
        let local_port = listener.local_addr().map(|a| a.port()).unwrap_or(SEED_HTTP_PORT);
        let _ = listener.set_nonblocking(true);
        let dir_arc = Arc::new(Mutex::new(server_dir));
        let dir_bg = Arc::clone(&dir_arc);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let d = Arc::clone(&dir_bg);
                        std::thread::spawn(move || handle_http_conn(stream, &d));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(60));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(120)),
                }
            }
        });

        Ok(Self {
            local_port,
            server_dir: dir_arc,
            stop,
        })
    }

    pub fn port(&self) -> u16 {
        self.local_port
    }

    pub fn set_server_dir(&self, dir: PathBuf) {
        if let Ok(mut g) = self.server_dir.lock() {
            *g = dir;
        }
    }
}

impl Drop for SeedHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn parse_query_param(query: &str, wanted: &str) -> Option<String> {
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if k.eq_ignore_ascii_case(wanted) {
            return Some(percent_decode_lossy(v));
        }
    }
    None
}

fn percent_decode_lossy(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    extra_headers: &[(&str, String)],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn write_json_response(stream: &mut TcpStream, status: &str, val: serde_json::Value) {
    let body = val.to_string();
    write_http_response(
        stream,
        status,
        "application/json; charset=utf-8",
        &[],
        body.as_bytes(),
    );
}

fn handle_http_conn(mut stream: TcpStream, dir_arc: &Arc<Mutex<PathBuf>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(12)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(12)));

    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        if buf.len() > 64 * 1024 {
            write_json_response(&mut stream, "431 Request Header Fields Too Large", json!({"error":"headers too large"}));
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = find_header_end(&buf) {
                    header_end = pos;
                    break;
                }
            }
            Err(_) => return,
        }
    }

    let head_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head_str.lines();
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let mut content_length: usize = 0;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }

    let server_dir = dir_arc.lock().unwrap().clone();
    if server_dir.as_os_str().is_empty() {
        write_json_response(&mut stream, "503 Service Unavailable", json!({"error":"server_dir not ready"}));
        return;
    }

    if method.eq_ignore_ascii_case("GET") && path == "/seed/meta" {
        let seed_path = server_dir.join(SEED_FILENAME);
        let meta = inspect_seed_zip(&seed_path);
        let player_count = list_player_saves(&server_dir).len();
        let body = match meta {
            Some(m) => json!({
                "available": true,
                "tag": m.tag,
                "files": m.files,
                "size": m.zip_bytes,
                "player_saves_count": player_count,
            }),
            None => json!({
                "available": false,
                "tag": "",
                "files": 0,
                "size": 0,
                "player_saves_count": player_count,
            }),
        };
        write_json_response(&mut stream, "200 OK", body);
        return;
    }

    if method.eq_ignore_ascii_case("GET") && path == "/seed/download" {
        let seed_path = server_dir.join(SEED_FILENAME);
        if let Ok(bytes) = fs::read(&seed_path) {
            if let Ok(meta) = validate_save_zip_bytes(&bytes) {
                write_http_response(
                    &mut stream,
                    "200 OK",
                    "application/zip",
                    &[
                        ("X-Seed-Tag", meta.tag),
                        ("X-Save-Kind", "room-seed".to_string()),
                    ],
                    &bytes,
                );
                return;
            }
        }
        write_json_response(&mut stream, "404 Not Found", json!({"error":"no room starter save"}));
        return;
    }

    if method.eq_ignore_ascii_case("GET") && path == "/save/pull" {
        let key_opt = parse_query_param(query, "key").and_then(|k| sanitize_player_key(&k));
        if let Some(ref key) = key_opt {
            let player_zip = server_dir.join(PLAYER_SAVES_DIR).join(format!("{key}.zip"));
            if let Ok(bytes) = fs::read(&player_zip) {
                if let Ok(meta) = validate_save_zip_bytes(&bytes) {
                    let updated = fs::metadata(&player_zip)
                        .and_then(|m| m.modified())
                        .ok()
                        .map(|t| t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs())
                        .unwrap_or(0);
                    write_http_response(
                        &mut stream,
                        "200 OK",
                        "application/zip",
                        &[
                            ("X-Seed-Tag", meta.tag),
                            ("X-Save-Kind", "player-cloud".to_string()),
                            ("X-Save-Updated", updated.to_string()),
                        ],
                        &bytes,
                    );
                    return;
                }
            }
        }
        let seed_path = server_dir.join(SEED_FILENAME);
        if let Ok(bytes) = fs::read(&seed_path) {
            if let Ok(meta) = validate_save_zip_bytes(&bytes) {
                write_http_response(
                    &mut stream,
                    "200 OK",
                    "application/zip",
                    &[
                        ("X-Seed-Tag", meta.tag),
                        ("X-Save-Kind", "room-seed".to_string()),
                        ("X-Save-Updated", "0".to_string()),
                    ],
                    &bytes,
                );
                return;
            }
        }
        write_json_response(&mut stream, "404 Not Found", json!({"error":"no cloud save or seed"}));
        return;
    }

    if method.eq_ignore_ascii_case("POST") && path == "/save/push" {
        if content_length == 0 || content_length > MAX_SEED_BYTES {
            write_json_response(&mut stream, "400 Bad Request", json!({"error":"invalid Content-Length"}));
            return;
        }
        let mut body = Vec::with_capacity(content_length);
        let already = &buf[header_end..];
        let take = already.len().min(content_length);
        body.extend_from_slice(&already[..take]);
        while body.len() < content_length {
            let need = (content_length - body.len()).min(16384);
            let mut tmp = vec![0u8; need];
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => body.extend_from_slice(&tmp[..n]),
                Err(_) => break,
            }
        }
        if body.len() != content_length {
            write_json_response(&mut stream, "400 Bad Request", json!({"error":"incomplete body"}));
            return;
        }
        let key = parse_query_param(query, "key").unwrap_or_default();
        let name = parse_query_param(query, "name").unwrap_or_default();
        match store_player_save(&server_dir, &key, &name, &body) {
            Ok(entry) => {
                write_json_response(&mut stream, "200 OK", json!({ "ok": true, "entry": entry }));
            }
            Err(e) => {
                write_json_response(&mut stream, "400 Bad Request", json!({ "ok": false, "error": e }));
            }
        }
        return;
    }

    write_json_response(&mut stream, "404 Not Found", json!({"error":"not found"}));
}

fn seed_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(3)))
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .into()
}

pub fn pull_save_from_candidates(bases: &[String], player_key: &str) -> Result<PulledSave, String> {
    let agent = seed_agent();
    let clean_key = crate::room::percent_encode(player_key.trim());
    let mut last_err = String::new();
    for base in bases {
        let base_trimmed = base.trim().trim_end_matches('/');
        if base_trimmed.is_empty() {
            continue;
        }
        let url = format!("{base_trimmed}/save/pull?key={clean_key}");
        match agent.get(&url).call() {
            Ok(resp) => {
                let headers = resp.headers();
                let kind = headers
                    .get("X-Save-Kind")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("room-seed")
                    .to_string();
                let tag = headers
                    .get("X-Seed-Tag")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let updated_secs = headers
                    .get("X-Save-Updated")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let mut bytes = Vec::new();
                if let Err(e) = resp.into_body().into_reader().read_to_end(&mut bytes) {
                    last_err = e.to_string();
                    continue;
                }
                if validate_save_zip_bytes(&bytes).is_ok() {
                    return Ok(PulledSave {
                        bytes,
                        kind,
                        tag,
                        updated_secs,
                        source_base: base_trimmed.to_string(),
                    });
                }
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }
    Err(if last_err.is_empty() {
        "没有可用的存档服务节点".into()
    } else {
        format!("拉取专服存档失败：{last_err}")
    })
}

pub fn download_room_seed_from_candidates(bases: &[String]) -> Result<PulledSave, String> {
    let agent = seed_agent();
    let mut last_err = String::new();
    for base in bases {
        let base_trimmed = base.trim().trim_end_matches('/');
        if base_trimmed.is_empty() {
            continue;
        }
        let url = format!("{base_trimmed}/seed/download");
        match agent.get(&url).call() {
            Ok(resp) => {
                let tag = resp
                    .headers()
                    .get("X-Seed-Tag")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let mut bytes = Vec::new();
                if let Err(e) = resp.into_body().into_reader().read_to_end(&mut bytes) {
                    last_err = e.to_string();
                    continue;
                }
                if validate_save_zip_bytes(&bytes).is_ok() {
                    return Ok(PulledSave {
                        bytes,
                        kind: "room-seed".into(),
                        tag,
                        updated_secs: 0,
                        source_base: base_trimmed.to_string(),
                    });
                }
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }
    Err(if last_err.is_empty() {
        "没有可用的基准存档服务节点".into()
    } else {
        format!("拉取房间开局存档失败：{last_err}")
    })
}

pub fn push_player_save_to_candidates(
    bases: &[String],
    player_key: &str,
    player_name: &str,
    zip_bytes: &[u8],
) -> Result<String, String> {
    let _ = validate_save_zip_bytes(zip_bytes)?;
    let agent = seed_agent();
    let clean_key = crate::room::percent_encode(player_key.trim());
    let clean_name = crate::room::percent_encode(player_name.trim());
    let mut last_err = String::new();
    for base in bases {
        let base_trimmed = base.trim().trim_end_matches('/');
        if base_trimmed.is_empty() {
            continue;
        }
        let url = format!("{base_trimmed}/save/push?key={clean_key}&name={clean_name}");
        match agent
            .post(&url)
            .header("Content-Type", "application/zip")
            .send(zip_bytes)
        {
            Ok(resp) => {
                if resp.status().as_u16() == 200 {
                    return Ok(base_trimmed.to_string());
                }
                last_err = format!("HTTP {}", resp.status().as_u16());
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }
    Err(if last_err.is_empty() {
        "没有可达的专服云存档入口".into()
    } else {
        format!("上传个人云存档失败：{last_err}")
    })
}

pub fn write_zip_bytes_if_valid(dst: &Path, bytes: &[u8]) -> Result<SeedMeta, String> {
    let meta = validate_save_zip_bytes(bytes)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("建目录失败：{e}"))?;
    }
    let tmp = dst.with_extension("zip.tmp");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    fs::rename(&tmp, dst).map_err(|e| e.to_string())?;
    Ok(meta)
}

pub fn write_dummy_file_helper(dir: &Path, rel: &str, data: &[u8]) -> std::io::Result<()> {
    let p = dir.join(rel);
    if let Some(par) = p.parent() {
        fs::create_dir_all(par)?;
    }
    File::create(p)?.write_all(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_inspect_and_extract_roundtrip() {
        let base = std::env::temp_dir().join("sixm_pro_seed_roundtrip_test");
        let _ = fs::remove_dir_all(&base);
        let sp = base.join("sp").join("saves").join("0009000000000001");
        write_dummy_file_helper(&sp, "Player~abc/v1/0", b"starter-data").unwrap();
        write_dummy_file_helper(&sp, "crash.dmp", b"skip-me").unwrap();
        let zip_p = base.join(SEED_FILENAME);

        let meta = pack_saves_dir_to_zip(&base.join("sp"), &zip_p).unwrap();
        assert_eq!(meta.files, 1);
        let inspected = inspect_seed_zip(&zip_p).unwrap();
        assert_eq!(inspected, meta);

        let target = base.join("online").join("saves");
        let zip_bytes = fs::read(&zip_p).unwrap();
        let extracted = extract_seed_zip_to_saves(&zip_bytes, &target).unwrap();
        assert_eq!(extracted, 1);
        assert!(target.join("0009000000000001/Player~abc/v1/0").is_file());
        assert!(!target.join("0009000000000001/crash.dmp").exists());
        assert_eq!(
            fs::read_to_string(base.join("online").join("seed-tag.txt")).unwrap(),
            meta.tag
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn http_seed_server_room_seed_and_per_player_cloud_save_isolation() {
        let base = std::env::temp_dir().join("sixm_pro_seed_http_test");
        let _ = fs::remove_dir_all(&base);
        let srv_dir = base.join("srv");
        let src_seed = base.join("seed_src").join("0009000000000001");
        write_dummy_file_helper(&src_seed, "slot/0", b"room-starter-progress").unwrap();
        let meta = pack_saves_dir_to_zip(&base.join("seed_src"), &srv_dir.join(SEED_FILENAME)).unwrap();

        let srv = SeedHttpServer::start("127.0.0.1:0", srv_dir.clone()).unwrap();
        let url_base = format!("http://127.0.0.1:{}", srv.port());

        // Player A and Player B both pull room-seed initially
        let a1 = pull_save_from_candidates(&[url_base.clone()], "p_aaaaaa11").unwrap();
        assert_eq!(a1.kind, "room-seed");
        assert_eq!(a1.tag, meta.tag);
        let b1 = pull_save_from_candidates(&[url_base.clone()], "p_bbbbbb22").unwrap();
        assert_eq!(b1.kind, "room-seed");

        // Player A saves custom jacket & Player B saves custom hat
        let pa_dir = base.join("pa_src").join("0009000000000001");
        write_dummy_file_helper(&pa_dir, "slot/0", b"player-a-red-jacket").unwrap();
        let (pa_bytes, pa_meta) = pack_saves_dir_to_bytes(&base.join("pa_src")).unwrap();

        let pb_dir = base.join("pb_src").join("0009000000000001");
        write_dummy_file_helper(&pb_dir, "slot/0", b"player-b-gold-hat").unwrap();
        let (pb_bytes, pb_meta) = pack_saves_dir_to_bytes(&base.join("pb_src")).unwrap();

        push_player_save_to_candidates(&[url_base.clone()], "p_aaaaaa11", "张三", &pa_bytes).unwrap();
        push_player_save_to_candidates(&[url_base.clone()], "p_bbbbbb22", "李四", &pb_bytes).unwrap();

        // Each player pulls back their own isolated save
        let a2 = pull_save_from_candidates(&[url_base.clone()], "p_aaaaaa11").unwrap();
        assert_eq!(a2.kind, "player-cloud");
        assert_eq!(a2.tag, pa_meta.tag);

        let b2 = pull_save_from_candidates(&[url_base], "p_bbbbbb22").unwrap();
        assert_eq!(b2.kind, "player-cloud");
        assert_eq!(b2.tag, pb_meta.tag);

        let entries = list_player_saves(&srv_dir);
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e.key == "p_aaaaaa11" && e.name == "张三"));
        assert!(entries.iter().any(|e| e.key == "p_bbbbbb22" && e.name == "李四"));

        drop(srv);
        let _ = fs::remove_dir_all(&base);
    }
}
