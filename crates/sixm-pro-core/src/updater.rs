//! GitHub (`kxbqn03/sixm-pro`) 统一发布检测、国内镜像回退与增量更新工具。

use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::Path;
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

/// 统一使用 `NativeTls + RootCerts::WebPki`，避免 Rustls 未启用 feature 时运行期 panic。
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
            .timeout_global(Some(Duration::from_secs(18)))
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

pub fn get_text_with_mirror(url: &str) -> Result<String, String> {
    let mut last_err = String::new();
    let candidates = std::iter::once(url.to_string()).chain(
        GITHUB_MIRRORS
            .iter()
            .filter(|_| url.starts_with("https://github.com/"))
            .map(|m| format!("{m}{url}")),
    );
    for candidate in candidates {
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
    let candidates = std::iter::once(url.to_string()).chain(
        GITHUB_MIRRORS
            .iter()
            .filter(|_| url.starts_with("https://github.com/"))
            .map(|m| format!("{m}{url}")),
    );
    for candidate in candidates {
        match http_agent().get(&candidate).call() {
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

pub fn fetch_latest_release() -> Result<ReleaseInfo, String> {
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
}
