# SixM Pro · GTA 6 独立联机与笔记本专服平台

> 彻底剥离单机启动器束缚，聚焦高质量多人联机：**独立端 + 专服端** 双应用架构，内置深度二开联机内核（`p11.155-pro`），单机/联机存档彻底分离，专为 **i7-9750H (6核12线程) + GTX 1050 + 16GB 笔记本无头中转开服** 与 **2~3 人高稳定性联机** 打造。

## 核心亮点

### 1. 联机内核深度二开（`sixm.dll` & `sixm-server.exe`）
- **彻底修复无法开车 / 换驾锁死**：坐进共享载具驾驶位自动解除 `disableAutoStart` 熄火锁、手刹、门锁与冻结/静态锁存；补齐车主上传的 `ENGINE / IN_VEHICLE / DRIVER` 状态位与车门开闭位；服务端对已入座的新驾驶员绕过 `TAKE_HOLD` 立即交接所有权，`TAKE_WITHIN` 放宽至 `18m`。
- **自由模式刷出载具同步**：放开 `IS_ENTITY_A_MISSION_ENTITY` 在自由模式下的注册限制，玩家通过修改器 / F3 / 存档刷出的座驾也能直接进入共享对象池同步给所有好友。
- **彻底解决 >2km 传送及回档崩溃**：超过 `900m` 自动拆分为 `<=750m` 高空分段航点，逐段请求地形碰撞并用 `HAS_COLLISION_LOADED_AROUND_ENTITY` 校验碰撞加载完成再解冻着陆，`SETTLE` 延长至 `8s`。
- **2~3 人全场景扩大同步 & 全服警察同步**：同步视野扩至 `700m`、车辆池提至 `64` / 行人池 `128` / 车流份额 `60`；服务端支持热开关 `police on|off` 并通过 `sixm:police` 实时同步全房与新加入玩家。
- **高延迟与穿透容错（借鉴 [`joeplenty/menyoo-dx12`](https://github.com/joeplenty/menyoo-dx12)）**：QUIC 空闲断开阈值放宽至 `45s`、数据报收发缓冲提至 `4 MiB`、服务端 UDP Socket 缓冲调至 `16 MiB`（`SIXM_UDP_BUF_MB=16`）、Tokio 多线程按需扩展至 `12` 线程。

### 2. SixM Pro 客户端 (`SixM-Pro-Client.exe`)
- **单机 / 联机存档彻底独立**：联机默认写入 `Larp\data-online\`，单机 `Larp\data\` 只读受保护，6.4GB `cache\` 管线共享**绝不重编**；启动联机前自动隔离 `story.txt` 防止剧情进度不一致；支持一键同步单机画质、一键重置联机存档。
- **局域网 / EasyTier 自动发现**：自动监听 UDP `30126` 广播房间并扫描本机服务端，免手敲 IP；支持 `connect` / `sixm://` / 密码一键直连。
- **Liquid Glass 深色毛玻璃 UI**：无边框可拖动/八方向缩放窗口，纯矢量 SVG 图标，自动更新对接本仓库 Release。

### 3. SixM Pro 独立专服控制台 (`SixM-Pro-Server.exe`)
- **专为 i7-9750H + 16GB 笔记本调优**：零 GTA6 游戏文件、零 GPU 占用；纯 Win32 API 实时监测 12 线程 CPU 与 16GB 内存负载，高优先级进程调度 + 崩服自动重启守护。
- **全功能在线热控**：实时管理在线玩家（踢出/封禁/解封）、热改人数上限与密码（无需重启）、同步时间/天气/车流/全服警察通缉、发送全服公告、旁挂托管 `frpc.exe`、一键导出「笔记本绿色开服包 (.zip)」。

## 目录结构
```text
SixM-Pro/
  crates/sixm-pro-core/     # 房间协议解析、UDP 30126 发现信标、Win32 硬件监测、防火墙、GitHub 更新器
  apps/sixm-pro-client/     # SixM-Pro-Client.exe（独立注入、存档隔离、联机大厅）
  apps/sixm-pro-server/     # SixM-Pro-Server.exe（i7-9750H 专服控制台、开服包导出）
  docs/ARCHITECTURE.md      # 架构与端口约定
```

## 快速构建
```powershell
cargo test --workspace
cargo build --release
```
