# P2P Doc Sync

## 服务端 Docker Compose 部署（推荐容器方式）

与下文源码/systemd 方式二选一，客户端仍不需要下载服务器安装包。Docker 方式在首次构建镜像时编译源码，宿主机不必安装 Rust；之后使用已有镜像启动/重启，不会重复编译。升级源码时才需要重新构建。当前未发布官方镜像仓库，不能直接 `docker pull` 本项目镜像。

### 首次启动

适用于常规 rootful Linux Docker Engine + Compose V2（宿主网络），以及已安装 Python 3、Nginx 的服务器。先检查 8080 是否已被原生归档服务占用；已有归档数据请先看下方迁移说明，不要新建一套凭据后误以为旧数据被迁移。

从当前包含 Docker 配置的源码 checkout 根目录执行：

```sh
sudo python3 docker-archive-init.py
sudo docker compose config --quiet
sudo docker compose up -d --build --wait --wait-timeout 120
sudo docker compose ps
```

初始化脚本只允许对全新目录执行，生成随机管理员凭据，不打印、不覆盖已存在的配置。管理员凭据通过本机受保护方式读取 `/etc/p2p-doc-sync/docker-archive.env`，只给 Windows 管理员端；手机仍使用独立设备凭据。切勿把原始配置、`docker inspect` 的环境变量或未脱敏的 `docker compose config` 输出发给其他人。

| 项目 | 默认值 |
| --- | --- |
| 工作数据（文件） | `/var/lib/p2p-doc-sync-docker/archive` |
| 私有状态（设备授权、历史、断点等） | `/var/lib/p2p-doc-sync-docker/private-state` |
| 令牌配置 | `/etc/p2p-doc-sync/docker-archive.env`（root 0600） |
| 归档 HTTP | `127.0.0.1:8080`（只允许本机） |
| 外网入口 | 宿主 Nginx HTTPS 443 或可信 IP HTTPS 端口 |

容器以 UID/GID 10001 运行、只读根文件系统、没有额外权限，数据和私有状态用独立持久挂载。默认不自动清理；不要把它们放到 Git 目录中。默认需 rootful Docker（无 user namespace remap）；rootless/其他平台不在本方案支持范围。

### 日常操作（不重新编译）

```sh
sudo docker compose up -d --no-build --pull never
sudo docker compose restart archive
sudo docker compose logs --tail=50 archive
sudo docker compose stop archive
```

不必每次执行所有命令，按需使用启动、重启、查看日志或停止。请先暂停客户端写入再停止/重启。开机自动恢复由 `restart: unless-stopped` 负责（前提是 Docker 服务启用）。`docker compose down` 可删除容器而保留两份宿主机数据；不要自行删除目录、凭据或执行清理卷命令。

### Nginx 与客户端

容器使用 Linux 宿主网络，服务仍严格绑定回环（不映射公网 8080）。沿用下文第 4 节 Nginx HTTPS 配置，代理目标保持 `127.0.0.1:8080`。有域名使用可信域名证书，无域名使用可信且包含 IP SAN 的证书。仅开放 Nginx HTTPS 入口；不允许跳过客户端 TLS 验证。可通过以下命令验证本机健康和未授权拒绝：

```sh
python3 deploy/archive/preflight.py --probe http://127.0.0.1:8080
```

然后按下文第 5 节配置 Windows 与手机、验证归档。不要把明文 API 直接暴露到公网。

### 更新、备份、迁移与回滚

1. 升级前在已有 checkout 中记录已运行镜像 ID，保留旧镜像标签（例如 `sudo docker image tag p2p-doc-sync-archive:local p2p-doc-sync-archive:rollback`，若已有该标签，先选择一个新的非冲突名称）。在新 checkout 中拉取明确的版本，核对提交后执行 `sudo docker compose build archive`；构建前不得把管理员凭据导出成构建参数。
2. 暂停客户端写入，停止旧容器。按[运维手册](OPERATIONS_RUNBOOK.md)取得一致备份：管理员配置、两个数据目录缺一不可。确认备份可恢复后，在新 checkout 中运行 `sudo docker compose up -d --no-build --pull never --wait --wait-timeout 120`。默认 Compose 项目名固定，不能同时运行两个服务指向同一数据目录。
3. 验收失败时先停止新服务、保留现场和新数据。只有确定数据格式兼容，或恢复了升级前的一致备份，才可使用旧 checkout 和旧镜像，例如 `sudo env ARCHIVE_IMAGE=p2p-doc-sync-archive:rollback docker compose up -d --no-build --pull never`。不得让旧版直接读取可能升级后的状态。
4. 从之前 systemd 方式迁移时，停止旧归档服务，并禁止其自启；备份旧文件目录、私有状态与管理员配置。不要执行首次初始化再把手机记录忽略掉。将两个数据目录及原随机令牌安全迁移到上述 Docker 路径（数据两子目录 UID/GID 10001、0700；配置 root 0600，保持原配置的清理策略与配额），核对完整性与实际权限后才启动。不可同时运行两种方式。迁移遇到未知旧格式或路径时先在隔离目录测试。

