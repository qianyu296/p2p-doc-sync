# 自建中继 · 部署与验收（iroh 1.7.0）

> 适用我们的香港或国内自有 Linux 服务器；只处理应用自身加密的 P2P 流量，不是 VPN，也不保存归档文件。尚未在实际生产服务器部署；以下配置与隔离实验分开验证。不要开放 iroh 官方公共中继作为兜底。

## 1. 服务器与网络

- 选择靠近用户的公网服务器（香港/国内均可，实际延迟和可达性优先），配置自己管理的域名，例如 `relay.example.com`（仅占位，必须更换）；部署前向云服务商确认所选区域的域名、端口和机房要求。
- 本模板使用 iroh 原生 HTTPS/ACME：TCP 80（HTTP 辅助/证书）、TCP 443（HTTPS relay）、UDP 7842（QUIC 地址发现 QAD）；管理 SSH 仅对自己的来源开放；不要暴露 9090 metrics 或归档裸 HTTP 8080。
- 先确认公网 IP 与实际监听，并检查域名 A 记录（IPv6 有明确配置后才发布 AAAA）。如果同机已有 Caddy/Nginx 占用 443，不能让两个程序争抢端口，优先单独 IP/服务器；共用服务器需要专门设计可信证书、转发和 UDP 地址发现规则，不要仅把 WebSocket 反代当成完整中继。
- 4c/4GB 个人使用通常由线路/带宽而非 CPU 决定；10 Mbps 理论约 1.25 MB/s，实际中继吞吐需测量，直连成功后不经过中继。模板先按每端 512 KiB/s 入站限速保守试运行，按实际带宽调整；不保证 10 Mbps 等于每台设备都可独占。

## 2. 获取可核验版本

从 [iroh v1.7.0 官方发布](https://github.com/n0-computer/iroh/releases/tag/v1.7.0) 选择与服务器 CPU/系统匹配的 `iroh-relay` Linux 二进制压缩包。核对发布页 SHA-256 后安装为 `/usr/local/bin/iroh-relay`，不要安装不明镜像或以 root 长期运行。本项目客户端固定使用 1.7.0；未来升级双方同步并重新跑协议验收。

## 3. 配置与准入

1. 下载安装新版电脑/手机应用，先保持中继关闭，在同一局域网扫码配对、电脑确认为只读设备。
2. 从 Windows「自建中继」卡片/可信设备列表和 Android「自建中继」卡片复制设备**公钥 ID**（64 位小写十六进制）。这不是私钥、不是访问 Token。
3. 复制 [relay.example.toml](relay.example.toml) 为 `/etc/p2p-doc-sync/relay.toml`，替换 `relay_urls`、TLS hostname、ACME 联系邮箱并填入两台设备 ID，例如 `access.allowlist = ["PC 公钥 ID", "手机公钥 ID"]`（替换为实际值，不能填示例）。保留 TLS 和 `min_protocol_version = "iroh-relay-v3"`。
4. 将 [relay_config_check.py](relay_config_check.py) 安装为 `/usr/local/lib/p2p-doc-sync/relay_config_check.py`。Python 3.11+：
   ```sh
   python3 /usr/local/lib/p2p-doc-sync/relay_config_check.py /etc/p2p-doc-sync/relay.toml
   ```
   占位地址、空白名单、无 TLS 或开放公共准入都会拒绝。禁止启动 `--dev` 或无配置文件服务。该脚本是项目预检，iroh 仍会解析完整配置。
5. 归档服务仍应独立采用 HTTPS、管理员令牌和设备独立授权。中继本身不接收归档 Token；白名单只控制中继流量准入，不等同于文件访问权限。电脑撤销手机时立刻拒绝文件访问，同时管理员应从中继白名单移除已丢失设备并重启中继；自动同步白名单与热更新属于后续增强。

## 4. systemd 服务范例

在有部署权限的目标机器安装文件，并用管理员批准的端口规则；此文档不会自动变更真实服务器。保存为 `/etc/systemd/system/p2p-doc-sync-relay.service`：

```ini
[Unit]
Description=P2P Doc Sync private encrypted relay
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
DynamicUser=yes
StateDirectory=p2p-doc-sync-relay
WorkingDirectory=/var/lib/p2p-doc-sync-relay
ExecStartPre=/usr/bin/python3 /usr/local/lib/p2p-doc-sync/relay_config_check.py /etc/p2p-doc-sync/relay.toml
ExecStart=/usr/local/bin/iroh-relay --config-path /etc/p2p-doc-sync/relay.toml
Restart=on-failure
RestartSec=5
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
Environment=RUST_LOG=info

[Install]
WantedBy=multi-user.target
```

服务配置文件需允许服务账户读取、仅管理员修改；白名单只包含公钥。ACME 缓存与证书由服务专用状态目录管理，不对其他账号共享。首次手动检查服务：
```sh
sudo systemctl daemon-reload
sudo systemctl enable --now p2p-doc-sync-relay
sudo systemctl status p2p-doc-sync-relay --no-pager
sudo journalctl -u p2p-doc-sync-relay -n 80 --no-pager
```

若证书或端口绑定失败，停服务修复原因；不可关闭 TLS 校验或放宽为 everyone。若服务无法启动，客户端仍可选择仅 LAN 或已存档文件。

## 5. 客户端与验收

- PC 与手机设置输入同一个真实 HTTPS relay 根 URL，彻底退出并重新打开应用。PC 状态应显示自建中继已连接。手机在外网使用归档服务获取电脑当前的受保护地址信令。不同 URL 或未配置的中继不接受。
- 先 LAN 直连，随后电脑固定宽带、手机使用蜂窝网络，逐项测试查看 PC 原始文件、下载、撤销、丢失中继、归档回退。严格 NAT 可通过自建 relay 传输；不能从连接成功推断一定直连。记录真实选用路径、首次连接耗时和字节 SHA-256，验证电脑休眠/关机后未存档文件不可用。
- 测试只有允许的公钥能接入 relay；即便能接入也不能绕过电脑本地授权；其他未知端点拒绝。监控实际服务器流量与连接占用。暂不承诺生产 SLA。
- 现阶段先完成隔离 HTTPS relay 强制中继测试；生产 DNS、证书、跨 NAT、网络切换与地域链路必须使用自己的服务器和真实终端另做验收。

上游依据：[自建中继](https://docs.iroh.computer/add-a-relay)、[1.7.0 发布](https://github.com/n0-computer/iroh/releases/tag/v1.7.0)、[iroh-relay 1.7.0 配置源代码](https://github.com/n0-computer/iroh/blob/v1.7.0/iroh-relay/src/main.rs)。
