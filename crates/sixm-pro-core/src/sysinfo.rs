//! 纯 Win32 API 实时硬件与系统资源采样（零弹窗、零黑框），含笔记本专服性能建议。

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct HardwareSnapshot {
    pub cpu_brand: String,
    pub cpu_cores: usize,
    pub cpu_usage_pct: u32,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub ram_usage_pct: u32,
    pub recommended_threads: usize,
    pub recommended_udp_buf_mb: usize,
    pub tuning_badge: String,
}

#[derive(Clone, Copy, Default)]
pub struct CpuTimes {
    idle: u64,
    kernel: u64,
    user: u64,
}

pub fn sample_cpu_times() -> CpuTimes {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetSystemTimes;
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let ok = unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() };
    if !ok {
        return CpuTimes::default();
    }
    let to_u64 = |ft: FILETIME| ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    CpuTimes {
        idle: to_u64(idle),
        kernel: to_u64(kernel),
        user: to_u64(user),
    }
}

pub fn cpu_pct_between(prev: CpuTimes, curr: CpuTimes) -> u32 {
    let idle_d = curr.idle.saturating_sub(prev.idle);
    let total_d = curr.kernel.saturating_sub(prev.kernel) + curr.user.saturating_sub(prev.user);
    if total_d == 0 {
        return 0;
    }
    let busy = total_d.saturating_sub(idle_d);
    ((busy as f64 / total_d as f64) * 100.0).round().clamp(0.0, 100.0) as u32
}

pub fn read_cpu_brand() -> String {
    use windows::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW, RegOpenKeyExW,
    };
    use windows::core::w;
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return "x86_64 处理器".into();
        }
        let mut buf = [0u16; 128];
        let mut size = (buf.len() * 2) as u32;
        let ok = RegGetValueW(
            hkey,
            None,
            w!("ProcessorNameString"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    "x86_64 处理器".into()
}

pub fn read_memory_mb() -> (u64, u64, u32) {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut mem).is_ok() } {
        let total = mem.ullTotalPhys / (1024 * 1024);
        let avail = mem.ullAvailPhys / (1024 * 1024);
        let used = total.saturating_sub(avail);
        let pct = mem.dwMemoryLoad;
        (used, total, pct)
    } else {
        (0, 0, 0)
    }
}

pub fn recommended_server_tuning(cores: usize, total_ram_mb: u64) -> (usize, usize, String) {
    let threads = cores.clamp(4, 12);
    let udp_mb = if total_ram_mb >= 14_000 { 16 } else { 8 };
    let badge = if total_ram_mb >= 14_000 && cores >= 8 {
        format!("{threads} 线程 Tokio · {udp_mb} MiB UDP 缓冲 · i7 专服高性能档")
    } else {
        format!("{threads} 线程 Tokio · {udp_mb} MiB UDP 缓冲 · 均衡专服档")
    };
    (threads, udp_mb, badge)
}

pub fn collect_snapshot(cpu_brand: &str, prev_cpu: CpuTimes) -> (HardwareSnapshot, CpuTimes) {
    let curr = sample_cpu_times();
    let cpu_usage_pct = cpu_pct_between(prev_cpu, curr);
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8);
    let (ram_used_mb, ram_total_mb, ram_usage_pct) = read_memory_mb();
    let (recommended_threads, recommended_udp_buf_mb, tuning_badge) =
        recommended_server_tuning(cpu_cores, ram_total_mb);
    (
        HardwareSnapshot {
            cpu_brand: cpu_brand.to_string(),
            cpu_cores,
            cpu_usage_pct,
            ram_used_mb,
            ram_total_mb,
            ram_usage_pct,
            recommended_threads,
            recommended_udp_buf_mb,
            tuning_badge,
        },
        curr,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_profile_for_i7_9750h_16gb() {
        let (threads, udp_mb, badge) = recommended_server_tuning(12, 16200);
        assert_eq!(threads, 12);
        assert_eq!(udp_mb, 16);
        assert!(badge.contains("16 MiB"));
    }

    #[test]
    fn cpu_pct_handles_zero_and_normal_delta() {
        let a = CpuTimes { idle: 100, kernel: 150, user: 50 };
        let b = CpuTimes { idle: 150, kernel: 200, user: 100 };
        assert_eq!(cpu_pct_between(a, a), 0);
        assert_eq!(cpu_pct_between(a, b), 50);
    }
}
