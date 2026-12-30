# M5 · 依赖安全复核（初次扫描）

扫描对象：候选 0ef4f831236c34e96060fdfe0105e884ca73bab1 的 Cargo.lock 与 Flutter 3.50.4 在线解析依赖。证据：[Dependency Security Review 52754258185](https://github.com/qianyu296/p2p-doc-sync/actions/runs/52754258185)。此轮仅查询官方公告、解析依赖与核对文件；没有构建完整应用或部署服务。

RustSec cargo-audit 0.23.0：**0 条已知漏洞，3 条需复核的供应链告警**。没有屏蔽或忽略告警，不代表零风险。

| 告警 | 锁定版本与来源 | 风险与行动 |
| --- | --- | --- |
| [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543.html) | chrono 0.4.46；shared-core、archive-server、mobile-core 直接使用，netwatch、wmi 传递依赖 | INFO 未维护，无公告中的已修补版本。时间戳涉及序列化、存档版本与持久授权元数据；不能直接替换依赖而破坏 wire/历史格式。后续专项评估 time/jiff、RFC3339 序列化兼容、旧状态文件/Android 暴露接口。 |
| [RUSTSEC-2024-0436](https://rustsec.org/advisories/RUSTSEC-2024-0436.html) | paste 1.0.15，netlink-packet-utils → netlink-packet-core → netdev 的传递宏依赖 | INFO 未维护，无公告中的已修复版本。不是已发现的运行时漏洞；优先核实实际平台 cargo tree 和 netdev 上游更新，避免额外不受控 fork。 |
| yanked | field-offset 0.3.7 ← gtk 0.19.0 ← tauri 2.13.1（锁依赖图） | 被撤回版本，不能等同于公告型漏洞；当前发布面 Windows 原生客户端、Linux 服务端、Android，GTK 属桌面依赖链，仍应在实际目标图核查。首次精确降级 0.3.6 虽可解析且仅改变一个包，但 Cargo 明确警告该版本同样被撤回，已拒绝该候选且未提交 Cargo.lock。随后 [CI 52755361632](https://github.com/qianyu296/p2p-doc-sync/actions/runs/52755361632) 查询官方 registry：0.3.8 未撤回，0.3.7/0.3.6/0.3.5/0.3.4 均撤回；只更新至 0.3.8（版本和 checksum 两行，其他包完全不变）。候选 ZIP 与内部 SHA、commit 验证通过，候选 RustSec 0 已知漏洞、无 yanked 告警；提交 3180ba1 后 [扫描 52755639893](https://github.com/qianyu296/p2p-doc-sync/actions/runs/52755639893) 再次确认零已知漏洞、无 yanked，只剩 chrono/paste 未维护 INFO。 |

Flutter：当前解析 76 个包（含 Flutter SDK 包），Pub 在线依赖解析未报告 GHSA 安全公告，9 个包存在约束外的新版本；后者不等于漏洞。官方 [Pub 安全公告说明](https://dart.dev/tools/pub/security-advisories)。从本次 artifact 验证完整提交与 ZIP SHA-256，核对内部 pubspec.lock SHA-256 后锁定该结果；锁中所有 hosted 包来自 pub.dev 且具有内容 SHA-256。锁定后的 [平台专项 52754863965](https://github.com/qianyu296/p2p-doc-sync/actions/runs/52754863965) Windows、Android ARM64、Flutter 全绿，其中 Flutter --enforce-lockfile 成功、44 个测试通过。后续构建仍使用 --enforce-lockfile，并再次检查相同锁哈希。不能仅根据本轮无告警推定未来版本无风险。

**发布门禁**：真实已知漏洞、未证实的错包/缺锁、不可验证依赖或越权/数据丢失均阻断发布。INFO 未维护和 yanked 告警需有风险归属、实际依赖路径与处置结论，保留为未完成事项直至核实。完整候选、签名、真实平台和网络验收仍为 #12；不以本报告替代。

## 维护告警处置边界
chrono 和 paste 是上游明确停止维护的 INFO，不是此次扫描发现的漏洞。禁止将它们当作已根除；继续追踪替代依赖及实际目标图，尤其 chrono 的 RFC3339 wire/旧数据迁移、netdev 的 Android 初始化与真实局域网接口回归。当前不得用未经验证的 fork 或仅改包名消除告警。后续结构性迁移单独登记 [#26](https://github.com/qianyu296/p2p-doc-sync/issues/26)，先取得当前冻结候选实机基线。

## 发行目标实际正常/构建依赖路径

[52755896303](https://github.com/qianyu296/p2p-doc-sync/actions/runs/52755896303) 的 cargo tree --locked --edges normal,build 检查下列明确发行目标；这里描述已解析的目标依赖图，不声称二进制已实际打包或运行。

| 发行目标 | chrono 0.4.46 | paste 1.0.15 | field-offset 0.3.8 |
| --- | --- | --- | --- |
| Linux x86_64 archive-server | 有 | 无 | 无 |
| Windows x86_64 archive-server | 有 | 无 | 无 |
| Windows x86_64 pc-client | 有 | 无 | 无 |
| Android ARM64 mobile-core | 有 | 有，proc-macro 构建依赖 | 无 |
| Android x86_64 mobile-core | 有 | 有，proc-macro 构建依赖 | 无 |

field-offset 的 GTK 桌面锁记录不在上述实际发行目标图内，仍已升级至官方未撤回兼容版本；paste 在 Android 图中是编译期宏而非已知运行时漏洞。chrono 出现在全部五个目标图。仅针对确切目标做迁移，保持原始 CI 和 #12 验收门禁。
