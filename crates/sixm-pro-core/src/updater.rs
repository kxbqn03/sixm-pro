//! GitHub (`kxbqn03/sixm-pro`) 统一发布检测、国内镜像回退与增量更新工具。

use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

pub const RELEASE_REPO: &str = "kxbqn03/sixm-pro";
const GITHUB_MIRRORS: &[&str] = &["https://ghfast.top/", "https://gh-proxy.com/"];

#[derive(Clone, Debug, Serialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReleaseInfo {
    pub tag: String,
    pub html_url: String,
    pub notes: String,
    pub assets: Vec<ReleaseAsset>,
}

/// API 元数据请求客户端（6s 建连 / 18s 全局超时）。
pub fn http_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::WebPki)
            .build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            .user_agent("SixM-Pro/1.0")
            .timeout_connect(Some(Duration::from_secs(6)))
            .timeout_global(Some(Duration::from_secs(18)))
            .build()
            .into()
    })
}

/// 大文件/安装包下载客户端（8s 建连 / 120s 全局超时，确保国内镜像下载 ~15 MiB EXE 不会超时）。
pub fn download_agent() -> &'static ureq::Agent {
    static DL_AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    DL_AGENT.get_or_init(|| {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::WebPki)
            .build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            .user_agent("SixM-Pro/1.0")
            .timeout_connect(Some(Duration::from_secs(8)))
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .into()
    })
}

