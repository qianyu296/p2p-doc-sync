# #34-B · 手机选择文件 / 系统分享接收：私有暂存桥

本工作包只提供 Android SAF 和系统分享接收的本机暂存、确认领取及清理能力，不接入 `main.dart`、上传按钮、传输 UI、远端存档或 PC 回传。发布前须完成 #33 稳定后的用户确认界面及传输接入；**系统分享选择 Doc Sync 不等于授权上传**。

## Android 安全与生命周期

- 从应用显式调用 `ACTION_OPEN_DOCUMENT + CATEGORY_OPENABLE + EXTRA_ALLOW_MULTIPLE`；现有 MainActivity 新增 `ACTION_SEND` / `ACTION_SEND_MULTIPLE` 附件过滤器，保留原 launcher、#31 导出 FileProvider/CREATE_DOCUMENT 和 APK updater。纯文本/网页链接分享没有有效附件流，明确拒绝。
- 仅接受系统传入的 `content://` 附件 URI、Intent 临时读取标志及实际 URI 读取授权（`checkUriPermission`）；拒绝 file/network URI、自己的私有 provider、无 grant 或错误类型。不给自己申请宽泛存储/媒体权限，不申请持久授权，不读取 `_data` 路径，也不保存/撤销/删除提供方的源文件。对 API 33+ 使用类型安全 Parcelable 读取，旧 API 走兼容分支。
- 冷启动和 `onNewIntent` 的 share 附件在转交 Flutter 前由本机桥隔离；Flutter 插件和深链只见清理后的 MainActivity Intent。Activity 重建状态避免重复消费旧 Intent；选择器采用独立请求码，拒绝迟到的旧选择器响应。`inboundChanged` 只有无数据的本地通知，启动/回前台时 Dart 必须主动读取队列，避免丢掉通知。
- 每批最多 16 个附件，整个私有暂存最多 16 批、64 个文件、实际内容合计 10 GiB；单文件最多 10 GiB，至少保留 128 MiB 可用空间。一次只处理一个导入/存储任务，不排无限外部 Intent 队列；忙碌时仅提示稍后重选/重分享。通过 ContentResolver 流式读实际字节与完整 SHA-256，不使用提供方 SIZE 作为可信大小，不在内存载入整文件。显示名保留中文/Unicode，拒绝或替换路径分隔、Windows 设备名、ADS、隐藏内部名、控制/伪装字符，限定 UTF-8 字节并区分批内重复名称。物理文件名使用生成的 blob 编号，不使用发送者路径。
- 专用 `Context.noBackupFilesDir/archive-upload`（不在 Git/外部下载、预览、分享、续传或 APK 目录）。批次先写独占 `.building-<id>`，流、哈希、文件大小和 manifest 都完成并 sync 后原子改名 `ready-<id>`；过程失败清理自己生成的临时文件，不公开半截文件。进程中断后下次扫描仅回收已知未发布 building 目录，保留 ready/claimed；未知/损坏/符号链接记录拒绝处理，不自动删除。已确认批次持久保留以便上传续传，只有明确 discard/delete 操作清理，容量用满提示先清理队列。
- 取消是请求，不保证恶意/挂起的 ContentProvider 立即返回。使用 CancellationSignal 和关闭活动输入流（后台线程），每次有界读取/写入及原子发布前复核。30 分钟导入超时触发取消；若提供方不配合，要等系统 IO 结束，仍不会发布已取消的批次。若原子发布先完成，保留 ready 批次，用户明确丢弃。文件没有上传到任何网络。

## Dart 接入契约（等待 #33）

使用 `AndroidInboundDocuments`（`lib/inbound_documents.dart`）：

| 方法 | 含义 |
|---|---|
| `setOnChanged(listener)` | 仅通知队列变化，无外部 URI/本机路径；一套 app 级监听，启动、前台恢复、收到通知时读取 |
| `pickFiles()` | 系统文件选择，返回仅包含安全显示名、实际大小、SHA-256 的 pending 批次；取消为 null |
| `listBatches()` | 本地 ready/claimed 批次摘要、有限错误类别；不返回文件路径 |
| `claimBatch(batchId)` | **UI 明确确认后**领取该批次，重新校验每个暂存文件完整 SHA-256/大小，再将 ready 转为 claimed；只返回应用私有根及生成 blob 的路径。已 claimed 的批次可显式重开、再次验证，不自动上传 |
| `discardPending(batchId)` | 用户明确放弃尚未确认批次，只清理对应 ready 私有目录 |
| `deleteClaimed(batchId)` | 确认该批次所有上传任务已停止/完成后明确释放私有源；不得在传输读取文件时调用。不删除远端存档文件或来源文档 |
| `cancelImport()` | 取消尚未完成的系统选择/本地读取；返回 requested/none/alreadyStaged，不虚报清理。若已 staged，按用户决定显式 discard |

必须在 UI 明确显示目标归档、文件列表、实际总大小、上传权限、目标路径并确认后，才领取批次并调用 #34-A 的 `ArchiveUploadService.prepareUpload(stagedFile: record.stagedFile, uploadRoot: batch.uploadRoot, relativePath: confirmedPath)`，随后显式上传。不从用户分享默默发往 PC、自建中继或存档。领取不是授权；每次传输仍由 #34-A 核对当前非 admin、read+upload 独立凭据、owner/目标/文件校验及 guarded 服务端协议。对于跨进程恢复，UI 私有任务存储按 batchId、原目标和 resumeFingerprint 做绑定，每批多个文件独立任务；等待所有任务结束后才能释放 claimed 暂存。若存在未确认的先前上传，先重试同一 job 或核对，不自动转移到其他目标。

仅分享接收后还没接入用户确认 UI 时，不应发布此功能。原生桥从不保存 credential/URL/provider 路径或把这些写进错误；Dart 不展开原生详细异常。

## 验证

- `flutter test --no-pub test/inbound_documents_test.dart test/archive_upload_service_test.dart`：Dart 本地 API、结果结构、路径与计数边界、通知/取消和存档回执协议。
- `python3 -m unittest discover -s mobile-app -p test_android_update_overlay.py -v`（仓库根）：生成脚手架 overlay 幂等，保留原 launcher/两个受限 provider、更新/导出原入口，并拒绝未知 share 过滤器。现有 ci-build 应用这一个 overlay；artifact integration lab 安装精确已构建 APK，无第二套 Android 脚手架，不能绕过 overlay。
- Kotlin SDK 36 + Flutter embedding 类型编译全部 overlay Kotlin 文件，纯 JVM `test/native/InboundDocumentPolicyTest.kt` 与 `InboundDocumentPolicy.kt` 一起编译运行，验证 Unicode/路径/重复名及真实 bytes/hash、容量、取消、停滞输入。
- 实际 SAF/相册/微信附件分享冷/暖启动、权限过期、进程被杀、中断/清理、未知大小/错误 provider、中文/重复名、大文件与空间不足、最终目标确认及只读/授权存档上传仍须集成 APK/Android 实机验收；纯 JVM/Dart/编译不能代替。
