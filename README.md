# P2P Doc Sync

个人私有文档双通道同步与访问工具（Windows Tauri + Flutter/Rust Core + 10GB Archive Server）。

## 目录结构

```text
p2p/
├── Cargo.toml                 # Rust Workspace
├── .github/workflows/         # GitHub Actions (Windows / Linux / Android APK)
├── crates/
│   ├── shared-core/           # 共享 Rust Core (目录沙箱隔离 / iroh P2P / 局域网 IP 枚举 / 路由协议)
│   ├── mobile-core/           # 供 Flutter 调用的 Rust C-ABI/FFI 动态库 (libmobile_core.so)
│   └── server/                # 10GB 存档与信令服务 (Axum 流式上传/下载 + 鉴权 + 3 天 mtime 清理)
├── pc-client/                 # Windows 桌面端 (Tauri v2 + 托盘 + 防抖静默上传 + 10GB 存档管理 + 二维码)
└── mobile-app/                # 手机端 (Flutter + dart:ffi Rust Core + 扫码 + 预览 + open_filex)
```

## 已落实的核心规则

1. **严格目录隔离 (`crates/shared-core/src/sandbox.rs`)**：所有读写均强制经过 `SharedSandbox` 规范化校验，拦截 `..` 与符号链接越权；手机局域网上传统一落盘到固定子目录 `MobileUploads/`。
2. **10GB 配额与清理 (`crates/server/src/quota.rs` & `routes.rs`)**：流式上传增量校验配额，90% 预警、满 10GB 返回 `507` 阻断上传、重名文件原子覆盖、默认永久存档、可选按文件 `mtime` 清理 3 天前文档。
3. **P2P 优先路由 (`crates/shared-core/src/p2p.rs`)**：同局域网直连 -> 跨网电脑在线走 `iroh` QUIC P2P -> 电脑离线回落服务器下载。
4. **PC 桌面端与手机端双端齐备**：
   - Windows 端支持开机自启（`--silent` 最小化托盘）、防抖静默上传、真实局域网 IP 二维码生成、本地文件浏览、服务器 10GB 存档删除与清理策略开关。
   - Android 端通过 `dart:ffi` 调用 `libmobile_core.so`（复用 `shared-core`），支持扫码/粘贴配对、无网局域网互传、文档在线预览（图片/Markdown/文本）及调用本地应用打开 `.docx`/`.pdf`。


## 安全初始化（M1-02）

- 归档服务启动前必须设置 `ARCHIVE_AUTH_TOKEN`。请使用操作系统随机源生成至少 32 字节随机凭据（例如 Linux/macOS 执行 `openssl rand -hex 32`，Windows PowerShell 可用 .NET `RandomNumberGenerator.GetBytes(32)` 并转为十六进制）。不得提交、截图、记录或共享此密钥。格式校验不能证明人工输入的密码具有足够熵。
- `ARCHIVE_LISTEN_ADDR` 默认 `127.0.0.1:8080`；原生 HTTP 只允许回环 IP（含 `[::1]`），拒绝任何非回环监听地址。需要远程访问时，将 HTTPS 反向代理部署在同一主机，把请求转发给回环地址；使用可信证书，防火墙仅开放 HTTPS 入口，不映射原生 8080 端口。以下为 Caddy 示例（域名由部署者替换，配置需在实际环境验证）：

  ```caddyfile
  archive.example.com {
      reverse_proxy 127.0.0.1:8080
  }
  ```

- 客户端的远程存档地址必须为 `https://`，明文 HTTP 仅限本机回环 IP（自动化测试可通过 ADB reverse）。禁止自动重定向；部署者需直接填写最终 HTTPS 地址。
- 从旧版迁移：先在服务器生成新随机凭据并配置 HTTPS，再在 PC 设置中更换管理员凭据；手机必须使用电脑签发的独立设备凭据，重新扫码。旧默认/弱令牌不再有效，客户端不会默默回退到默认令牌。先备份现有配置，避免服务不可用；此变动不迁移或删除现有归档文件。
- 本阶段是初步凭据及传输入口加固。认证失败限速、路径与写入保护和真实跨网安全验收仍属于后续工作包；未实现前不要把归档服务视为面向任意公网客户端的正式产品。