Docker 方式与原生服务共用同一业务代码、同一 HTTPS 和身份验证规则；真实公网部署仍需自行验证。原生部署继续按以下步骤操作。

## 服务端快速开始（Linux 源码部署）

归档服务端不需要下载 EXE、APK 或服务器安装包，也不需要安装 Windows/Android 的构建工具。首次拉取源码，在 Linux 上编译 `archive-server`，之后由 systemd 常驻运行；客户端安装包仅用于 Windows/Android。局域网扫码配对无需归档服务。

### 1. 准备环境并构建

以下以 Debian/Ubuntu、全新服务器为例。先安装 Git、Python 3、Nginx、构建工具和稳定版 Rust/Cargo（Rust 官方工具链）；不要用 root 运行 Cargo。其他发行版请使用对应包管理器。

```sh
sudo apt update
sudo apt install -y git python3 nginx build-essential pkg-config libssl-dev ca-certificates
cargo --version
```

正式版请将 `REF` 改成与客户端对应的发布 tag。当前测试包对应的源码提交如下（尚未正式发版，不要拉取旧 main 当作本次测试服务端）。

```sh
REF=55b376a51afe4b64b4c4e31d4336a19b966d49d3
sudo install -d -m 0755 /opt/p2p-doc-sync/releases
sudo install -d -m 0755 -o "$(id -un)" "/opt/p2p-doc-sync/releases/$REF"
git clone --no-checkout https://github.com/qianyu296/p2p-doc-sync.git "/opt/p2p-doc-sync/releases/$REF"
cd "/opt/p2p-doc-sync/releases/$REF"
git checkout --detach "$REF"
git rev-parse HEAD
CARGO_BUILD_JOBS=1 sh deploy/archive/build-source.sh
```

构建使用锁定依赖，首次下载依赖并生成服务器本地程序，后续启动不再编译或下载。若目录或已有服务已存在，不覆盖；按完整指南的升级流程处理。

### 2. 首次配置数据目录与管理员凭据

下列步骤仅用于全新部署，已有数据或配置应保留并备份。随机管理员凭据只写入受保护配置，禁止提交到 Git、发给手机或粘贴到聊天。

```sh
getent passwd p2p-archive >/dev/null || sudo useradd --system --no-create-home --shell /usr/sbin/nologin p2p-archive
sudo install -d -m 0755 /var/lib/p2p-doc-sync
sudo install -d -m 0700 -o p2p-archive -g p2p-archive /var/lib/p2p-doc-sync/archive /var/lib/p2p-doc-sync/private-state
sudo install -d -m 0700 /etc/p2p-doc-sync
sudo python3 - <<'PYCONFIG'
import os, secrets
from pathlib import Path
p = Path("/etc/p2p-doc-sync/archive.env")
config = Path("deploy/archive/archive.env.example").read_text(encoding="utf-8")
assert config.count("ARCHIVE_AUTH_TOKEN=\n") == 1
config = config.replace("ARCHIVE_AUTH_TOKEN=\n", "ARCHIVE_AUTH_TOKEN=" + secrets.token_hex(32) + "\n")
os.umask(0o077)
with os.fdopen(os.open(p, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w", encoding="utf-8") as f:
    f.write(config)
PYCONFIG
```

默认归档目录 `/var/lib/p2p-doc-sync/archive`，私有状态 `/var/lib/p2p-doc-sync/private-state`，归档与历史各 10 GiB，另需上传暂存和备份空间。默认不自动清理。配置已存在时脚本拒绝覆盖；如需调整请使用 `sudoedit /etc/p2p-doc-sync/archive.env`。

### 3. 启动、检查和管理服务

以下同样只适用于首次安装，现有 `current` 链接或服务单元不可直接覆盖。

```sh
sudo ln -sT "/opt/p2p-doc-sync/releases/$REF" /opt/p2p-doc-sync/current
sudo install -m 0644 deploy/archive/p2p-doc-sync-archive.service /etc/systemd/system/p2p-doc-sync-archive.service
sudo systemd-analyze verify /etc/systemd/system/p2p-doc-sync-archive.service
sudo systemctl daemon-reload
sudo systemctl enable --now p2p-doc-sync-archive
sudo systemctl status p2p-doc-sync-archive --no-pager
python3 deploy/archive/preflight.py --probe http://127.0.0.1:8080
```

日常管理：`sudo systemctl restart p2p-doc-sync-archive`（先暂停同步、避免中断传输）；`sudo journalctl -u p2p-doc-sync-archive -n 50 --no-pager` 查看日志。不要对外分享日志中的文件路径或凭据。

