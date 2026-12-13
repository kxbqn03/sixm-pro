//! 跨网卡 / 虚拟局域网（Wi-Fi / 网线 / EasyTier / Radmin）自动发现广播（UDP 30126）。
//! 灵感来自 menyoo-dx12 的 per-NIC MYCB 广播发现：服务端只通过临时端口对外发送广播，
//! 客户端监听 30126 端口，即使两者运行在同一台电脑上也绝不端口冲突。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const LAN_BEACON_PORT: u16 = 30126;
const MAGIC: &str = "SIXM_PRO_LAN_V1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LanBeaconPacket {
    pub magic: String,
    pub name: String,
    pub port: u16,
    pub players: usize,
    pub max_players: usize,
    pub locked: bool,
    pub police: bool,
    pub version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveredLanRoom {
    pub addr: String,
    pub name: String,
    pub port: u16,
    pub players: usize,
    pub max_players: usize,
    pub locked: bool,
    pub police: bool,
    pub version: String,
    #[serde(skip)]
    pub seen_at_unix: u64,
}

impl LanBeaconPacket {
    pub fn new(
        name: impl Into<String>,
        port: u16,
        players: usize,
        max_players: usize,
        locked: bool,
        police: bool,
        version: impl Into<String>,
    ) -> Self {
        Self {
            magic: MAGIC.to_owned(),
            name: name.into(),
            port,
            players,
            max_players,
            locked,
            police,
            version: version.into(),
        }
    }

    pub fn is_valid(&self) -> bool {
        self.magic == MAGIC && self.port > 0
    }
}

/// 通过 `0.0.0.0:0` 向全局广播地址 + 已知本地网段广播发送一条房间信标。
pub fn broadcast_once(packet: &LanBeaconPacket) -> Result<(), String> {
    let payload = serde_json::to_vec(packet).map_err(|e| e.to_string())?;
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    let _ = sock.send_to(&payload, SocketAddr::from(([255, 255, 255, 255], LAN_BEACON_PORT)));
    // 兼容部分虚拟网卡 / Wi-Fi 不转发全受限广播，补充发送到本机路由网段 x.y.z.255。
    if let Some(ip) = primary_lan_ipv4() {
        let oct = ip.octets();
        let _ = sock.send_to(
            &payload,
            SocketAddr::from(([oct[0], oct[1], oct[2], 255], LAN_BEACON_PORT)),
        );
    }
    Ok(())
}

/// 启动客户端局域网房间后台监听线程；若端口已被同机其他客户端占用则静默降级。
pub fn spawn_client_listener(rooms: Arc<Mutex<Vec<DiscoveredLanRoom>>>) {
    std::thread::spawn(move || {
        let Ok(sock) = UdpSocket::bind(("0.0.0.0", LAN_BEACON_PORT)) else {
            return;
        };
        let _ = sock.set_read_timeout(Some(Duration::from_millis(800)));
        let mut cache: HashMap<String, (DiscoveredLanRoom, Instant)> = HashMap::new();
        let mut buf = [0u8; 2048];
        loop {
            match sock.recv_from(&mut buf) {
                Ok((n, src)) => {
                    if let Ok(pkt) = serde_json::from_slice::<LanBeaconPacket>(&buf[..n]) {
                        if pkt.is_valid() {
                            let addr = format!("{}:{}", src.ip(), pkt.port);
                            let entry = DiscoveredLanRoom {
                                addr: addr.clone(),
                                name: pkt.name,
                                port: pkt.port,
                                players: pkt.players,
                                max_players: pkt.max_players,
                                locked: pkt.locked,
                                police: pkt.police,
                                version: pkt.version,
                                seen_at_unix: unix_now(),
                            };
                            cache.insert(addr, (entry, Instant::now()));
                        }
                    }
                }
                Err(ref e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            cache.retain(|_, (_, seen)| seen.elapsed() <= Duration::from_secs(12));
            let mut list: Vec<DiscoveredLanRoom> = cache.values().map(|(r, _)| r.clone()).collect();
            list.sort_by(|a, b| a.addr.cmp(&b.addr));
            if let Ok(mut guard) = rooms.lock() {
                *guard = list;
            }
        }
    });
}

/// 获取本机首选出站局域网 IPv4（不发包，仅靠 UDP connect 让内核选路由）。
pub fn primary_lan_ipv4() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("223.5.5.5:80").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if !v4.is_loopback() => Some(v4),
        _ => None,
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacon_roundtrip_validates_magic_and_port() {
        let pkt = LanBeaconPacket::new("SixM Pro", 9809, 2, 16, true, false, "v1.0.0");
        assert!(pkt.is_valid());
        let bytes = serde_json::to_vec(&pkt).unwrap();
        let decoded: LanBeaconPacket = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded, pkt);

        let bad = LanBeaconPacket::new("bad", 0, 0, 0, false, false, "v1.0.0");
        assert!(!bad.is_valid());
    }
}
