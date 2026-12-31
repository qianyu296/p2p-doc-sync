# #34-D · Windows 局域网 mDNS 可行性、安全边界与验收门禁

**结论：暂不启用运行时广播。** 本轮冻结于 e38f192，只提交可执行的纯策略测试及以下设计，不打开 UDP 5353、不调用 Windows DNS-SD、不改 UI、授权、线协议、Cargo.lock 或 Android。真实 Windows + Android 抓包、网络切换及伪造响应测试未完成，不能宣称已经自动发现。默认关闭；原有二维码、可信设备、私有中继/存档回退保持不变。

## 1. 唯一互操作记录格式

| 字段 | 值 |
| --- | --- |
| PTR service | `_p2p-doc-sync._udp.local.` |
| PTR target / SRV / TXT owner | `ds-<32 hex>._p2p-doc-sync._udp.local.` |
| SRV | priority 0, weight 0；**当前实际绑定** UDP port；target `ds-host-<same 32 hex>.local.` |
| TXT | 唯一键 `id=<64 lowercase hex>`，必须等于真实 Iroh NodeId 的 Display 文本 |
| A / AAAA | 对应注册接口本机已分配的 RFC1918 IPv4 / ULA IPv6 unicast |
| 生命周期 | 目标 RR TTL ≤60s；每 30s 仅以当前有效快照续期；退订使用 TTL=0 goodbye |

标签由 NodeId 公钥、当前本地接口索引、IP、UDP port 的 SHA-256 截取生成；不使用设备备注、系统主机名、SSID、MAC 或真实目录。接口索引仅作本地注册条件（不明文发布）。NodeId 的规范文本是 64 位十六进制，超过 DNS 单标签 63 字节上限，故只能放 TXT，而非直接作实例名。不同接口、地址及实际端口分别注册（同一 NodeId 可能有多个记录）；手机按 TXT ID 合并候选。除上表外不发布额外属性、Token、私钥、URL、归档路径、网络标签或中继地址。公钥 ID 仍可被同网段观察者用于识别同一电脑，启用前要明确告知用户；这不是隐私匿名化。

## 2. Iroh 1.7.0 与依赖复核

