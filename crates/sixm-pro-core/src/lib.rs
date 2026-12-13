//! SixM Pro 共享核心库：
//! - 房间地址 / 密码 / 邀请卡解析
//! - 跨网卡 / 虚拟局域网 UDP 30126 自动发现广播
//! - 纯 Win32 硬件与实时负载监测（适配 i7-9750H + 16GB 专服）
//! - 一键 Windows 防火墙 UDP 放行
//! - GitHub (`kxbqn03/sixm-pro`) 自动更新引擎

pub mod easytier;
pub mod firewall;
pub mod lan_beacon;
pub mod quic_probe;
pub mod room;
pub mod save_seed;
pub mod smart_proxy;
pub mod sysinfo;
pub mod updater;
pub mod window;

/// 将字节数格式化为人类可读体积（KB / MB / GB）。
pub fn human_size(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if bytes >= 1024 {
        format!("{:.0} KB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// 生成毫秒级时间戳文本。
pub fn epoch_millis_stamp() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03}", d.as_secs(), d.subsec_millis())
}

/// 递归统计目录（文件数、字节总和、最新修改时间）。
pub fn dir_stats(p: &std::path::Path) -> (u64, u64, Option<std::time::SystemTime>) {
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut newest: Option<std::time::SystemTime> = None;
    let mut stack = vec![p.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                stack.push(e.path());
            } else {
                files += 1;
                bytes += md.len();
                if let Ok(t) = md.modified() {
                    if newest.is_none_or(|n| t > n) {
                        newest = Some(t);
                    }
                }
            }
        }
    }
    (files, bytes, newest)
}

/// 把 `SystemTime` 格式化为本地东八区 `YYYY-MM-DD HH:MM`。
pub fn format_time_cn(t: Option<std::time::SystemTime>) -> String {
    let Some(t) = t else { return "—".into() };
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs() as i64 + 8 * 3600;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d2) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d2:02} {:02}:{:02}", rem / 3600, (rem % 3600) / 60)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_size_formats_units() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
    }
}
