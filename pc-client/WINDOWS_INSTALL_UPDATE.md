# Windows 安装与更新（正式发布通道）

## 用户操作

- Windows 用户只需要下载 `p2p-doc-sync-windows-x64-setup.exe`。安装程序为 Tauri NSIS、当前用户安装模式，无需为安装本应用授予管理员权限。其他 `.sig`、`latest.json` 是程序自动校验更新使用的文件，不需要用户下载；Android APK 则只用于安卓。Windows 归档服务不会内嵌到桌面安装包。
- 若从 `v0.1.0-rc.1` 的旧 ZIP/便携 `pc-client.exe` 迁移，先在旧程序托盘菜单退出旧程序，再运行新的安装包。不要删除 `%APPDATA%\p2p-doc-sync` 中的配置、设备身份或任务记录。不需要卸载或重置配对；新的安装程序使用同一应用标识 `com.local.p2pdocsync` 和同一应用私有目录。原本已启用的开机自启会更新到新程序的路径，不会自动启用此前关闭的自启。Windows 本机验收仍需实际核对这些状态。
- 正式安装版启动 3 秒后并每 6 小时检查 GitHub 正式版本，即使托盘运行、页面隐藏也检查。设置旁的小红点表示发现可用的正式更新；「设置 → 关于与更新」可手动检查，显示当前和最新版本及下载安装进度。
- 只有点击「下载并安装更新（自动重启）」才下载；后台检查绝不自动安装。下载、签名或版本不匹配会拒绝升级；安装前再次确认仍是用户所看到的版本。如已发布不同版本，重新显示该版本，等待再次点击。建议等待当前同步结束，随后软件将退出并由 Tauri 的 NSIS 更新安装流程自动重启。原配置、身份及同步队列不应被清除；被中断的同步任务由既有持久化任务流程恢复。
- Windows Authenticode/SmartScreen 信任与本项目的更新签名是不同的系统。没有正式 Windows 代码签名凭据前，新安装程序可能有系统提示；不能将 Tauri 更新签名当作 Windows 代码签名认证。

## 构建与发布约束

- Windows x64：固定 CLI `@tauri-apps/cli@2.13.1`（该版本确实在 `tauri build` 生成的更新签名可信注释里嵌入应用版本）。Rust updater 固定 `tauri-plugin-updater = 2.14.1`，支持 `requireSignedVersion`。不使用 FlowLens 自定义 PowerShell 下载执行的方法；只借鉴 NSIS、红点和更新/重启交互。
- `Cargo.toml` 工作区版本、`pc-client/package.json`、`src-tauri/tauri.conf.json` 和 `v{version}` tag 必须一致。正式更新通道只使用 GitHub 的稳定/latest release，不接受 prerelease、降级、相同版本或将 signed 旧安装包冒充新版本。签名文件中必须有经过签名验证的 `version:<version>` 字段。
- 维护者应在自己的可信环境保管长期更新密钥，CI 通过受控 Secrets 注入 `TAURI_SIGNING_PRIVATE_KEY`/`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`；与之匹配的公钥通过 `DOC_SYNC_UPDATER_PUBKEY` 注入 Rust 构建，同时合入 Tauri 构建配置 `plugins.updater.pubkey`。私钥不得提交、分发、打印或放进客户端。密钥缺席的测试构建可以普通安装运行，但更新按钮禁用；不得把它冒充可自动升级的正式版本。
- 默认 `bundle.createUpdaterArtifacts=false` 避免常规开发构建需要生产签名密钥。正式构建生成临时 JSON 配置覆盖（不提交）`{"bundle":{"createUpdaterArtifacts":true},"plugins":{"updater":{"pubkey":"<同一公钥的 Base64 内容>"}}}`，并在 `pc-client` 下执行 `npx --yes @tauri-apps/cli@2.13.1 build --bundles nsis --ci --config <临时 JSON 路径> -- --locked`。仅正式签名流程覆盖。可从工作区 `target/release/bundle/nsis` 取相同产出的 `*-setup.exe` 和 `*-setup.exe.sig`，复制/重命名为规定的发布文件名（不要改变 EXE 内容）。
- 发布前实际验签：将 Tauri 公钥和 `.sig` 各自从 Base64 解码到临时文件，`minisign -Vm p2p-doc-sync-windows-x64-setup.exe -p public.minisign -x setup.minisig` 验证签名，再核对已验证签名中的 `version:<version>`。Tauri CLI 对 key number 不匹配只发出警告，不可把生成 `.sig` 等同验签通过。任何错误、版本不符、密钥不匹配都必须阻断正式发布。
- `latest.json` 采用 Tauri 官方静态格式，`platforms.windows-x86_64.signature` 为完整 `.sig` 文件的 Base64 内容（不要再次编码）：

```json
{
  "version": "0.1.1",
  "notes": "发布说明",
  "pub_date": "2026-12-31T00:00:00Z",
  "platforms": {
    "windows-x86_64": {
      "url": "https://github.com/qianyu296/p2p-doc-sync/releases/download/v0.1.1/p2p-doc-sync-windows-x64-setup.exe",
      "signature": "<同名 .sig 文件内容>"
    }
  }
}
```

必须是绑定实际 `v{version}` 标签的 HTTPS 下载地址，文件名称固定；不得指向用户指定地址、任意镜像、第三方仓库、可变 latest 文件或 HTTP。先校验真实资产，再公开正式 release；用户仅点 setup.exe，客户端从 `/releases/latest/download/latest.json` 拉取机器更新清单。对已有正式安装版保持同一公钥；密钥丢失或轮换需要独立迁移计划，不能静默改 key。版本号必须单调递增。

## 实际验收门禁

1. Windows 干净用户：下载 setup.exe 安装，应用有正常开始菜单入口；运行时仅安装桌面客户端，未自动创建后台服务端。
2. 为测试专门生成与生产完全隔离的临时 updater keypair，构建版本 N 与更高的 N+1（仅用于隔离测试且不得公开临时密钥/测试候选）；验证 N+1 正确签名、签名版本、实际安装与自动重启，配置、已配对设备、选中的共享目录及待同步队列不变。首次便携迁移测试先退出旧程序。
3. 负向验收：未签名、签名不匹配、损坏文件、签名显示旧版本但清单谎报新版本、HTTP/外仓库地址、签名版本降级、下载中断、用户没有点击安装均不得运行安装器。测试未授权同时点击、更新版本发生变化和两个点击竞争情形。
4. `desktop-ui-test.cjs` 在实际前端入口的隔离模拟后端中覆盖红点、点击精确版本、下载进度、签名错误提示和无公钥禁用；`desktop_update_policy.rs` 精确验证 URL/跳转/版本及按钮选定版本的纯逻辑。实际 Windows NSIS 安装和重启验收需 Windows runner/设备，不能仅凭前端模拟宣称通过。

参考：[官方 Tauri v2 updater](https://v2.tauri.app/plugin/updater/)、[Windows installer](https://v2.tauri.app/distribute/windows-installer/)、[tauri-plugin-updater 2.14.1](https://docs.rs/tauri-plugin-updater/2.14.1/tauri_plugin_updater/)。