- 现有 `TrustedP2pNode` 使用 `presets::Minimal`，只连接明确配置的私有中继，默认不启用公网 DNS/公共中继。**保留此策略。** `Endpoint::bound_sockets()` 返回真正绑定的本地-UDP socket（IPv4/IPv6 端口可能不同）；但 `TrustedP2pNode.endpoint` 私有，当前 `reachability()`/二维码的 direct candidates 可能包括 NAT 映射及非局域网条目。不能从这些候选或默认端口推断监听端口。运行时实现前需单独审核极小只读 accessor，读取节点的实际 bound socket 和网络变化；本轮不修改 shared-core。官方文档：[Iroh 1.7.0 Endpoint](https://docs.rs/iroh/1.7.0/iroh/endpoint/struct.Endpoint.html)、[地址查找](https://docs.rs/iroh/1.7.0/iroh/address_lookup/index.html)。
- `iroh-mdns-address-lookup` 是独立 crate，**并非当前锁定 Iroh 内置功能**。已读取官方 registry 的 0.6.0 源包，MIT/Apache-2.0、MSRV 1.91、未 yanked；SHA256 与 [crates.io 官方稀疏索引](https://index.crates.io/ir/oh/iroh-mdns-address-lookup) 一致为 `7afb03c296022fcb724a7bb76dbb8dcca6aac4f4eb65df161e084b7276c93d8c`。依赖 `iroh 1.0.0` semver、`swarm-discovery 0.6`；后者及本 crate 均不在当前 Cargo.lock。查看 [0.6.0 源码](https://docs.rs/crate/iroh-mdns-address-lookup/0.6.0/source/src/lib.rs)：默认 advertise=true，实例采用 base32 公钥，收到 endpoint 数据默认可发布 relay URL/user-data，虽有 addr_filter，但未提供本设计要求的逐 Windows 私有物理接口注册及精确 TXT schema 的现成保证，且为 mDNS-like 协议而非已证实与 Android DNS-SD 互操作。**不采用**，不修改依赖。未作新增依赖的 RustSec/完整目标图扫描；如果后续重新考虑，必须先用锁定版本和 checksum 复核传递依赖、许可证、维护/安全公告、Cargo.lock 差异及 Windows/Android 目标 CI，更新 DEPENDENCY_REVIEW.md。现有 `sha2 0.10.9`、`shared_core::NodeId` 足以执行本轮测试，基础 lock 不变。
- 标准参考 [RFC6762](https://www.rfc-editor.org/rfc/rfc6762.html) 与 [RFC6763](https://www.rfc-editor.org/rfc/rfc6763.html)。不可自己只发一条未经 probing/conflict/TTL/query 处理的 UDP 广播来冒充完整 mDNS。

## 3. Windows 原生候选及剩余阻塞

优先评估 Windows 10+ 系统 DNS-SD API（现有锁中已有 windows/win32 bindings；本轮无新 feature 或依赖）。实现须有专用线程/COM 初始化与有界状态：

1. 用户显式启用“仅在私有局域网广播设备身份”；持久化缺项默认 false。使用 [Network List Manager](https://learn.microsoft.com/en-us/windows/win32/nla/about-the-network-list-manager-api)、[GetAdapterId](https://learn.microsoft.com/en-us/windows/win32/api/netlistmgr/nf-netlistmgr-inetworkconnection-getadapterid) 与 [GetCategory](https://learn.microsoft.com/en-us/windows/win32/api/netlistmgr/nf-netlistmgr-inetwork-getcategory) 将当前连接类别匹配到真实适配器；只接受 Private，不接受 Public、DomainAuthenticated、Unknown、VPN/虚拟网卡。类别不是防火墙开放保证。使用 [GetAdaptersAddresses](https://learn.microsoft.com/en-us/windows/desktop/api/iphlpapi/nf-iphlpapi-getadaptersaddresses)、[MIB_IF_ROW2](https://learn.microsoft.com/en-us/windows/desktop/api/netioapi/ns-netioapi-mib_if_row2) 验证物理 Ethernet/Wi-Fi、up、支持 multicast、非 tunnel、首选有效 unicast 和 family-specific IfIndex/Ipv6IfIndex；确认不了或重叠信息则不广播。索引会改变，不能持久化为设备身份。只接受 RFC1918/ULA 地址；初版排除 APIPA、CGNAT、公共全局地址、IPv4-mapped IPv6、loopback、多播和 unspecified；IPv6 link-local 暂不使用，接收端 scope ID 必须由手机真实接收接口派生并验证后方可扩大范围。
2. 将本地快照与 Iroh 真正绑定的 socket 交集：同地址或同族 wildcard、port 非零；禁止用 NAT 映射/默认端口、不能把 IPv6 wildcard 推成 IPv4 端口，初版拒绝带 scope_id 的 IPv6 bound；若未来启用 Iroh 子网限制绑定，必须同时核验 BindOpts 范围。仅当监听已初始化、可读取共享位置及当前授权状态正常时进入广播；失效即停止。受控上限 16 records、接口快照 ≤64、真实绑定 ≤16。快照由单调网络 epoch 标识、最大 5 秒；NLM 网络类别/连接事件、[NotifyUnicastIpAddressChange](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-notifyunicastipaddresschange)、接口状态、Iroh rebind、系统休眠/恢复和定期轻量复核均使旧 epoch 无效。DHCP/实际监听端口变化先撤销旧记录、再注册新记录，不重置设备授权。类别/接口不再允许、退出、关闭功能时先退订；同 epoch 快照过期也停播；不得在回调失败后盲目续期。
3. 使用 [DnsServiceConstructInstance](https://learn.microsoft.com/en-us/windows/win32/api/windns/nf-windns-dnsserviceconstructinstance) 显式传合成 hostname、单个 A 或 AAAA、实际 port 和唯一 `id` 属性；[DNS_SERVICE_REGISTER_REQUEST](https://learn.microsoft.com/en-us/windows/win32/api/windns/ns-windns-dns_service_register_request) 设置对应**非零接口索引**（0 = all，禁止）及 `unicastEnabled=false`（mDNS），禁止普通 DNS/公网 resolver fallback、禁止在 Public profile 自动加防火墙规则。这些 API 没有 TTL 参数；不是自动满足 60s TTL 或隐私承诺的保证。**必须真实抓包证明** OS 不额外把真实主机名、其它接口地址或不需要属性放入本服务记录，且 TTL≤60s、退订有 TTL0、IP TTL/hop limit=255。本机其他独立 OS 服务广播不属于 Doc Sync；不能把整个系统说成匿名。若系统 API 无法保证记录 TTL/隔离/退订，选择另一经审核且明确控制这些字段的库，而非静默放宽；此时功能仍关闭。
4. [DnsServiceRegister](https://learn.microsoft.com/en-us/windows/win32/api/windns/nf-windns-dnsserviceregister) 是异步请求，PENDING 不是成功；只有注册完成回调确认并核对记录/epoch 才记录成功。在网络切换/退出时 [DnsServiceRegisterCancel](https://learn.microsoft.com/en-us/windows/win32/api/windns/nf-windns-dnsserviceregistercancel) 取消未完成注册，已注册使用 [DnsServiceDeRegister](https://learn.microsoft.com/en-us/windows/win32/api/windns/nf-windns-dnsservicederegister) 并确认完成；[完成回调](https://learn.microsoft.com/en-us/windows/win32/api/windns/nc-windns-dns_service_register_complete) 返回非空实例要用 [DnsServiceFreeInstance](https://learn.microsoft.com/en-us/windows/win32/api/windns/nf-windns-dnsservicefreeinstance) 释放。请求及 callback context 在最后可能到达的回调前保持有效；旧 epoch 的迟到成功回调立即退订，禁止误把它作当前成功。原生日志只能固定事件和汇总计数。没有真实 Windows 设备及活跃接口时不能确认这些 API 的运行时行为，因此不提交未经验证的 FFI/socket 代码。

## 4. 手机端信任边界（仅接口约定）

mDNS 是不可信地址提示，不是配对、认证或授权。仅当用户已配对、在本地可信列表选择该 PC，且当前网络允许 LAN 发现时前台短时浏览此 service；不自动配对，不发 Token，不修改持久化 PC identity/credential。严格匹配 `id` 为 64 小写十六进制、能够解析有效 Iroh 公钥、等于本地已保存的 NodeId（比较解析后再严格 canonical 文本）；重复/错误/未知 TXT 拒绝。只将对应 SRV/A/AAAA 且同一接收网络、端口 >0 的候选放入短期内存（≤60s，若实际 TTL 更短按实际），限制地址数与发现/连接频率。使用 Android NSD 及 Android 当前网络本地地址/前缀验证，不跟随任意 SRV 主机名到公网系统 DNS；拒绝非本地、VPN、其他子网或 service lost/网络切换过期记录，取消上一代查找。随后仍使用现有 `connect_by_reachability` 或明确直接地址的 QUIC 连接、固定设备 NodeId、公钥认证和独立设备 Token；伪造相同 NodeId/TXT 的广告只能贡献一个失败地址，不能冒用设备或访问文件。未发现时只回落既有用户授权的连接路径，不修改永久设备资料，不访问公共中继。

## 5. 工程门禁

`src-tauri/tests/mdns_advertisement_policy.rs` 是测试模块，不属于运行时入口，模拟只读 OS 快照并检验：默认关闭；公用/域/未知/虚拟接口及非法地址拒绝；真实族与端口匹配；歧义地址拒绝；精确 TXT 和合成 DNS 标签；网卡/DHCP/端口变更及 opt-out 产生新候选/TTL0 withdrawal；旧 epoch、过期快照不得续期；记录数上限。通过这些测试不等于真实发送记录或 mDNS 联机。

下一阶段需完成以下真实验收再启用：
- Windows 10/11 私有 Wi-Fi 和 Ethernet 分别启用；Wireshark/独立 DNS-SD browser on Android 观察 PTR/SRV/TXT/A/AAAA，与真实 Iroh bound_sockets() 和当前网卡对应；检查 5353 仅到 224.0.0.251/ff02::fb、无 unicast DNS/公网服务器、TTL/hop limit 和 metadata 严格符合上表。在 Public、Domain、VPN、多个接口及禁用情况下保证无本服务流量。
- 只读已配对手机、无存档/中继，模拟电脑 DHCP IP/监听端口变化，旧缓存过期并刷新匹配 ID，成功列出、下载并校验完整性；在同一网络伪造同 NodeId 的广告指向错误 QUIC 公钥及错误独立 Token 均拒绝，不创建配对。验证网络变化后旧回调及旧候选被丢弃。
- 停止、锁屏/休眠唤醒、重启、移除网卡、禁止 multicast / 路由器 AP isolation，确认停止/错误真实显示且二维码原功能仍可用；不改变系统安全策略来规避。需通过真实 Windows/Android ABI、设备和全量回归，若引入依赖同步依赖复核、CI 脚手架与目标锁审计。
