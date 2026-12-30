# #34-D · mdns-sd 可行性复核（未启用）

结论：**0.23.1 是值得继续评估的标准 DNS-SD 候选，但当前不推荐直接进入生产依赖/开启广播**。该版本提供 Win32 DnsServiceRegister 缺少的 RR TTL 控制，实际 Windows 严格接口隔离及 legacy unicast 发送边界仍有阻塞。未修改正式 Cargo.toml/Cargo.lock、运行时、Android 或授权协议。

## 精确版本、授权与依赖

- [官方项目](https://github.com/keepsimple1/mdns-sd)、[0.23.1 源包文档](https://docs.rs/crate/mdns-sd/0.23.1)、[registry 索引](https://index.crates.io/md/ns/mdns-sd)。0.23.1 changelog 2026-12-17、registry 2026-12-18 发布；最新非撤回条目，MSRV 1.71.0，MIT / Apache-2.0 双许可证。下载官方 crate 校验 SHA256 `8f8b7c8adf0f20ef79dcd97e3d53ef9b733ed47496611a9abbccd2f8fd4eeaef` 与 registry 完全一致。有近期 bug 修复、RFC 6762/6763 命名探测/冲突、Windows/Linux/macOS 支持，而非手写不完整 UDP 广播。
- 只在隔离的候选 checkout 加 `mdns-sd = { version = "=0.23.1", default-features = false }`（Windows target）。精确 Cargo.lock 解析新增以下 **5 个包，无已有包版本升级或删除**；55 行插入、1 行现有 `spin 0.10.1` 引用改为版本限定（并存 spin 0.9.9）。Windows x86_64 MSVC normal/build target graph 确认这些依赖；Android ARM64 / x86_64 的实际 `mobile-core` target Cargo tree 与基线归一化后字节完全相同。不是完整 Windows/Android 编译证据。

| 新增锁包 | 版本 | 许可证 |
| --- | --- | --- |
| mdns-sd | 0.23.1 | Apache-2.0 OR MIT |
| flume | 0.12.0 | Apache-2.0 OR MIT |
| if-addrs | 0.15.0 | MIT OR BSD-3-Clause |
| socket-pktinfo | 0.4.3 | MIT |
| spin | 0.9.9 | MIT |

2026-12-30 UTC 复核 [RustSec 数据库](https://github.com/rustsec/advisory-db/tree/3231c6234257742c4c9db43aa07cf9eaad7f9279)：前四个包无专属 advisory；spin 历史 RUSTSEC-2019-0013 已在 ≥0.5.2 修复、RUSTSEC-2023-0031 已在 ≥0.9.8 修复、RUSTSEC-2019-0031 已撤回。向 [OSV Querybatch](https://google.github.io/osv.dev/api/#tag/express/operation/QueryBatch) 查询这五个精确版本，五个结果均无已知 advisory。**不等于零风险或完整 workspace 安全扫描**；本文以下源代码边界问题不是已申报的 CVE。正式引入前仍要求完整 cargo-audit、实际目标构建、锁 SHA 与签名门禁。

## 功能与严格隔离发现

已直接阅读 [0.23.1 service_info.rs](https://docs.rs/crate/mdns-sd/0.23.1/source/src/service_info.rs) 和 [service_daemon.rs](https://docs.rs/crate/mdns-sd/0.23.1/source/src/service_daemon.rs)，不是仅参考 README。

1. `ServiceInfo::new` 接收定制实例、host、明确 A/AAAA 地址和 UDP port；默认 **addr_auto=false、requires_probe=true**。支持 `set_host_ttl(60)`（SRV/A/AAAA）、`set_other_ttl(60)`（PTR/TXT），范围 10..2^31−1，符合本项目 TTL 计划。可以构造唯一 `id=<64 hex>` TXT，不提供真实 hostname、标签、URL 或 Token；保持 probing，不启用自动地址。与当前 Win32 DNS-SD API 无 TTL 字段相比，这是实质优势。
2. `ServiceDaemon::new()` 初始绑定 wildcard、加入 OS 可用接口的 mDNS 组；之后异步命令 `disable_interface(IfKind::All)`、`enable_interface(IndexV4/IndexV6/Predicate)`，可通过 `status().recv_timeout` 获得成员资格与地址并核对 join 成功（状态列出的接口也可能 join 失败）。注册前必须确认只有最新私有物理接口族的指定地址成员，绝不在默认 daemon 上直接注册；构造时仍可能在非允许接口发生 IGMP/MLD 加组，不应将其描述为从启动开始完全不接触其它接口。 `ServiceInfo::set_interfaces` 仅影响自动插入地址的路径；明确地址的公告由所注册地址与接口子网的匹配推断，不能仅靠该 API 做严格逐接口隔离。若将来采用，需每个接口+族独立 daemon、先关闭全部再启用唯一验证的接口、检查实际成员、使用明确地址、禁用库自动 IP check、OS 分类/绑定变化时彻底停止/重新注册。若要求从构造起仅加入选定接口，应要求 upstream 提供 initial allowlist。
3. `unregister` 构造 TTL=0 goodbye、120ms 后重发一次；`shutdown` 对已发布记录做退订并清理延迟响应。**UnregisterStatus::OK / Announce 事件不能证明网络已送达**：发送失败在一些路径仅日志记录；等待确认后仍需抓包。网络切换必须先停止旧 epoch 回复、取消候选、等待已确认的退订/关闭并重建；普通进程异常退出由短 TTL 控制陈旧缓存。
4. **生产阻塞：legacy unicast 输出。** 0.23.1 的 `is_off_link_unicast` 对发送给 multicast group 的查询不检查声称的源 IP 是否 on-link；`send_response` 若源 port 不是 mDNS port，会将响应 legacy-unicast 到声称的地址。实际 `unicast_on_intf` 通过 socket 普通 `send_to`，没有固定接收接口的 egress 或源地址；多网卡/伪造 off-link source 的条件下，不能保证响应只留在允许的局域网。库把 IPv4 multicast TTL/IPv6 multicast hops 设为 255，但失败仅记日志；未观察到对普通 unicast TTL/hop=255 的强制设置。RFC 对组播查询和 legacy 回复有明确边界，不能靠调用方 TXT 白名单补救这一发送边界。此为源代码观察到的隐私/路由约束缺口；**未发送任何伪造 off-link 测试或外网流量，不声称漏洞已利用/存在 CVE**。需要 upstream 修正/已发布可审计版本，或保证逐接口 egress、本地 subnet 与 Private profile 的强制 OS 发送隔离且实际验证；不能让用户默认关闭防火墙、亦不能自动添加放宽规则来绕过问题。

## 实验结果（仅隔离 loopback，未接触真实 LAN）

在独立 Rust harness 中编译锁定 `mdns-sd =0.23.1`，默认 features off。使用合成的 RFC8032 公钥，非用户/真实主机标识；由真的 `UdpSocket::bind(127.0.0.1:0)` 取得**本地 fixture UDP port**（不是 Iroh 端口），构造固定合成 host、唯一 TXT、TTL=60，并断言无自动发现地址、保留 probing。精确 Rust 单测 **1/1 PASS**；无 `--isolated-loopback` 参数时退出 2，不创建 daemon。测试启动前必须证实 /proc/net/dev 只有 lo，IPv4 route table 空，不触及真实局域网。选择非标准测试端口 45453、同时在 loopback IPv4 multicast group 开独立接收器抓取合成记录，验证真实 wire 而非仅看 API 状态。

实测结果：当前沙箱 netlink 操作返回 Operation not permitted；标准 loopback UDP bind、group join、发送均可，但 mdns-sd status 显示 **0 个可验证接口**（依赖 OS interface enumeration）。显式 membership gate 正确阻止非确定注册，退出码 2，独立抓取合成 DNS datagram 0 个。**实际 mDNS announce/browse/goodbye 尚未通过；没有用伪造接口、绕开沙箱、向真实网络部署或把这次失败当成功。** 只有合成 ServiceInfo/真实 fixture socket 契约获验证。原始捕获结果为：

```text
FIXTURE bound UDP port=56523 TTL=60 TXT=id only; no real host data
BLOCKED: no provable loopback-only membership (0 interfaces)
packet_count=0
```

候选 fixture 单独保管，未接入产品 Cargo workspace。实际 Windows 应使用原生 NLM/物理接口快照与 Iroh bound_sockets() 访问器、私有网络默认 opt-out、无 URL/设备标签，Android NSD 活跃网络与已配对 NodeId 严格匹配；仍需真正 Windows/Android 双端和 UDP 5353 抓包完成验收。

## 后续选择

- **首选下一步：在真实 Windows 隔离私有网络验证系统 DNS-SD API。** 原生系统负责 RFC 行为及接口隔离，无新 crate，明确 interface index / unicastEnabled=false / 合成 hostname。先验证 TTL（Win32 API 无直接参数）、不泄露元数据、goodbye 与网络撤销。若不满足严格边界，不启用。
- **mdns-sd 候选保留精确 pin 0.23.1 作为研究基线，非生产推荐。** 若 upstream 解决上述 legacy/unicast 发送、TTL 错误及初始接口约束，重新审查具体新版本、锁文件、RustSec/OSV、真实 Windows packet trace 与 Android NSD 互操作再启用。不能用源码修改、未经审核 fork 或降低隐私来伪造完成。两条路径都继续遵守 [MDNS_DISCOVERY_REVIEW.md](MDNS_DISCOVERY_REVIEW.md) 的白名单和 QUIC 公钥/独立 Token 校验；不涉及 P2P 自动配对。
