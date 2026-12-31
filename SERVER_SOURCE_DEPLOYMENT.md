# 归档服务端 · 源码部署

Windows/Android 从 Releases 安装客户端；归档服务端直接从**同一发布版本的 Git 源码**构建并运行，不需要下载 Windows 服务端 EXE 或 Linux 二进制包。内部 CI 可以继续构建服务端用于联调，但不作为用户下载包。本文只提供部署模板，不会连接或更改任何真实服务器。

> 首次局域网扫码不需要归档服务端。仅当需要异地归档、电脑离线时访问已上传文件或自建信令时才部署。本服务不等于私有 iroh 中继；中继另见 [SELF_HOSTED_RELAY.md](SELF_HOSTED_RELAY.md)。

## 1. 选择入口

| 部署环境 | 客户端填写 | 实际监听 |
|---|---|---|
| 已拥有域名 | `https://你的域名` | Nginx HTTPS 443 → `127.0.0.1:8080` |
| 无域名，有可受信任的 IP 地址证书 | `https://你的公网IP:8443` | Nginx HTTPS 8443 → `127.0.0.1:8080` |
| 私有 VPN/可信私网 | `https://可验证的VPN地址:8443` | Nginx HTTPS，仅绑定 VPN 接口 IP，防火墙仅放行受信任 VPN 来源 |
| 服务器本机测试 | `http://127.0.0.1:8080` | 仅本机回环，不能直接用于其他设备 |

无域名也可以开放一个**HTTPS 端口**，但 TLS 证书必须包含客户端地址对应的真实 IP SAN（IP 地址证书），且被 Windows 和 Android 的系统信任链接受。普通仅含 DNS 名称的证书、自签证书、只把 CA 安装为 Android 用户证书都不能假定可用；当前客户端不提供跳过 TLS 验证的开关。VPN 并不意味着可以把裸 HTTP 改成非回环监听，仍使用客户端受信任的 HTTPS 终点；没有可验证证书时先解决证书/可信域名，不用明文公网端口替代。IPv6 URL 需使用方括号。

归档进程强制 HTTP 回环监听；防火墙不开放 8080。公网入口仅开放所选的 HTTPS TCP 端口，限制 SSH 来源；不同部署服务不可争抢同一 IP:443。不要把归档和中继端口/证书混为一谈。私网部署可在 Nginx `listen` 中填写具体 VPN 接口地址，并在防火墙限制来源，而不是把明文端口开放给 LAN。

## 2. 从固定版本源码构建

以下是 Linux/systemd 示例，在自己的服务器用有权的普通部署账号操作；不要用 root 运行 cargo。需 Git、Python 3、稳定 Rust/Cargo、平台构建工具（Debian/Ubuntu 例如 `build-essential pkg-config libssl-dev ca-certificates`）和 Nginx。按 Rust 项目实际依赖选择适配工具链；安装/更新工具链应遵循官方 Rust 来源。服务器资源有限可串行编译，确保足够磁盘空间。不能在生产服务启动时临时拉取仓库或下载依赖。

```sh
# 以已经发布的客户端版本替换占位，确认 tag 与 Releases 页面对应。
TAG='<已发布的版本标签>'
sudo install -d -m 0755 /opt/p2p-doc-sync /opt/p2p-doc-sync/releases
sudo install -d -m 0755 -o "$(id -un)" /opt/p2p-doc-sync/releases/"$TAG"
git clone --depth 1 --branch "$TAG" https://github.com/qianyu296/p2p-doc-sync.git /opt/p2p-doc-sync/releases/"$TAG"
cd /opt/p2p-doc-sync/releases/"$TAG"
git rev-parse HEAD   # 与该版本 Releases 页面公布的提交逐字核对
CARGO_BUILD_JOBS=1 sh ./deploy/archive/build-source.sh
```

构建脚本调用 `cargo build --locked --release -p archive-server`，不升级依赖或改动 Git，也拒绝在有 `ARCHIVE_AUTH_TOKEN` 的环境中构建。源代码产生的本机 `target/release/archive-server` 仅在服务器本地运行；不必把它上传为客户端发布附件。生产服务采用 `run-source.sh`，启动前检查凭据格式和私有路径，再执行已构建程序（不在含生产令牌的环境中执行 Cargo build script）。同一 tag/提交用新的干净 checkout 构建，不覆盖运行中的 checkout。首次构建可能下载 Cargo.lock 锁定依赖；之后 systemd 运行不需要联网下载或构建。

## 3. 创建独立账号、目录与权限配置

仅首次操作；已有部署请保留原目录、独立授权和凭据，**不要重新初始化或轮换令牌**。若从旧版本迁移，请按 [运维手册](OPERATIONS_RUNBOOK.md) 先备份与授权迁移。

