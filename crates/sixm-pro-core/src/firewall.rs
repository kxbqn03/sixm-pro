//! 一键 Windows 防火墙 UDP 端口放行（借鉴 menyoo-dx12 Install-Menyoo 防火墙自动化）。

use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 为指定名称的入站规则放行一组 UDP 端口。
/// 若当前非管理员权限导致失败，返回清晰提示，绝不崩溃或假成功。
pub fn allow_udp_ports(rule_name: &str, ports: &[u16]) -> Result<String, String> {
    allow_ports_proto(rule_name, "UDP", ports)
}

/// 为指定名称的入站规则放行一组 TCP 端口（例如房间基准存档 / 云存档通道 30122）。
pub fn allow_tcp_ports(rule_name: &str, ports: &[u16]) -> Result<String, String> {
    allow_ports_proto(rule_name, "TCP", ports)
}

fn allow_ports_proto(rule_name: &str, proto: &str, ports: &[u16]) -> Result<String, String> {
    if ports.is_empty() {
        return Err("端口列表不能为空".into());
    }
    let port_spec: Vec<String> = ports.iter().map(|p| p.to_string()).collect();
    let joined = port_spec.join(",");

    let _ = Command::new("netsh")
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={rule_name}")])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let out = Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={rule_name}"),
            "dir=in",
            "action=allow",
            &format!("protocol={proto}"),
            &format!("localport={joined}"),
            "profile=any",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("调用 netsh 失败：{e}"))?;

    if out.status.success() {
        Ok(format!("已放行 Windows 防火墙入站 {proto} {joined}（规则：{rule_name}）"))
    } else {
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        Err(format!("需要以管理员身份运行才能写入防火墙规则（{detail}）"))
    }
}
