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
