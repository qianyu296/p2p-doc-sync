# M5 / Release-1 · 稳定版候选验收说明

本文件是候选准备工作，不是发行公告。M4 已有真实入口隔离与三平台源码专项验收，仍未合并 main/构建完整候选/安装真机。发布门禁见 [#12](https://github.com/qianyu296/p2p-doc-sync/issues/12)。

## 产物和版本来源

现有源码工作区版本仍为 0.1.0，Android 为 0.1.0+1。路线图 M5/v1.0 是目标，不是已发布版本。不能把裸 EXE、debug 签名 APK 或早期 CI 作为正式软件发行；正式版本号、Android versionCode、稳定签名和 Windows 安装包应在批准发行阶段明确。禁止生成或提交生产签名私钥。

| 候选产物 | 实际构建范围 | 验收 |
| --- | --- | --- |
| Windows | PC 客户端 EXE、归档服务 EXE（windows-latest，非安装包） | 新系统实际安装/打开、托盘、文件夹系统对话框、配置迁移与队列 |
| Linux | 归档服务 Linux 二进制（ubuntu-latest x64） | 运行目标 CPU/系统兼容、回环监听、独立授权、内容 SHA、历史和回滚 |
| Android | arm64-v8a 真机 APK，x86_64 模拟器 APK；minSdk 24；Flutter 3.50.4 | ABI、独立令牌、文件预览、撤销、安全配置、真机网络；x86_64 模拟器不能替代 ARM64 真机 |

归档服务与 PC/Android 协议一起更新，先备份并升级服务器；旧客户端/凭据可能不兼容。iroh 版本锁定 1.7.0（仅自建中继），Rust 使用仓库 Cargo.lock 且构建 --locked；Flutter 产物保存实际 pubspec.lock 以供审计。Flutter 锁文件由 3.50.4 的候选依赖审查生成，以产物 SHA-256 核验后提交；后续构建、专项和安全审查使用 --enforce-lockfile，避免隐式重解析，仍不能承诺完全可重现构建；正式签名前冻结工具链，重新检查安全公告及当前签名状态。不得用自动升级全部依赖代替复核。

## 精确候选证据

1. 在用户批准后，以单个明确候选完整 Git SHA 运行 Build & Verify。该工作流也会在 main/master 推送触发，所以合并本身必须获得明确审批。保留候选的 commit、GitHub Actions run ID 和测试报告。
2. 四份 Actions artifact（Windows、Linux、Android arm64、Android x86_64）随包携带 artifact-manifest.json。清单记录同仓库、完整提交、run ID、run attempt、产物类型和每份文件实际字节数、SHA-256；APK 验证原生库目录及 ELF64 machine，附已解析依赖锁。清单和校验可发现误取、缺失或损坏，**不是签名或发布来源的独立密码学证明**；需配合 GitHub 权限、真实运行来源及最终签名校验。
3. 「Artifact Integration Lab」只能手动运行，必须输入批准的 Build & Verify run ID 和完整 SHA；输入需等于启动实验的 Git 引用 SHA。先核对同仓库 Build & Verify 已完成成功、head SHA 完全相同；各 job 下载后重算清单与 bytes，再启动实际程序。旧默认历史 run 已移除。同一 run 的失败重试可能保留上一 attempt 成功产物，只允许相同 run 和 SHA 且 attempt 不晚于当前成功 run；不同 run 绝不混用。Android 两个 ABI 的 pubspec.lock 必须相同。
4. 实验分开报告 Linux HTTP、Windows 实际进程、Android x86_64 预览/授权/诊断与撤销，失败不算通过；测试只用随机临时凭据与合成文件及回环、ADB reverse。结果保留候选 SHA/run ID，避免上传包含凭据的日志或完整 UI dump。真机和物理网络另验，不能从模拟器或存档能力推断 P2P 直连。

## 发布前仍未满足的门禁

- 合并审批：候选需与最新 main 核对。目前 main 有独立路线图/协作说明变更，保留用户现行 ROADMAP.md 和 CONTRIBUTING.md，解决差异再审批合并，不强推或覆盖用户档案。
- 完整构建、校验、实际运行和安装；收集 Windows/Android/Linux 对应版本、最低支持 OS、正式签名/发行渠道、依赖安全复核结果。
- 单独在同一 Wi-Fi 的 Windows + Android 实体验证首次共享、扫码批准和打开临时文件，后验权限撤销；检查明暗/缩放/键盘/TalkBack。
- 真实自有 HTTPS 归档和私有 relay（用户批准的香港或国内服务器），异地蜂窝、断线、传输完整性、离线存档、权限及备份恢复；参见 [OPERATIONS_RUNBOOK.md](OPERATIONS_RUNBOOK.md)。
- 正式发布必须有签名、校验值、兼容范围、已知限制、发行说明、升级和回滚证据；现有清单、静态流程测试不等于真实产物验证。

## 回滚原则

出现数据损坏、授权绕过、明文公网、更新覆盖原配置、版本不匹配或回归失败时停止发行。保留失败候选与证据，停写入、备份受控状态，在隔离副本验证旧版本与格式兼容后恢复一致备份。禁止直接降级读取不了新格式的数据，禁止删除用户的历史、存档或授权状态。无需部署公共中继。