### 4. 配置外部连接（Nginx HTTPS）

| 场景 | 客户端填写 | 反代目标 |
| --- | --- | --- |
| 有域名 | `https://archive.example.com`（替换自己的域名） | `127.0.0.1:8080` |
| 无域名，有可信 IP 证书 | `https://实际公网IP:8443` | `127.0.0.1:8080` |
| 本机预检 | `http://127.0.0.1:8080`（仅服务器本机） | 无 |

本项目提供 Nginx 配置模板：[archive.conf.example](deploy/archive/nginx/archive.conf.example) 和 [archive-proxy-common.conf](deploy/archive/nginx/archive-proxy-common.conf)。首次配置前确认没有同名配置文件、端口冲突或已有反代；已有配置请先备份并手动合并。

```sh
sudo install -d -m 0755 /etc/nginx/p2p-doc-sync
sudo install -m 0644 deploy/archive/nginx/archive-proxy-common.conf /etc/nginx/p2p-doc-sync/archive-proxy-common.conf
sudo install -m 0644 deploy/archive/nginx/archive.conf.example /etc/nginx/conf.d/p2p-archive.conf
sudoedit /etc/nginx/conf.d/p2p-archive.conf
sudo nginx -t
sudo systemctl reload nginx
```

将模板中的域名、证书和私钥路径替换为真实值；无域名时同时将监听改为 8443，证书必须包含真实 IP SAN 并受 Windows/Android 系统信任。防火墙只开放选定的 HTTPS 端口；原生 HTTP 8080 只能绑定回环地址，不能直接公网暴露。TLS 未配置完成前仅在服务器本机预检，不能使用跳过证书验证的方式替代。

从测试设备核对 `https://你的域名` 或可信 IP HTTPS 入口可达，并运行 `python3 deploy/archive/preflight.py --probe https://你的域名`（替换实际地址），验证健康接口和未授权请求拒绝。

### 5. 连接电脑和手机，验证归档

1. Windows：设置 → 高级连接设置 → 存档服务，填实际 HTTPS URL 与本机安全读取的管理员凭据，保存服务器配置并刷新状态。
2. 选择仅含合成测试文件的共享目录，检查并同步；在「文件 → 服务器存档」刷新列表，测试文件夹、下载及修改后的历史版本。
3. Windows：设备 → 存档设备授权，签发独立手机凭据（默认只读），用手机扫码导入归档配置；需要上传或历史权限时单独明确授权。
4. 关闭电脑，手机切换网络，确认已经归档的文件仍可读取、保存及分享；未归档文件不应假装可用。

已有部署的升级、备份和回滚，或服务器证书、权限、私网入口的详细说明，请参阅 [完整源码部署指南](SERVER_SOURCE_DEPLOYMENT.md) 和 [运维手册](OPERATIONS_RUNBOOK.md)。不要在运行中的源码目录直接 `git pull` 覆盖程序，升级应重新构建独立 checkout 并备份数据与私有状态。实际公网部署和实体设备验收仍需在自己的环境完成。


安装与应用内更新见 [PRODUCT_RELEASE.md](PRODUCT_RELEASE.md)，服务端源码部署见 [SERVER_SOURCE_DEPLOYMENT.md](SERVER_SOURCE_DEPLOYMENT.md)。

服务端无需下载二进制发布包：请从对应 Git tag 按 [归档服务源码部署指南](SERVER_SOURCE_DEPLOYMENT.md) 构建运行，支持 Nginx 域名 HTTPS 或可信 IP 证书 HTTPS 端口。局域网扫码不依赖服务器。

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
3. **P2P 优先路由 (`crates/shared-core/src/p2p.rs`)**：优先尝试新鲜可信地址与自建中继（iroh 自动选择有效直连/中继）→ 2 秒旧二维码局域网探测 → 归档服务器回退；无信令时直接尝试局域网。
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

### 可信设备配对 v2 / 传输 v3（开发分支）

- 新 PC/手机客户端使用独立可信 P2P 协议：先加载平台保护的稳定节点身份，再扫码一次性邀请，在电脑确认手机指纹及只读权限，手机领取单独的受保护凭据。电脑版可查看/拒绝/撤销授权；不会将归档 Token 写入配对二维码或传给 P2P 节点。
- v1 旧配对需重新扫码；取消本机配对不等同于撤销 PC 端授权，请在 PC 上撤销已丢失或不再使用的设备。已经下载到设备上的文件不会被远程删除。
- 当前 v2 仅允许列表与下载，文件回传需完成安全写入、路径与原子校验后再开放。归档服务独立授权已接入；安全加固分支尚未经过新 APK/Windows 产物完整验收。详见 [ADR-0001](ADR-0001-trusted-device-pairing.md)。