```sh
getent passwd p2p-archive >/dev/null || sudo useradd --system --no-create-home --shell /usr/sbin/nologin p2p-archive
sudo install -d -m 0755 /var/lib/p2p-doc-sync
sudo install -d -m 0700 -o p2p-archive -g p2p-archive \
  /var/lib/p2p-doc-sync/archive /var/lib/p2p-doc-sync/private-state
sudo install -d -m 0700 /etc/p2p-doc-sync
# 新配置只允许独占创建，随机令牌不会出现在终端、命令行参数或 Git。
sudo python3 - <<'PYCONFIG'
import os, secrets
from pathlib import Path
path = Path('/etc/p2p-doc-sync/archive.env')
if path.exists():
    raise SystemExit('已有配置，不覆盖；请检查配置与备份。')
config = Path('deploy/archive/archive.env.example').read_text(encoding='utf-8')
assert config.count('ARCHIVE_AUTH_TOKEN=\n') == 1
config = config.replace('ARCHIVE_AUTH_TOKEN=\n', f'ARCHIVE_AUTH_TOKEN={secrets.token_hex(32)}\n')
os.umask(0o077)
with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'w', encoding='utf-8') as f:
    f.write(config)
    f.flush()
    os.fsync(f.fileno())
PYCONFIG
```

管理员令牌用于电脑的归档管理；以安全的本地方式读取并录入电脑，不把其粘贴到聊天、Issue 或日志。手机仅使用从管理员界面独立签发的设备令牌。私有状态目录不得包含归档目录，也不得放到归档目录下；两者都不得在 Git checkout 内。存档和历史默认各 10 GiB，另需暂存和备份空间。示例默认不自动清理；已有服务的持久化清理策略仍以实际状态文件为准。

`archive.env` 由 systemd 读取，不是 shell 程序。用 `sudoedit` 修改其中监听和目录配置；默认监听 `127.0.0.1:8080`，若更改为另一个回环地址/端口，需要同步调整 Nginx 上游。若改存档路径，服务单元的 `ReadWritePaths` 也必须明确指向实际私有目录，不能放宽到整个文件系统。

## 4. 运行服务

首次使用固定版本；升级时参见 §6。

```sh
sudo ln -sT "/opt/p2p-doc-sync/releases/$TAG" /opt/p2p-doc-sync/current
sudo install -m 0644 deploy/archive/p2p-doc-sync-archive.service /etc/systemd/system/p2p-doc-sync-archive.service
sudo systemd-analyze verify /etc/systemd/system/p2p-doc-sync-archive.service
sudo systemctl daemon-reload
sudo systemctl enable --now p2p-doc-sync-archive
sudo systemctl status p2p-doc-sync-archive --no-pager
python3 deploy/archive/preflight.py --probe http://127.0.0.1:8080
```

如果 `current` 已存在，不能覆盖正在运行的版本链接；先按升级流程。单元以专用账号运行且源代码与本机程序只读，数据目录可写。构建和部署账户与服务账号应分离；服务账号不应有修改源码、安装脚本、二进制、Nginx 配置或凭据文件的权限。单机排查可以在独立测试目录使用 `ARCHIVE_*` 环境变量运行 `sh ./deploy/archive/run-source.sh`，必须由拥有私有目录的非 root 账号执行，不要在 shell 历史中写令牌。预检脚本拒绝空/弱令牌、非回环地址、相互包含或不安全的私有目录。

## 5. Nginx HTTPS 反代（域名或 IP）

将下列模板复制到真实服务器，先依据发行版 Nginx 目录与已有 vhost 配置手动审核，不直接覆盖已有配置：

- [`deploy/archive/nginx/archive-proxy-common.conf`](deploy/archive/nginx/archive-proxy-common.conf) → `/etc/nginx/p2p-doc-sync/archive-proxy-common.conf`。
- [`deploy/archive/nginx/archive.conf.example`](deploy/archive/nginx/archive.conf.example) → `/etc/nginx/conf.d/p2p-archive.conf`（或其他 `http` 上下文 include）。

```sh
sudo install -d -m 0755 /etc/nginx/p2p-doc-sync
sudo install -m 0644 deploy/archive/nginx/archive-proxy-common.conf /etc/nginx/p2p-doc-sync/archive-proxy-common.conf
# 这是示例文件。若目标已存在，请先备份并手工合并，勿直接覆盖。
sudo install -m 0644 deploy/archive/nginx/archive.conf.example /etc/nginx/conf.d/p2p-archive.conf
sudoedit /etc/nginx/conf.d/p2p-archive.conf
# 审核证书、权限、入口地址、上游、端口冲突后才加载。
sudo nginx -t
sudo systemctl reload nginx
```