pub fn parse_semver(tag: &str) -> (u64, u64, u64) {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    let core = clean.split('-').next().unwrap_or(clean);
    let mut parts = core.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

pub fn is_newer_tag(remote: &str, current: &str) -> bool {
    parse_semver(remote) > parse_semver(current)
}

/// 为 `github.com` 链接生成候选 URL：国内镜像优先，直连兜底。
pub fn mirror_candidates(url: &str) -> Vec<String> {
    if url.starts_with("https://github.com/") {
        let mut out: Vec<String> = GITHUB_MIRRORS.iter().map(|m| format!("{m}{url}")).collect();
        out.push(url.to_string());
        out
    } else {
        vec![url.to_string()]
    }
}

pub fn get_text_with_mirror(url: &str) -> Result<String, String> {
    let mut last_err = String::new();
    for candidate in mirror_candidates(url) {
        match http_agent()
            .get(&candidate)
            .header("Accept", "application/vnd.github+json")
            .call()
        {
            Ok(resp) => match resp.into_body().read_to_string() {
                Ok(text) => return Ok(text),
                Err(e) => last_err = e.to_string(),
            },
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("请求失败：{last_err}"))
}

pub fn download_bytes_with_mirror(url: &str) -> Result<Vec<u8>, String> {
    let mut last_err = String::new();
    for candidate in mirror_candidates(url) {
        match download_agent().get(&candidate).call() {
            Ok(resp) => {
                let mut buf = Vec::new();
                if let Err(e) = resp.into_body().into_reader().read_to_end(&mut buf) {
                    last_err = e.to_string();
                    continue;
                }
                if !buf.is_empty() {
                    return Ok(buf);
                }
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("下载失败：{last_err}"))
}

/// 从 GitHub Release HTML 页面中提取 `/releases/tag/vX.Y.Z` 最高语义化版本号。
pub fn extract_tag_from_html(html: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let mut best: Option<(String, (u64, u64, u64))> = None;
    let mut rest = html;
    while let Some(idx) = rest.find(marker) {
        let after = &rest[idx + marker.len()..];
        let tag: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        if tag.starts_with(['v', 'V']) && tag.contains('.') {
            let ver = parse_semver(&tag);
            if ver != (0, 0, 0) {
                let take = match &best {
                    None => true,
                    Some((_, cur)) => ver > *cur,
                };
                if take {
                    best = Some((tag, ver));
                }
            }
        }
        rest = after;
    }
    best.map(|(t, _)| t)
}

pub fn build_fallback_release(tag: &str) -> ReleaseInfo {
    let clean = tag.trim();
    let base = format!("https://github.com/{RELEASE_REPO}/releases/download/{clean}");
    let names = [
        format!("SixM-Pro-Client-{clean}.exe"),
        format!("SixM-Pro-Server-{clean}.exe"),
        format!("sixm-cn-client-{clean}.zip"),
        format!("sixm-cn-server-{clean}.zip"),
        format!("SixM-Pro-Laptop-Server-Pack-{clean}.zip"),
    ];
    let assets = names
        .into_iter()
        .map(|name| ReleaseAsset {
            url: format!("{base}/{name}"),
            name,
            size: 0,
        })
        .collect();
    ReleaseInfo {
        tag: clean.to_string(),
        html_url: format!("https://github.com/{RELEASE_REPO}/releases/tag/{clean}"),
        notes: format!("已通过 GitHub Release 镜像识别最新版本 {clean}"),
        assets,
    }
}

fn fetch_latest_release_via_api() -> Result<ReleaseInfo, String> {
    let api_url = format!("https://api.github.com/repos/{RELEASE_REPO}/releases/latest");
    let raw = get_text_with_mirror(&api_url)?;
    let root: Value = serde_json::from_str(&raw).map_err(|e| format!("解析 Release JSON 失败：{e}"))?;
    let tag = root
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if tag.is_empty() {
        return Err("远端 Release 未返回有效版本号".into());
    }
    let html_url = root
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let notes = root
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .lines()
        .take(8)
        .collect::<Vec<_>>()
        .join("\n");
    let assets = root
        .get("assets")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let name = a.get("name")?.as_str()?.to_string();
                    let url = a.get("browser_download_url")?.as_str()?.to_string();
                    let size = a.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
                    Some(ReleaseAsset { name, url, size })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(ReleaseInfo {
        tag,
        html_url,
        notes,
        assets,
    })
}

fn fetch_latest_release_via_web() -> Result<ReleaseInfo, String> {
    let page_url = format!("https://github.com/{RELEASE_REPO}/releases/latest");
    let html = get_text_with_mirror(&page_url)?;
    let tag = extract_tag_from_html(&html)
        .ok_or_else(|| "镜像网页中未识别到有效 Release 版本标签".to_string())?;
    Ok(build_fallback_release(&tag))
}

pub fn fetch_latest_release() -> Result<ReleaseInfo, String> {
    match fetch_latest_release_via_api() {
        Ok(rel) => Ok(rel),
        Err(api_err) => fetch_latest_release_via_web().map_err(|web_err| format!("{api_err}; 镜像回退：{web_err}")),
    }
}

/// 从 zip 字节流提取匹配的特定文件名。
pub fn extract_file_from_zip(zip_bytes: &[u8], file_suffix: &str) -> Result<Vec<u8>, String> {
    let cursor = std::io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| format!("压缩包损坏：{e}"))?;
    let wanted = file_suffix.to_ascii_lowercase();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        let norm = entry.name().replace('\\', "/").to_ascii_lowercase();
        let file_name = norm.rsplit('/').next().unwrap_or(&norm);
        if file_name == wanted || norm.ends_with(&format!("/{wanted}")) {
            let mut data = Vec::new();
            entry.read_to_end(&mut data).map_err(|e| e.to_string())?;
            return Ok(data);
        }
    }
    Err(format!("压缩包内未找到 {file_suffix}"))
}

/// 把 zip 内容解压到目标目录；跳过 `preserve_names` 中已存在的文件以保护服务端配置/密钥。
pub fn extract_zip_preserving(
    zip_bytes: &[u8],
    dest_dir: &Path,
    preserve_names: &[&str],
) -> Result<usize, String> {
    let cursor = std::io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| format!("压缩包损坏：{e}"))?;
    let mut written = 0usize;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let target = dest_dir.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            continue;
        }
        let rel_norm = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        if target.exists()
            && preserve_names
                .iter()
                .any(|p| rel_norm == p.to_ascii_lowercase())
        {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out = fs::File::create(&target).map_err(|e| format!("写入 {} 失败：{e}", target.display()))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        written += 1;
    }
    Ok(written)
}

pub fn validate_windows_exe(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 200_000 || !bytes.starts_with(b"MZ") {
        return Err(format!(
            "下载产物不是有效的 Windows 可执行文件（{} 字节）",
            bytes.len()
        ));
    }
    Ok(())
}

