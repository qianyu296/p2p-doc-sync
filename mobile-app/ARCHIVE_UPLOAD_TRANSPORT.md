# #34-A · 手机存档上传协议与接入约定

这是独立传输层，不是上传 UI、系统分享接收、P2P 写入或远程正式部署。仍需 #31/#32/#33 的界面/传输管理稳定后接入，且须在真实归档服务器与 Android 实机验收。

## 入口

1. 用户选择并确认**当前归档服务和目标相对路径**，明确本次只写入存档（不自动尝试电脑或其它服务器）。
2. 从可信 Android 文件选择/分享接收流程把文件有界流式复制到应用私有目录下的专用 `archive-upload` 暂存根。必须由应用自己的私有存储目录生成这个根；名称本身不能证明 OS 私有权限。它不是 `archive-resume`、`p2p-resume`、预览/分享或更新包目录，也不能是公开 Downloads。不要传外部 content URI、公共文件路径或不可信提供者路径。文件名净化并确认后形成合法相对路径；服务端仍执行 Rust 沙箱边界验证。
3. 使用现有已验证的独立归档配置构造 `ArchiveUploadService(baseUrl: ..., authToken: ...)`，只在用户明确确认后调用：

```dart
final cancellation = ArchiveUploadCancellation();
final job = await service.prepareUpload(
  stagedFile: privateSnapshot,
  uploadRoot: privateUploadRoot,
  relativePath: confirmedArchivePath,
  cancellation: cancellation,
);
// 与已确认目标/暂存文件一并在私有任务存储中记录 job.resumeFingerprint；不写日志。
// 仅当前绑定匹配才重建同一任务，持久化工作另行完成。
final receipt = await service.upload(
  job,
  cancellation: cancellation,
  onProgress: updateUploadTask,
);
```

- `prepareUpload` 重新 GET session，要求非管理员、独立设备 ID、同时具备 read/upload，绑定精确 URL+凭据+owner 与路径、SHA-256、大小。拒绝管理员 Token、只读/仅写授权及不安全路径。源文件必须在任务完成、取消或明确放弃前维持不可变；本 helper 不负责本地暂存的命名、容量限额合计、清理或持久化。
- `upload` 再核对 owner 与已绑定目标，重读断点前缀和同一个打开的源句柄并校验完整 SHA-256，在确认正确前不会 finish。分块最大 4 MiB、响应最多 64 KiB，始终 HTTPS（仅测试/本机回环允许 HTTP），不跟随重定向、不打日志、不降级、不回退其他目标。
- 使用现有 `POST /api/files/upload-resume/start`（`guarded:true, base_sha256:null`，无管理员预览字段）、`POST .../chunk/{id}?offset=N`（精确 Content-Length 和每块 SHA-256）、`POST .../finish/{id}`。只接受经过校验的服务端已确认偏移，末尾验证/提交之前不显示完成。已有不同内容返回冲突，不能默默覆盖；已有完全相同内容可以安全确认。
- `ArchiveUploadProgress.acknowledgedBytes/totalBytes/resumedBytes/phase` 对应传输列表：starting、uploading（仅服务端确认字节）、verifying（完整暂存不等于发布）、reconciling（提交响应丢失，正在核对）、complete（确认发布/相同内容已存在）。`ArchiveUploadReceipt.confirmedByStart` 为 true 时没有新的 quota 回执，刷新原有配额接口即可。
- 断流、分块回执丢失：同一 job 在用户重试后从服务端实际确认 offset 继续，禁止把已发送但未确认的字节当作已上传。提交响应丢失/无效：仅允许一次完全相同的 guarded start 校验已发布相同字节，不自动补 finish；仍不明确的错误含 `mayHaveCommitted=true`，不得显示“未上传”或删除远端文件。
- `ArchiveUploadCancellation` 每次活动任务独立创建；调用 `cancel()` 关闭实际 HTTP 客户端并结束局部读取，尝试通过 `DELETE /api/upload-resume/{id}` 丢弃已知同一 owner 的私有暂存。若任务已停止，用 `cancelPending(job)` 再尝试清理。只删除服务器私有暂存，不删除公开归档文件或本机暂存源；失权、网络失败、忙碌及未知 ID 都标记 cleanup 未确认，完成响应不明确时保留 mayHaveCommitted。未知 start ID 不通过再次 start 猜测（会产生写操作）；服务端原有 7 天 TTL 回收暂存。
- 同一进程内的 `ArchiveUploadJob` 可以原样重试。跨进程需由 UI 自己在私有持久化任务记录中保留原暂存文件、目标路径、原 `resumeFingerprint`；用户确认恢复后，通过 `prepareUpload(..., expectedResumeFingerprint: saved)` 重建，先于任何 HTTP 请求验证原 URL+凭据摘要（拒绝换域名/换令牌），再重新计算 SHA-256/大小/owner/目标路径承诺并核对，不得在 mismatch 后擅自创建新任务。指纹只用作本地任务绑定，不代替 GET session 或服务器授权。不要记录令牌、原始 URL、路径、fingerprint 到日志或导出诊断。重建任务缺少内存回执，取消时会保守提示此前可能有远端暂存或提交，不凭空声称清理成功。当前不提供跨进程持久化实现。UI 应阻止同一目标路径存在未解决的重复任务；当前同一 isolate 的活动请求有本地互斥，服务端仍负责真实 path/owner 锁。

## 验证

独立 Flutter loopback tests: `flutter test --no-pub test/archive_upload_service_test.dart`。真实 HTTP 请求校验授权、长度/哈希、分块与续传、错误分类、冲突、无重定向、取消、提交回执丢失和私有指纹重建；模拟服务不代表真实 Rust/Android 真机验收。后续接入现有 CI 测试列表，并补上真实服务器 upload 权限、断线/恢复、同名冲突、容量上限和 Android 生命周期测试。