模板默认是假域名与证书路径，必须换为真实值。无域名时将 `listen 443 ssl;` 改为例如 `listen 8443 ssl;`，`server_name` 改为实际 IP，使用与该 IP 匹配的可信证书链和私钥文件；私钥只允许 Nginx 服务需要的权限。若该机器只在私有 VPN 提供服务，建议 `listen <VPN接口地址>:8443 ssl;` 并限制来源。HTTPS 域名部署只需保留 443 换真实域名和证书。不要保留任何把 `/api/` 明文反代到公网 80 的配置。若证书更新，先 `nginx -t` 再 reload。已有其他代理在 Nginx 前面时，明确设置可信代理地址与 real-IP 规则，不能盲信客户端伪造的 `X-Forwarded-For`。

模板默认按真实客户端地址限制请求与连接；应用也有独立授权、并发、历史和空间限制。Nginx 关闭文档访问记录和请求/响应临时文件缓存，限制请求体；普通请求 120 秒上游读预算，仅续传开始/提交、冲突预览及验证下载放宽至 1800 秒读预算。错误日志仍可能包含路径，应控制日志权限，不对外分享。

上线前从自有测试终端检查两种入口（分别将示例换成实际配置中的一个），默认信任链，**不得使用 `-k`**：

```sh
python3 deploy/archive/preflight.py --probe https://archive.example.com
# 或 https://实际IP:8443
sudo ss -lntup
```

只读预检不发送凭据、不跟随重定向，验证 `/api/health` 和未授权 `/api/session` 的 401；不宣称已验证归档授权或大文件。确认仅 Nginx 开放所选 HTTPS 端口，8080 仍只监听回环；再按客户端真实授权流程进行合成测试文件上传、下载、SHA-256 比较、撤销、覆盖历史与断点续传。域名/证书、IP 可达性与物理设备需要实际环境验收。

## 6. 升级、备份和回滚

1. 下载新的明确发布 tag 到**新目录**，核对提交和客户端兼容说明，执行同一构建脚本；不要自动 `git pull` 改写正在运行的 checkout。
2. 本机或隔离环境先检查新版本，确认新单元和旧单元的配置差异。服务真正升级前，暂停客户端自动同步及写入，安排维护窗口，并停止 archive service。取得一致且可恢复的备份，同时保留 `/etc/p2p-doc-sync/archive.env`（严格私有）、归档文件和整个私有状态目录（独立设备、历史、断点、清理策略等）。保留上一个已验证 checkout 和本机编译结果；校验备份清单并隔离验证恢复，不能只备份普通文件。
3. 记录当前版本路径，例如 `readlink -f /opt/p2p-doc-sync/current`。确认无并发服务、停止客户端写入后，使用运维账号创建新链接并原子替换（Linux/GNU 示例）：
   ```sh
   sudo systemctl stop p2p-doc-sync-archive
   # BACKUP 必须在停机、一致状态下完成并验证，再做以下切换。
   sudo ln -sT "/opt/p2p-doc-sync/releases/$TAG" /opt/p2p-doc-sync/current.next
   sudo mv -Tf /opt/p2p-doc-sync/current.next /opt/p2p-doc-sync/current
   sudo systemctl start p2p-doc-sync-archive
   python3 /opt/p2p-doc-sync/current/deploy/archive/preflight.py --probe http://127.0.0.1:8080
   ```
   若 `current.next` 已存在，手动核对它的来源，不直接删除未知文件；不要同时启动两个指向相同归档的服务。若新单元模板变更，先审核差异后安装并 `daemon-reload`；Nginx 同理 `nginx -t` 后 reload。外网 HTTPS 正常并通过客户端独立授权/历史/恢复与完整性验证后，再恢复同步。
4. 如果升级失败，立即阻止新增写入并保留错误现场。**不能直接让旧版本读可能已升级的新格式状态**。先在隔离目录验证原版本与一致备份；若格式兼容性未确认或新版本已写入，回滚须在停止服务后将先前验证的备份恢复到独立目标或按明确计划恢复旧路径，同时保留升级后状态的受控副本，避免覆盖新写入；核对配置与目录所有者。原子切换回旧 checkout 后重新验证服务、授权、容量、历史和合成文件哈希。未经管理员明确决定不删除历史、未知暂存或凭据，也不自动回滚真实服务。

上线维护检查和资源规划见 [OPERATIONS_RUNBOOK.md](OPERATIONS_RUNBOOK.md)。服务源代码可以由管理员独立维护，但客户端协议兼容性、稳定签名和实机验收仍按项目发布门禁处理。