### 可信设备 v2（M1-03 开发分支）

- 新 PC/手机客户端使用独立 v2 P2P 协议：先加载平台保护的稳定节点身份，再扫码一次性邀请，在电脑确认手机指纹及只读权限，手机领取单独的受保护凭据。电脑版可查看/拒绝/撤销授权；不会将归档 Token 写入配对二维码或传给 P2P 节点。
- v1 旧配对需重新扫码；取消本机配对不等同于撤销 PC 端授权，请在 PC 上撤销已丢失或不再使用的设备。已经下载到设备上的文件不会被远程删除。
- 当前 v2 仅允许列表与下载，文件回传需完成安全写入、路径与原子校验后再开放。归档服务独立授权已接入；安全加固分支尚未经过新 APK/Windows 产物完整验收。详见 [ADR-0001](ADR-0001-trusted-device-pairing.md)。

### 归档设备独立授权（M1-03 开发分支）

- `ARCHIVE_AUTH_TOKEN` 仅用于服务端管理员与受信任电脑端；不要用于手机客户端。电脑「归档设备权限」可签发独立设备令牌，默认只读，显式选择上传或删除权限，单次显示并可独立撤销。手机保存前验证 `GET /api/session`，拒绝管理员及无读取权限的凭据。旧手机版共享管理员令牌须更换并轮转。
- 管理接口：`GET /api/admin/devices`（权限列表，不返回令牌或摘要）、`POST /api/admin/devices`（`{"label":"我的手机","permissions":{"read":true,"upload":false,"delete":false}}`，返回一次性显示的随机令牌）、`DELETE /api/admin/devices/{id}`（撤销）。修改清理设置和 PC 心跳仍限管理员。设备上限 64。
- 授权记录只存令牌摘要，原子写入并在重启后恢复。默认为归档目录同级的 `<archive>.security`，可配置 `ARCHIVE_STATE_DIR`；禁止把授权目录放在归档目录中或其祖先目录。部署时保留私有目录权限，备份并保护授权状态；不要向外公开。令牌是独立 bearer 凭据，不等同于 P2P 公钥身份；泄露时撤销并重新签发。
- 当前服务端撤销阻止后续请求，已下载文件不会远程删除；正在进行的 HTTP 请求不保证被立即中止。真实 Android/Windows 新产物仍待验收。

### 抗滥用与资源保护（M1-04 开发分支）

- 归档认证失败按实际 TCP 来源统计，60 秒内第 8 次失败进入短时退避并返回 HTTP 429（全局失败阈值 128）；伪造 `X-Forwarded-For` 不重置预算。有效凭据仍可认证。反向代理场景中应用只看到代理地址，公网边缘需另外配置真实来源限速、连接/请求头与慢请求保护。不是 DDoS 防护替代品。
- 已认证 HTTP 处理并发 32，活动下载流 16；应用层拒绝超过 16 KiB 请求头或 64 个字段，JSON 解析上限 64 KiB；公开健康检查只返回 `{"status":"ok"}`，不再扫描文件或暴露空间。配额需认证访问。
- P2P 使用真实握手 NodeId 统计失败，8 次失败限速，未批准的配对请求受短时全局预算约束；本地管理员重新生成邀请可开启新窗口，已匹配申请的领取及合法文件凭据不被错误请求全局锁死。全局最多 64 连接、128 流，同身份 4 连接、每连接 8 流，空闲连接 60 秒关闭。
- 失败计数仅以低频聚合事件写日志，不记录凭据。尚需加固上传停顿、并发配额及文件系统竞态后再对外部署。

后续推进请以 [ROADMAP.md](ROADMAP.md) 为准。