### 归档设备独立授权（M1-03 开发分支）

- `ARCHIVE_AUTH_TOKEN` 仅用于服务端管理员与受信任电脑端；不要用于手机客户端。电脑管理员凭据使用当前 Windows 用户 DPAPI 加密后原子保存，且绑定服务器 URL。旧配置首次启动自动迁移；加密失败、损坏或 URL 不符均不回退明文。配置界面不自动回显管理员令牌，新 URL 需重新输入并验证管理员会话；手机设置编辑时也会清除旧凭据，只有显式保存后才连接新地址。电脑「归档设备权限」可签发独立设备令牌，默认只读，显式选择上传或删除权限，单次显示并可独立撤销。手机保存前验证 `GET /api/session`，拒绝管理员及无读取权限的凭据。旧手机版共享管理员令牌须更换并轮转。历史明文配置可能仍存在于外部备份中，升级无法擦除历史副本。请先升级归档服务再升级客户端。
- 管理接口：`GET /api/admin/devices`（权限列表，不返回令牌或摘要）、`POST /api/admin/devices`（`{"label":"我的手机","permissions":{"read":true,"upload":false,"delete":false}}`，返回一次性显示的随机令牌）、`DELETE /api/admin/devices/{id}`（撤销）。修改清理设置和 PC 心跳仍限管理员。设备上限 64。
- 授权记录只存令牌摘要，原子写入并在重启后恢复。默认为归档目录同级的 `<archive>.security`，可配置 `ARCHIVE_STATE_DIR`；禁止把授权目录放在归档目录中或其祖先目录。部署时保留私有目录权限，备份并保护授权状态；不要向外公开。令牌是独立 bearer 凭据，不等同于 P2P 公钥身份；泄露时撤销并重新签发。
- 当前服务端撤销阻止后续请求，已下载文件不会远程删除；正在进行的上传与下载在分块处理时复核授权（已发送字节无法召回）。真实 Android/Windows 新产物仍待验收。

### 抗滥用与资源保护（M1-04 开发分支）

- 归档认证失败按实际 TCP 来源统计，60 秒内第 8 次失败进入短时退避并返回 HTTP 429（全局失败阈值 128）；伪造 `X-Forwarded-For` 不重置预算。有效凭据仍可认证。反向代理场景中应用只看到代理地址，公网边缘需另外配置真实来源限速、连接/请求头与慢请求保护。不是 DDoS 防护替代品。
- 已认证 HTTP 处理并发 32，活动下载流 16；应用层拒绝超过 16 KiB 请求头或 64 个字段，JSON 解析上限 64 KiB；公开健康检查只返回 `{"status":"ok"}`，不再扫描文件或暴露空间。配额需认证访问。
- P2P 使用真实握手 NodeId 统计失败，8 次失败限速，未批准的配对请求受短时全局预算约束；本地管理员重新生成邀请可开启新窗口，已匹配申请的领取及合法文件凭据不被错误请求全局锁死。全局最多 64 连接、128 流，同身份 4 连接、每连接 8 流，空闲连接 60 秒关闭。
- 失败计数仅以低频聚合事件写日志，不记录凭据。文件路径与写入保护见下节；公网边缘与真实跨网仍待验收。

### 文件边界与原子上传（M1-04 开发分支）

- 文件名统一采用斜线分隔的相对路径，拒绝空路径、点目录、路径前缀、Windows ADS、设备名、尾部点/空格、链接和内部临时文件名。遍历有上限，Unix 文件打开使用目录句柄与 NOFOLLOW；Windows 打开时校验 reparse 属性、最终句柄路径及链接数。归档根应由服务账户独占管理，其他本地进程不得修改目录树；访问控制不声称能防御具有同一 OS 用户文件写权限的本地攻击者。
- 同路径归档上传、删除和清理互斥；不同路径最多八个上传并发，上传前预留逻辑配额，冲突返回 503，客户端按退避重试。上传使用独占随机临时文件，不允许通过 API 访问在途文件；中断、撤销、超额、超时自动清理，原文件不被部分覆盖。完成后刷盘并在同目录原子替换，逻辑配额 10 GiB（旧版加临时新版可能暂时占用额外物理空间）。服务崩溃遗留临时文件在独占实例启动时回收，客户端与服务端均校验完整 SHA-256。
- Windows 自动同步、P2P 列表与读取复用安全沙箱；P2P v2 上传仍不开放。上传停止 30 秒或总时长超 4 小时失败。仅正常完成的内容可见。

### 异地传输底座（M2，进行中）

