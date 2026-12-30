import 'dart:convert';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:path_provider/path_provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'api_client.dart';
import 'download_service.dart';
import 'models.dart';
import 'preview_page.dart';
import 'qr_scan_page.dart';
import 'rust_bridge.dart';
import 'secure_credentials.dart';

void main() {
  runApp(const P2pDocSyncApp());
}

class P2pDocSyncApp extends StatelessWidget {
  const P2pDocSyncApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'P2P 文档同步',
      theme: ThemeData(
        useMaterial3: true,
        colorSchemeSeed: const Color(0xFF0969DA),
      ),
      home: const HomePage(),
    );
  }
}

class HomePage extends StatefulWidget {
  const HomePage({super.key});

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> {
  int _tabIndex = 0;

  final _serverUrlController = TextEditingController();
  final _tokenController = TextEditingController();

  String? _rustVersion;
  bool _loadingCloud = false;
  bool _loadingLan = false;
  String? _cloudError;
  String? _lanError;

  QuotaStatus? _quota;
  List<FileEntry> _cloudFiles = const [];
  List<PeerStatus> _onlinePeers = const [];
  PeerStatus? get _onlinePc => selectOnlinePeer(
      _onlinePeers, _pairedPc, _serverUrlController.text);
  final Set<String> _activeDownloads = {};
  bool _autoCleanup = false;

  LanQrPayload? _pairedPc;
  List<FileEntry> _lanFiles = const [];

  @override
  void initState() {
    super.initState();
    _initialize();
  }

  Future<void> _initialize() async {
    final version = RustBridge.getVersion();
    if (version != null) {
      try {
        final key = await SecureCredentials.loadNodeKey();
        try {
          RustBridge.setNodeKey(key);
          _rustVersion = version;
        } finally {
          key.fillRange(0, key.length, 0);
        }
      } catch (_) {
        _rustVersion = null;
        _lanError = '受保护设备身份不可用，请修复安全存储后重试';
      }
    }
    if (mounted) await _loadPrefs();
  }

  Future<void> _loadPrefs() async {
    final prefs = await SharedPreferences.getInstance();
    final savedUrl = prefs.getString('server_url');
    final savedPair = prefs.getString('paired_pc');

    if (savedUrl != null && savedUrl.isNotEmpty) {
      try {
        validateArchiveUrl(savedUrl);
        _serverUrlController.text = savedUrl;
      } on FormatException {
        await prefs.remove('server_url');
      }
    }
    try {
      final savedToken = await SecureCredentials.loadArchiveToken(
          prefs, _serverUrlController.text.trim());
      if (savedToken != null) _tokenController.text = savedToken;
    } catch (_) {
      _cloudError = '安全存储中的存档凭据不可用，请重新配置';
      _tokenController.clear();
    }
    if (savedPair != null && savedPair.isNotEmpty) {
      try {
        final metadata = jsonDecode(savedPair) as Map<String, dynamic>;
        final pair = LanQrPayload.fromJson(metadata);
        var token = await SecureCredentials.readPeerToken(pair.irohNodeId);
        if (token == null && isValidAccessToken(pair.token)) {
          await SecureCredentials.writePeerToken(pair.irohNodeId, pair.token);
          token = pair.token;
        }
        if (token == null || !isValidAccessToken(token)) {
          await prefs.remove('paired_pc');
        } else {
          // Store only non-secret metadata in preferences.
          await prefs.setString('paired_pc',
              jsonEncode({...pair.toJson(), 'token': ''}));
          _pairedPc = LanQrPayload.fromJson({...metadata, 'token': token});
        }
      } catch (_) {
        _pairedPc = null;
        _lanError = '受保护配对信息不可用，请重新配对';
      }
    }

    if (mounted) setState(() {});
    await _refreshCloud();
  }

  Future<void> _saveSettings() async {
    try {
      validateArchiveSettings(
        _serverUrlController.text.trim(), _tokenController.text.trim());
    } on FormatException catch (e) {
      _showSnack(e.message);
      return;
    }
    try {
      final prefs = await SharedPreferences.getInstance();
      final url = _serverUrlController.text.trim();
      await SecureCredentials.saveArchiveToken(url, _tokenController.text.trim(), prefs);
      if (!await prefs.setString('server_url', url)) {
        throw const FormatException('服务器地址未能保存');
      }
      _onlinePeers = const [];
      _cloudFiles = const [];
      _quota = null;
      _showSnack('服务器配置已安全保存');
      await _refreshCloud();
    } catch (_) {
      _showSnack('安全存储保存失败，未确认服务器配置');
    }
  }

  ArchiveApiClient get _api => ArchiveApiClient(
        baseUrl: _serverUrlController.text.trim(),
        authToken: _tokenController.text.trim(),
      );

  Future<void> _refreshCloud() async {
    setState(() {
      _loadingCloud = true;
      _cloudError = null;
    });
    try {
      final results = await Future.wait([
        _api.getQuota(),
        _api.listFiles(),
        _api.listPeers(),
        _api.getCleanupSettings(),
      ]);
      final peers = results[2] as List<PeerStatus>;
      final online = peers.where((p) => p.online).toList();
      final cleanup = results[3] as CleanupSettings;
      setState(() {
        _quota = results[0] as QuotaStatus;
        _cloudFiles = results[1] as List<FileEntry>;
        _onlinePeers = online;
        _autoCleanup = cleanup.autoCleanupEnabled;
      });
    } catch (e) {
      if (mounted) {
        setState(() {
          _cloudError = e.toString();
          _onlinePeers = const [];
        });
      }
    } finally {
      if (mounted) setState(() => _loadingCloud = false);
    }
  }

  Future<void> _toggleCleanup(bool enabled) async {
    try {
      final res = await _api.setCleanupSettings(enabled: enabled);
      setState(() => _autoCleanup = res.autoCleanupEnabled);
      _showSnack(res.autoCleanupEnabled
          ? '已开启自动清理 3 天前文档（按 mtime）'
          : '已关闭自动清理（默认永久存档）');
    } catch (e) {
      _showSnack('更新失败: $e');
    }
  }

  Future<void> _deleteCloudFile(FileEntry file) async {
    try {
      final updated = await _api.deleteFile(file.relativePath);
      setState(() {
        _quota = updated;
        _cloudFiles.removeWhere((f) => f.relativePath == file.relativePath);
      });
      _showSnack('已从服务器删除: ${file.fileName}');
    } catch (e) {
      _showSnack('删除失败: $e');
    }
  }

  Future<void> _openCloudFile(FileEntry file) async {
    final key = 'cloud:${file.relativePath}';
    if (!_activeDownloads.add(key)) return;

    File? destination;
    var previewOpened = false;
    try {
      final api = _api;
      final routes = planDownloadRoutes(
        rustAvailable: _rustVersion != null,
        paired: _pairedPc,
        onlinePeers: _onlinePeers,
        serverUrl: api.baseUrl,
        serverToken: api.authToken,
      );
      destination =
          await createPreviewDestination(await getTemporaryDirectory(), file.fileName);
      final destPath = destination.path;
      final usedRoute = await downloadWithFallback(
        routes: routes,
        file: file,
        destPath: destPath,
        archive: api,
        p2pTransfer: RustBridge.p2pDownloadFile,
        onAttempt: (route) => _showSnack('正在下载 (${_routeLabel(route)})...'),
      );

      if (!mounted) return;
      previewOpened = true;
      await Navigator.push(
        context,
        MaterialPageRoute(
          builder: (_) => PreviewPage(
            title: file.fileName,
            localPath: destPath,
            routeLabel: _routeLabel(usedRoute),
          ),
        ),
      );
    } catch (e) {
      _showSnack('下载/打开失败: $e');
    } finally {
      _activeDownloads.remove(key);
      // Successful previews remain in the app cache for external file viewers.
      if (!previewOpened && destination != null) {
        try {
          await destination.parent.delete(recursive: true);
        } on FileSystemException {
          // Cache cleanup is best-effort after a failed download.
        }
      }
    }
  }

  String _routeLabel(String route) {
    switch (route) {
      case 'LanDirect':
        return '局域网地址优先 (P2P)';
      case 'WanP2p':
        return '跨网 P2P';
      default:
        return '服务器 10GB 存档';
    }
  }

  Future<void> _scanAndPairLan() async {
    final raw = await Navigator.push<String>(
      context,
      MaterialPageRoute(builder: (_) => const QrScanPage()),
    );
    if (raw == null || raw.isEmpty) return;

    try {
      final payload = _rustVersion != null
          ? RustBridge.parseQr(raw)
          : LanQrPayload.fromJson(jsonDecode(raw) as Map<String, dynamic>);

      if (!isValidAccessToken(payload.token)) {
        throw const FormatException('配对凭据不安全，请在电脑端重新配置后扫描');
      }
      final prefs = await SharedPreferences.getInstance();
      await SecureCredentials.writePeerToken(payload.irohNodeId, payload.token);
      if (!await prefs.setString('paired_pc',
          jsonEncode({...payload.toJson(), 'token': ''}))) {
        throw const FormatException('配对信息保存失败');
      }
      if (payload.serverUrl != null && payload.serverUrl!.isNotEmpty) {
        // A LAN pairing need not have a usable archive URL. Never copy a
        // clear-text remote address into the authenticated archive client.
        try {
          validateArchiveUrl(payload.serverUrl!);
          if (_serverUrlController.text.trim() != payload.serverUrl) {
            // Never send a token for the previous archive to a new origin.
            _tokenController.clear();
            await prefs.remove('auth_token');
            _onlinePeers = const [];
            _cloudFiles = const [];
            _quota = null;
          }
          _serverUrlController.text = payload.serverUrl!;
          await prefs.setString('server_url', payload.serverUrl!);
        } on FormatException {
          _showSnack('配对成功；归档地址请另行填写 HTTPS 地址');
        }
      }

      setState(() => _pairedPc = payload);
      _showSnack('已配对电脑: ${payload.deviceName}');
      await _refreshLanFiles();
    } catch (e) {
      _showSnack('配对失败: $e');
    }
  }

  Future<void> _refreshLanFiles() async {
    final pc = _pairedPc;
    if (pc == null) return;
    setState(() {
      _loadingLan = true;
      _lanError = null;
    });
    try {
      final files = await RustBridge.p2pListFiles(
        nodeId: pc.irohNodeId,
        lanAddrs: pc.lanAddrs,
        token: pc.token,
      );
      files.sort((a, b) => b.modifiedAt.compareTo(a.modifiedAt));
      setState(() => _lanFiles = files);
    } catch (e) {
      setState(() => _lanError = e.toString());
    } finally {
      if (mounted) setState(() => _loadingLan = false);
    }
  }

  Future<void> _openLanFile(FileEntry file) async {
    final pc = _pairedPc;
    final key = 'lan:${file.relativePath}';
    if (pc == null || !_activeDownloads.add(key)) return;
    File? destination;
    var previewOpened = false;
    try {
      destination =
          await createPreviewDestination(await getTemporaryDirectory(), file.fileName);
      final destPath = destination.path;
      _showSnack('正在通过局域网 P2P 下载...');
      final bytes = await RustBridge.p2pDownloadFile(
        nodeId: pc.irohNodeId,
        lanAddrs: pc.lanAddrs,
        token: pc.token,
        relativePath: file.relativePath,
        destPath: destPath,
      );
      if (bytes < 0 || await destination.length() != bytes) {
        throw const FileSystemException('P2P 下载大小校验失败');
      }
      if (!mounted) return;
      previewOpened = true;
      await Navigator.push(
        context,
        MaterialPageRoute(
          builder: (_) => PreviewPage(
            title: file.fileName,
            localPath: destPath,
            routeLabel: _routeLabel('LanDirect'),
          ),
        ),
      );
    } catch (e) {
      _showSnack('P2P 下载失败: $e');
    } finally {
      _activeDownloads.remove(key);
      if (!previewOpened && destination != null) {
        try {
          await destination.parent.delete(recursive: true);
        } on FileSystemException {
          // Cache cleanup is best-effort.
        }
      }
    }
  }

  Future<void> _uploadToPc() async {
    final pc = _pairedPc;
    if (pc == null) return;
    final picked = await FilePicker.platform.pickFiles();
    if (picked == null || picked.files.single.path == null) return;

    final localPath = picked.files.single.path!;
    try {
      _showSnack('正在上传至电脑 MobileUploads/ ...');
      final saved = await RustBridge.p2pUploadFile(
        nodeId: pc.irohNodeId,
        lanAddrs: pc.lanAddrs,
        token: pc.token,
        localPath: localPath,
      );
      _showSnack('上传成功: $saved');
      await _refreshLanFiles();
    } catch (e) {
      _showSnack('上传失败: $e');
    }
  }

  void _showSnack(String msg) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(msg)));
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        title: const Text('P2P 文档同步'),
        actions: [
          if (_tabIndex == 0)
            IconButton(
              icon: const Icon(Icons.refresh),
              onPressed: _refreshCloud,
            ),
          if (_tabIndex == 1 && _pairedPc != null)
            IconButton(
              icon: const Icon(Icons.refresh),
              onPressed: _refreshLanFiles,
            ),
        ],
      ),
      body: IndexedStack(
        index: _tabIndex,
        children: [
          _buildCloudTab(),
          _buildLanTab(),
          _buildSettingsTab(),
        ],
      ),
      bottomNavigationBar: NavigationBar(
        selectedIndex: _tabIndex,
        onDestinationSelected: (idx) => setState(() => _tabIndex = idx),
        destinations: const [
          NavigationDestination(
              icon: Icon(Icons.cloud_done_outlined), label: '文档库'),
          NavigationDestination(
              icon: Icon(Icons.qr_code_scanner), label: '局域网'),
          NavigationDestination(icon: Icon(Icons.settings), label: '设置'),
        ],
      ),
    );
  }

  Widget _buildCloudTab() {
    final quota = _quota;
    final barColor = quota == null
        ? Colors.blue
        : quota.isFull
            ? Colors.red
            : quota.warningReached
                ? Colors.amber
                : Colors.green;

    return RefreshIndicator(
      onRefresh: _refreshCloud,
      child: ListView(
        padding: const EdgeInsets.all(16),
        children: [
          Card(
            child: Padding(
              padding: const EdgeInsets.all(14),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    children: [
                      Icon(
                        _onlinePc != null ? Icons.computer : Icons.cloud_queue,
                        color: _onlinePc != null ? Colors.green : Colors.grey,
                        size: 20,
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          _onlinePc != null
                              ? '电脑在线 (${_onlinePc!.deviceId}) · 优先走 P2P'
                              : _onlinePeers.isNotEmpty
                                  ? '未匹配到唯一电脑 · 从服务器存档下载'
                                  : '电脑离线 · 从 10GB 服务器存档下载',
                          style: const TextStyle(fontWeight: FontWeight.w600),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 10),
                  if (quota != null) ...[
                    LinearProgressIndicator(
                      value: quota.ratio,
                      color: barColor,
                      minHeight: 8,
                      borderRadius: BorderRadius.circular(4),
                    ),
                    const SizedBox(height: 6),
                    Text(
                      '服务器空间: ${(quota.usedBytes / (1024 * 1024)).toStringAsFixed(2)} MB / ${(quota.limitBytes / (1024 * 1024 * 1024)).toStringAsFixed(1)} GB'
                      '${quota.isFull ? '（已满）' : quota.warningReached ? '（超过 90%）' : ''}',
                      style: TextStyle(fontSize: 12, color: barColor),
                    ),
                  ],
                ],
              ),
            ),
          ),
          if (_cloudError != null)
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 12),
              child: Text('连接服务器失败: $_cloudError',
                  style: const TextStyle(color: Colors.red)),
            ),
          if (_loadingCloud && _cloudFiles.isEmpty)
            const Padding(
              padding: EdgeInsets.all(32),
              child: Center(child: CircularProgressIndicator()),
            ),
          if (!_loadingCloud && _cloudFiles.isEmpty && _cloudError == null)
            const Padding(
              padding: EdgeInsets.all(32),
              child: Center(child: Text('服务器暂无存档文档')),
            ),
          for (final file in _cloudFiles)
            Card(
              child: ListTile(
                leading: const Icon(Icons.insert_drive_file_outlined),
                title: Text(file.fileName),
                subtitle: Text('${file.relativePath} · ${file.formattedSize}'),
                trailing: IconButton(
                  icon: const Icon(Icons.delete_outline, color: Colors.red),
                  onPressed: () => _deleteCloudFile(file),
                ),
                onTap: () => _openCloudFile(file),
              ),
            ),
        ],
      ),
    );
  }

  Widget _buildLanTab() {
    final pc = _pairedPc;
    return ListView(
      padding: const EdgeInsets.all(16),
      children: [
        Card(
          child: Padding(
            padding: const EdgeInsets.all(14),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  pc == null ? '未配对电脑（无网局域网模式）' : '已配对: ${pc.deviceName}',
                  style: const TextStyle(
                      fontSize: 16, fontWeight: FontWeight.w600),
                ),
                const SizedBox(height: 6),
                if (pc != null)
                  Text(
                    '局域网地址: ${pc.lanAddrs.join(', ')}\nNodeId: ${pc.irohNodeId.substring(0, pc.irohNodeId.length > 20 ? 20 : pc.irohNodeId.length)}...',
                    style: const TextStyle(fontSize: 12, color: Colors.grey),
                  ),
                const SizedBox(height: 12),
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: [
                    FilledButton.icon(
                      icon: const Icon(Icons.qr_code_scanner),
                      label: Text(pc == null ? '扫码配对电脑' : '重新扫码'),
                      onPressed: _scanAndPairLan,
                    ),
                    if (pc != null)
                      OutlinedButton.icon(
                        icon: const Icon(Icons.upload_file),
                        label: const Text('传文件到电脑'),
                        onPressed: _uploadToPc,
                      ),
                  ],
                ),
              ],
            ),
          ),
        ),
        if (_lanError != null)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 12),
            child: Text('P2P 错误: $_lanError',
                style: const TextStyle(color: Colors.red)),
          ),
        if (_loadingLan)
          const Padding(
            padding: EdgeInsets.all(24),
            child: Center(child: CircularProgressIndicator()),
          ),
        for (final file in _lanFiles)
          Card(
            child: ListTile(
              leading: const Icon(Icons.folder_shared_outlined),
              title: Text(file.fileName),
              subtitle: Text('${file.relativePath} · ${file.formattedSize}'),
              trailing: const Icon(Icons.download),
              onTap: () => _openLanFile(file),
            ),
          ),
      ],
    );
  }

  Widget _buildSettingsTab() {
    return ListView(
      padding: const EdgeInsets.all(16),
      children: [
        Card(
          child: Padding(
            padding: const EdgeInsets.all(16),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                const Text('服务器连接设置',
                    style:
                        TextStyle(fontSize: 16, fontWeight: FontWeight.w600)),
                const SizedBox(height: 12),
                TextField(
                  controller: _serverUrlController,
                  decoration: const InputDecoration(
                    labelText: '服务器地址',
                    hintText: 'https://archive.example.com',
                    border: OutlineInputBorder(),
                  ),
                ),
                const SizedBox(height: 12),
                TextField(
                  controller: _tokenController,
                  obscureText: true,
                  decoration: const InputDecoration(
                    labelText: '访问 Token',
                    border: OutlineInputBorder(),
                  ),
                ),
                const SizedBox(height: 12),
                FilledButton(
                  onPressed: _saveSettings,
                  child: const Text('保存并连接'),
                ),
              ],
            ),
          ),
        ),
        const SizedBox(height: 12),
        Card(
          child: SwitchListTile(
            title: const Text('自动清理 3 天前文档'),
            subtitle: const Text('按文件最后修改时间 (mtime) 清理服务器存档，不动电脑本地'),
            value: _autoCleanup,
            onChanged: _toggleCleanup,
          ),
        ),
        const SizedBox(height: 12),
        Card(
          child: ListTile(
            leading: Icon(
              _rustVersion != null ? Icons.verified : Icons.warning_amber,
              color: _rustVersion != null ? Colors.green : Colors.orange,
            ),
            title: const Text('Rust Core (iroh P2P) 状态'),
            subtitle: Text(_rustVersion ?? '未加载 libmobile_core.so'),
          ),
        ),
      ],
    );
  }
}