/// 下载新版 EXE 至 `<current_exe>.new` 并校验 MZ PE 头。
pub fn stage_self_update(url: &str, current_exe: &Path) -> Result<PathBuf, String> {
    let bytes = download_bytes_with_mirror(url)?;
    validate_windows_exe(&bytes)?;
    let staged = PathBuf::from(format!("{}.new", current_exe.display()));
    fs::write(&staged, &bytes).map_err(|e| format!("写入临时更新包失败：{e}"))?;
    Ok(staged)
}

/// 清理上次自动更新遗留的 `.old` / `.new` 文件。
pub fn cleanup_old_self_update() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let _ = fs::remove_file(format!("{}.old", exe.display()));
    let _ = fs::remove_file(format!("{}.new", exe.display()));
}

/// 生成隐藏 CMD 批处理，等待当前进程退出后原子替换 EXE 并自动拉起新版。
pub fn spawn_replace_and_restart(current_exe: &Path, staged_new: &Path) -> Result<(), String> {
    let pid = std::process::id();
    let old_path = format!("{}.old", current_exe.display());
    let work_dir = current_exe
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".".to_string());
    let script_path = std::env::temp_dir().join(format!("sixm_pro_upd_{pid}.cmd"));
    let exe_str = current_exe.display();
    let new_str = staged_new.display();
    let script = format!(
        "@echo off\r\nchcp 65001 >nul\r\nsetlocal\r\nfor /l %%i in (1,1,15) do (\r\n  tasklist /FI \"PID eq {pid}\" 2>nul | find \"{pid}\" >nul\r\n  if errorlevel 1 goto :swap\r\n  ping -n 2 127.0.0.1 >nul\r\n)\r\n:swap\r\nmove /Y \"{exe_str}\" \"{old_path}\" >nul 2>nul\r\nmove /Y \"{new_str}\" \"{exe_str}\" >nul 2>nul\r\nif exist \"{exe_str}\" (\r\n  start \"\" /D \"{work_dir}\" \"{exe_str}\"\r\n)\r\ndel \"%~f0\" >nul 2>nul\r\n"
    );
    fs::write(&script_path, script.as_bytes()).map_err(|e| format!("写替换脚本失败：{e}"))?;
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", &script_path.to_string_lossy()]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn().map_err(|e| format!("拉起自更新守护失败：{e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_compares_correctly() {
        assert!(is_newer_tag("v1.0.1", "v1.0.0"));
        assert!(is_newer_tag("v1.1.0", "1.0.9"));
        assert!(!is_newer_tag("v1.0.0", "v1.0.0"));
        assert!(!is_newer_tag("v0.9.9", "v1.0.0"));
    }

    #[test]
    fn pe_validation_rejects_html_and_accepts_mz_binary() {
        assert!(validate_windows_exe(b"<html>404</html>").is_err());
        let mut fake_pe = vec![0u8; 200_100];
        fake_pe[0] = b'M';
        fake_pe[1] = b'Z';
        assert!(validate_windows_exe(&fake_pe).is_ok());
        fake_pe[0] = b'X';
        assert!(validate_windows_exe(&fake_pe).is_err());
    }

    #[test]
    fn extracts_tag_from_release_html_and_builds_assets() {
        let html = r#"<a href="/kxbqn03/sixm-pro/releases/tag/v1.3.2">old</a>
                      <a href="/kxbqn03/sixm-pro/releases/tag/v1.3.3">new</a>"#;
        let tag = extract_tag_from_html(html).unwrap();
        assert_eq!(tag, "v1.3.3");
        let rel = build_fallback_release(&tag);
        assert_eq!(rel.tag, "v1.3.3");
        assert!(rel.assets.iter().any(|a| a.name == "SixM-Pro-Client-v1.3.3.exe"));
        assert!(rel.assets.iter().any(|a| a.name == "SixM-Pro-Server-v1.3.3.exe"));
    }

    #[test]
    fn github_candidates_prefer_mirrors_and_fallback_direct() {
        let raw = "https://github.com/fatedier/frp/releases/download/v0.51.2/frp_0.51.2_windows_amd64.zip";
        let cands = mirror_candidates(raw);
        assert_eq!(
            cands,
            vec![
                format!("https://ghfast.top/{raw}"),
                format!("https://gh-proxy.com/{raw}"),
                raw.to_string(),
            ]
        );
        let api = "https://api.github.com/repos/kxbqn03/sixm-pro/releases/latest";
        assert_eq!(mirror_candidates(api), vec![api.to_string()]);
    }
}