- 已将过时的 iroh 0.34 升级至 1.7.0（2026-12-10 上游稳定版），删除未使用的旧共享令牌 v1 传输实现。升级不改变 Ed25519 32 字节身份种子、已授权公钥和摘要的持久格式；旧网络版本不保证兼容，电脑与安卓须同步升级。
- 本项目只使用自建中继：默认关闭中继和全球公共地址发布；明确配置私有 HTTPS 中继地址才启用 `RelayMode::Custom`，拒绝内置公共和测试中继、拒绝远端未在本机配置的中继 URL。Windows/Android 高级设置均支持保存自建中继 URL，重启应用后启用；留空即关闭中继。电脑每 20 秒向私有存档服务发送当前 iroh v1 地址与已连接自有中继信息，手机客户端只读取和连接已配对公钥的地址。旧心跳仅显示状态，不作为跨网目标；在线租约按单调时钟 45 秒计算，离线即隐藏旧地址提示。Android 恢复前台时提醒 iroh 网络变更并主动刷新私有信令；电脑文件列表与下载可尝试当前地址及 LAN 地址。无存档服务器时局域网配对和读取独立工作。隔离 HTTPS 自建中继实验已验证强制中继、端点白名单、精确文件传输、实际停服/重启恢复和撤销，无公共中继。独立实验验证电脑重启并更换 UDP 端口后，公钥和已授权凭据不变，新的地址可重新连接。客户端通过 iroh 实际选用路径进行采样，区分直接 P2P、自建中继、两类路径均观测到以及存档回退，记录连接与传输耗时、文件字节数和最近 RTT；路径采样不是针对每字节的归因，不以候选地址推断直连成功。实际生产服务器尚未部署，真实跨 NAT/蜂窝验收仍待完成。部署配置、预检和 systemd 示例见 [SELF_HOSTED_RELAY.md](SELF_HOSTED_RELAY.md)。隔离环境 20 次连接（直接 10 次、自建 relay 10 次；每次 1 MiB、SHA-256）与真实网络待测清单见 [M2_NETWORK_MATRIX.md](M2_NETWORK_MATRIX.md)。
- 上游依据：[1.0 发布与旧公共中继支持结束安排](https://www.iroh.computer/blog/v1)、[1.7.0 发布](https://github.com/n0-computer/iroh/releases/tag/v1.7.0)、[自建中继文档](https://docs.iroh.computer/add-a-relay)。

### 端到端数据完整性（M3，独立工作进行中）

- P2P 传输协议升级到 `p2p-doc-sync/3`，保留配对 schema v2、公钥身份和授权记录；拒绝旧的无摘要传输 ALPN，无自动降级。发送端边传边计算 SHA-256 并返回完成帧；接收端独立计算实际字节摘要、验证完成帧与流结束，任何缺失、同长度损坏、截断、多余字节或源文件在传输中变化都让下载失败，已有文件不会被覆盖。每个流持续复核设备授权，撤销后不签发完成确认。
- 旧 PC/Android 程序须同步升级。文件内容、存档及稳定公钥不需迁移；HTTP 归档上传/下载亦使用强制 SHA-256 校验（见下），持久任务队列已接入 Windows；版本冲突、断点续传仍属于 M3 后续。

- 归档上传 `POST /api/files/upload` 必须携带 64 位小写十六进制 `X-P2P-SHA256`。Windows 使用同一已验证文件句柄逐块计算摘要并回到开头发送；服务器收到时独立计算摘要，不符合时返 422、缺少摘要返 400，旧文件和配额保持不变。
- 归档客户端使用独立 `GET /api/files/download-verified/{path}`，响应头 `X-P2P-Integrity: sha256-trailer-v1` 和 `X-P2P-File-Size: N`，响应体为 N 字节文件 + 32 字节原始 SHA-256 摘要；两端流式计算，接收方不把摘要写进文件。损坏、缺失、截断、多余字节、权限撤销均失败，原文件保留；零字节正常。旧原始下载接口仍供旧工具使用，新客户端不回退到无摘要接口。升级必须先更新归档服务、电脑/安卓一起升级；旧 PC 上传没有摘要会明确被拒绝。
- 设计原因、回滚与测试见 [ADR-0002](ADR-0002-content-integrity.md)。

### 持久同步任务（M3 开发分支）

- Windows 后台同步任务不再只存在内存中：每个「共享目录 + 归档服务器 URL」使用独立的 AppData 持久任务文件，原子持久化任务指纹、待重试状态、下次执行时间、已确认上传 SHA-256（无凭据）；作用域文件由系统文件锁保护，防止多个进程同时覆盖任务状态。上传中的任务保持 pending，直到服务端确认且源文件没有变化后才标记完成。退出或崩溃后可恢复，切换目标服务器不会重放其他范围的旧任务。
- 启动时完整扫描当前共享范围并检查已完成文件的实际哈希，未改变文件不重复上传；监控事件有界，队列溢出触发扫描，周期性补漏。同名文件后续修改重新进入待处理，删除本地文件不传播归档删除。暂停状态使用受保护配置持久化，失败退避最多 120 秒。页面显示待同步/重试/曾确认上传数量，并提供暂停、重试、全量重新检查。
- 目录与应用自身的私有凭据/任务状态强制隔离，不允许通过共享文件夹暴露 AppData。持久化失败或损坏时安全停止同步而不覆盖原任务文件；新任务不能仅凭内存伪装成已持久化。已确认上传表示最近一次成功，不代表服务器清理后仍然保留。存档下载、P2P 下载及 Windows 存档上传续传已接入；服务器版本历史及恢复策略仍待完成。

后续推进请以 [ROADMAP.md](ROADMAP.md) 为准。


### 存档下载断点续传（M3 / SYNC-2）

- 编号 [#8](https://github.com/qianyu296/p2p-doc-sync/issues/8)。Android 在私有缓存保留中断文件片段，后续重新下载同一文档时按实际已写入长度续传；缓存绑定服务器地址、访问凭据和相对路径，不跨设备授权或服务器复用。
- 归档服务返回快照版本和全文件大小。续传要求偏移量、版本一致，服务端只发送后缀与完整 SHA-256；客户端重算已存前缀和新后缀，只有完整校验通过才原子发布。版本变化或缓存损坏会安全地从零重试，不会混合不同版本。
- 进程退出后缓存可恢复；操作系统可能清理应用缓存，因此不承诺永远保留片段。P2P 下载使用独立的私有缓存与可信版本协议；Windows 上传使用服务器隔离会话分块续传，不跨传输通道拼接数据。先升级服务端再升级客户端；不回退到无摘要的裸下载接口。


### 合并前评审修复（#9）

- Windows 使用稳定公钥推导的 IPv4 UDP 首选端口（30000–44999），端口占用时安全回退随机；手机可通过同一 IP 和公钥推导端口兼容旧二维码。纯 LAN 在 IP 不变且端口可用时重启无需再次扫码；若电脑 IP 变化或首选端口占用，仍需更新地址（私有心跳或重新配对地址）。新鲜私有心跳优先，合并已配对 LAN 地址至 16 个，旧二维码探测限 2 秒；不会先空等 10 秒。
- P2P 目录列表保留现有可信 v3 应用协议，分多个严格限长 JSON 帧传输（单帧 ≤1 MiB、最多 32 帧/10000 条），最后明确完成帧、EOF、逐帧权限校验。中途断流或超过限额报错，不把半份目录作为完整结果。复用现有沙箱，Windows 文件元数据由同一验证句柄取得。实测 6500 文件完整列出，无公开中继。
- 删除连接按段编码；正确一次性邀请码不因无关全局失败预算阻断；Android Activity 重新创建不丢失原生身份，显示进程已生效的中继配置；更新专项 CI 的源文件/PR/main 门禁并启用 Clippy 和 Flutter 警告检查。Android 构建默认禁用明文，仅允许本机 127.0.0.1。仍需真实手机/电脑新产物和跨网验收。

### 归档稳定性（评审 P2 / #10）

- 归档目录的服务专用实例锁与实际根目录绑定；同根的第二个服务（即使不同状态目录）拒绝启动。启动前仅回收服务保留命名空间内、符合随机临时文件命名的常规 stage，拒绝遍历重解析点、符号链接或删除硬链接；未发生完整提交的旧文件保持不变。
- 自动清理设置在原有隔离状态目录 `cleanup-policy.json` 原子保存，重启优先加载已保存配置；首次无记录才使用环境默认。无效保留天数或保存失败不会切换有效设置；损坏的策略文件拒绝自动启动，需管理员检查修复。真实进程强制退出/重启测试验证阶段文件恢复、原内容及独立凭据保留。
- 文件列表、配额查询与定期清理移到阻塞 I/O 池；列表复用安全句柄和沙箱，遍历中被删除或越界的单条目跳过。上传并发配额预留、同路径占用和提交短锁已经接入并由真实 HTTP 测试验证。


归档上传必须声明精确 `Content-Length`（现有 PC 客户端已提供）及 `X-P2P-SHA256`，未知长度返回 411。按路径（含祖先路径、大小写别名）独占，入场时预留净增长；其他请求不能预借未来文件缩小释放的空间。收到的数据超过声明、长度/哈希不符、权限撤销、目标快照发生变化、配额不足均不得发布。服务在预约计算和原子提交阶段协调实际目录占用，网络上传期间不持有全局提交锁，文件扫描、原子替换与目录刷盘在阻塞池执行。中断或失败自动释放路径与配额；定期清理跳过在途路径。独立真实测试使两个上传并发并逆序提交，10 GiB 临界容量不超配额，中断后容量恢复。


### P2P 下载续传（M3 / #13）

电脑可接受带快照版本及偏移量的可信 QUIC v3 请求。Android 原生层在应用私有缓存保存片段，按远端公钥、独立 P2P 凭据、路径隔离；LAN 与自建中继同一可信节点可复用，HTTP 存档独立缓存。重新连接时只传缺少的后缀，前后缀完整 SHA-256 匹配且流 EOF 后才发布；断线保留可续传字节，坏片/版本变化安全清空重试。实际 QUIC 配对/断线恢复、损坏片段、版本变化、强制私有 TLS relay 停服重启续传通过；真实设备/跨网验收集中于 #12。


### 客户端评审稳定性（#11）

- Windows 启动时根据最新共享目录设置安装 watcher；配置损坏或无法读取时仅允许保留原文件，提示用户备份/修复，禁止默认值覆盖。复用 HTTP 客户端池，普通请求总超时 30 秒，上传保留 4 小时预算，网络读空闲 30 秒。设备撤销立即断开其旧 QUIC 连接和待审批记录。
- Tauri 仅嵌入 `pc-client/src/` 的前端资源，限制脚本和网络内容（CSP），不打包 Rust 项目源码/工具链。窗口隐藏时停止非必要状态轮询，恢复时刷新；后台同步仍正常工作。
- Android 内置文本/Markdown 预览限制 2 MiB、按 UTF-8 严格读取，错误不无限转圈，可使用本地应用打开；下载错误保留授权、文件缺失、完整性、网络、存储及服务忙等安全分类，不显示原始凭据/路径/地址。配对粘贴弹窗资源按生命周期释放；损坏的凭据记录不被误删。
- 功能级验收与真实安装包 UI/托盘/Activity 生命周期验收分离，后者跟踪 #12。M4 产品视觉重设计按路线图另做。


### Windows 存档上传续传（M3 / #14）

- 桌面持久队列使用同一安全打开文件句柄预哈希全文件，然后 `upload-resume/start` 获取身份、路径、源内容和目标初始快照绑定的会话 ID/实际偏移。最多 4 MiB 每块，精确 Content-Length 和独立块 SHA-256；`chunk/{id}?offset=N` 严格核对偏移，断网/进程重启重新查询再发送未收部分。`finish/{id}` 重算完整 SHA-256，复核目标快照、设备授权与实际已提交逻辑配额后原子发布。
- 上传片段在服务端私有状态目录（不在 archive），最多 8 个会话、声明总容量最多逻辑归档配额；失效片段按 7 天上限在启动、开启新会话及定期任务回收，跳过活跃路径，无公开下载接口。物理磁盘空间须同时覆盖归档、私有未完成片段和最终原子替换暂存；终验为跨文件系统安全而在目标目录创建经过完整哈希的 stage，不在全局锁下复制。普通完整 SHA-256 上传保持兼容。
- 已核准且有读取权限的相同源内容重试，服务端从安全句柄确认当前目标完整字节一致时直接认定已经提交（例如完成响应丢失）；客户端重新检查同一源句柄。不盲目覆盖自会话创建后已改变的目标，409 交给后续冲突处理策略。旧失败目标保留，不会提前标记持久队列已同步。
- 真实 HTTP 6 MiB 文件传 4 MiB 后杀死并重启归档进程；实际 Windows 源码共享的 Rust 上传传输模块在新进程续传 2 MiB，完整提交，丢失并重试确认不重复传输。块摘要、身份隔离、撤销、偏移、目标变化、最终全摘要、提交时配额变化均测试。新完整 PC 安装包、实机多设备冲突及版本历史还需后续验收。

### 共享文件筛选与依赖维护（#15）

PC 自动同步、Windows 本地列表及可信 P2P 列表/读取共用隐私优先的筛选规则：排除隐藏点文件/目录（例如 .env、.git）以及 Office 锁文件、.tmp、.uploading；用户显式选择的共享根本身不受名称限制。不会删除已有文件或归档；已显式存档的点文件仍可通过独立授权归档接口读取。清理未直接使用的服务端 tower-http、axum multipart 和移动端 file_picker；Markdown 预览迁移到维护中的 `flutter_markdown_plus 1.0.12`（[官方版本信息](https://pub.dev/packages/flutter_markdown_plus/versions)，兼容当前 Dart SDK 下限），正式 UI/构建验收见 #12。

### 自动同步冲突防护（M3 / #16，进行中）

Windows 持久任务保存上一次真实确认的远端完整 SHA-256；本地再编辑、重启、失败重试不丢基线，提交成功时即使源文件又被修改也记录已提交基线再排队。新 Windows 自动上传显式传 `guarded: true` 与可选的 `base_sha256`。远端内容恰好等于当前源文件可直接安全确认；初次没有可信基线但远端已存在不同内容、已确认远端发生编辑或被删除时，服务端 409 拒绝（不自动覆盖、不自动复活）。仅基线相同才允许正常续传及原子更新。PC 将起始/最终版本冲突保存为独立冲突任务并提供数量，停止普通自动重试；显式重新检查仍使用同一基线，不自动放宽保护。旧授权手动上传保留既有兼容行为。新增“保留远端，暂不上传”：只暂停当前本地版本，不改本地或远端文件，不虚报已上传，保留原本远端基线；普通重试不重新投递，后续修改或用户主动全量检查时仍遵守基线保护。新增“另存服务器副本”：同一冲突操作生成稳定且不同的名字，通过无基线的完整性续传安全创建，已有不同副本拒绝覆盖，重复请求幂等；只在服务器确认副本且本地版本未变化后暂缓原任务。明确覆盖服务端新增管理员专用 `POST /api/admin/conflict-preview`（`{"path":"..."}`），返回 absent 或当前文件完整 SHA-256、字节数和快照版本。明确覆盖在 guarded start 同时提交 `base_sha256` 和 `expected_base_version`，快照被同内容替换也拒绝旧预览（409）；旧版本仍进入私有历史。Windows 提供“预览并覆盖远端”，明确展示本地与远端版本容量、旧版保全或远端不存在时重建语义；预览一次性、120 秒截止，绑定服务器凭据、共享根、当前冲突操作、完整本地摘要及远端快照。需用户第二次确认，源内容变更或预览过期拒绝；仅实际验证提交成功后更新持久基线，绝不自动放宽。仍需最终平台和实机验收。

### 大文件弱网实验（M3 / #17，进行中）

256 MiB 隔离 HTTP 断点实验记录见 [M3_LARGE_FILE_MATRIX.md](M3_LARGE_FILE_MATRIX.md)。Windows 自动上传进度只显示服务端实际确认的字节，区分已确认分块、最终校验和提交成功；不会将完整暂存误报为已发布文件。Android HTTP 与 P2P 下载均展示真实写入暂存字节、总量、已续传部分、校验及原子发布阶段，切换下载链路时独立重置进度；同一文件不重复下载，最多四个并发任务，单次移动下载默认最高 10 GiB。磁盘失败保留既有有效文件并给出可理解提示。真实跨网络、低存储与后台进程行为仍归 #12 真机验收。协议工作流手动触发额外执行 128 MiB P2P 直连断流/强制私有 TLS 中继重启续传，不使用公共中继；常规提交仍跑小文件实验。

### 私有归档历史（M3 / #18，第一阶段）

归档替换（普通上传与断点续传）、授权删除、定期清理前，服务端先把当前旧版本完整复制到 `ARCHIVE_STATE_DIR/archive-history`，记录来源路径、文件版本、完整 SHA-256、字节数、原因与保存时间。数据和元数据以私有目录原子发布并同步落盘；故障重启只清理确认为本进程遗留的未发布暂存目录，同一保存重试核验内容且避免重复。普通下载与列表访问不到历史。在同一路径租约下复制旧内容，不长期持有全局发布锁或授权读锁；发布前重新检查目标版本、授权与配额。

历史独立逻辑上限默认等于归档配额（10 GiB），可用 `ARCHIVE_HISTORY_BYTES` 配置非零字节数；最多 10,000 个记录。历史不足返回 507，旧文件原样保留；不自动删除历史。物理磁盘应同时留出归档、历史、未完成上传及替换暂存空间。管理员 API：`GET /api/admin/history?limit=30&after=<ID>`（可选 `path`，最多 50 条）按保存时间由新到旧返回版本与历史容量；`GET /api/admin/history/<ID>/preview` 返回目标当前版本前提；`POST /api/admin/history/<ID>/restore` 必须提交 `expected_current`（`{"state":"absent"}` 或 `{"state":"present","version":"..."}`）。旧 `/api/admin/history` 仅管理员可用。另设 `/api/history` 同形设备接口，历史读取与恢复权限均默认关闭且单独签发；恢复需要读取、上传与查看历史权限。已授权设备使用自己的令牌，不借用管理员接口。普通设备即使已有上传/删除许可证也无历史访问权限；撤销设备后历史查询/恢复即被拒绝。恢复重新校验保存内容 SHA-256、当前目标版本、授权、逻辑配额，覆盖前保存当前版本，源记录不删；旧前提返回 409、历史已满返回 507、损坏历史拒绝发布。恢复接口已有隔离 HTTP 测试。Windows 已添加按需查询、历史容量、文件筛选、分页与显式恢复预览（一次性、绑定服务器配置、2 分钟有效），无需显示或共享管理员凭据。Android 仅在独立凭据明确获准查看历史时显示入口，恢复需额外授权、预览及二次确认；不接收管理员凭据，历史列表及恢复响应受字节上限约束。真实设备验收仍待后续。
