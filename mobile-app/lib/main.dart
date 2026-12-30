import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:path_provider/path_provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'api_client.dart';
import 'download_service.dart';
import 'history_page.dart';
import 'transfer_failure.dart';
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

class _ActiveDownload {
  final String title;
  final String route;
  final DownloadProgress? progress;
  const _ActiveDownload(this.title,this.route,this.progress);
}

class _HomePageState extends State<HomePage> with WidgetsBindingObserver {
  int _tabIndex = 0;
  bool _resumingNetwork = false;

  final _serverUrlController = TextEditingController();
  final _tokenController = TextEditingController();
  final _relayController = TextEditingController();
  String? _localNodeId;
  String _relayActive = "";
  String _relaySaved = "";

  String? _rustVersion;
  bool _loadingCloud = false;
  bool _loadingLan = false;
  String? _cloudError;
  String? _lanError;

  QuotaStatus? _quota;
  ArchiveSession? _archiveSession;
  int _cloudGeneration = 0;
  bool _savingArchiveSettings = false;
  bool _archiveLoaded = false;
  ArchiveApiClient? _configuredArchive;
  ArchiveApiClient? _verifiedArchive;
  List<FileEntry> _cloudFiles = const [];
  List<PeerStatus> _onlinePeers = const [];
  PeerStatus? get _onlinePc => selectOnlinePeer(_onlinePeers, _pairedPc);
  final Set<String> _activeDownloads = {};
  final Map<String,_ActiveDownload> _transferViews={};
  String? _lastTransferError;
  bool _autoCleanup = false;

  LanQrPayload? _pairedPc;
  LanQrPayload? _pendingPair;
  String? _pendingRequestId;
  String? _pendingFingerprint;
  bool _claimingPair = false;
  List<FileEntry> _lanFiles = const [];
  String? _pcListPath;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _initialize();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed && _archiveLoaded) {
      unawaited(_onAppResumed());
    }
  }

  Future<void> _onAppResumed() async {
    if (!mounted || _resumingNetwork || _savingArchiveSettings) return;
    _resumingNetwork = true;
    try {
      if (_pairedPc != null && _rustVersion != null) {
        try {
          await RustBridge.notifyNetworkChanged();
        } catch (_) {
          // Archive fallback and fresh address attempts remain available.
        }
      }
      if (!mounted) return;
      if (_configuredArchive != null) await _refreshCloud();
      if (mounted && _tabIndex == 1 && _pairedPc != null) {
        await _refreshLanFiles();
      }
    } finally {
      _resumingNetwork = false;
    }
  }

  Future<void> _initialize() async {
    final version = RustBridge.getVersion();
    if (version != null) {
      try {
        final key = await SecureCredentials.loadNodeKey();
        try {
          RustBridge.setNodeKey(key);
          _localNodeId = RustBridge.localNodeId();
          if (_localNodeId == null) throw StateError('identity unavailable');
          _rustVersion = version;
        } finally {
          key.fillRange(0, key.length, 0);
        }
      } catch (_) {
        _rustVersion = null;
        _lanError = '受保护设备身份不可用，请修复安全存储后重试';
      }
    }
    if (_rustVersion != null) {
      try {
        final prefs = await SharedPreferences.getInstance();
        _relaySaved = prefs.getString('private_relay_url') ?? '';
        _relayController.text = _relaySaved;
        _relayActive = RustBridge.setRelayUrl(_relaySaved);
      } catch (_) {
        // An Activity can be recreated without restarting the native process.
        // Preserve the already initialized identity and active relay config.
        try {
          _relayActive = RustBridge.activeRelayUrl();
        } catch (_) {
          _relayActive = '';
        }
      }
    }
    if (mounted) await _loadPrefs();
  }

  Future<void> _loadPrefs() async {
    final prefs = await SharedPreferences.getInstance();
    _relaySaved = prefs.getString('private_relay_url') ?? '';
    _relayController.text = _relaySaved;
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
        prefs,
        _serverUrlController.text.trim(),
      );
      if (savedToken != null) {
        _tokenController.text = savedToken;
        _configuredArchive = ArchiveApiClient(
          baseUrl: _serverUrlController.text.trim(),
          authToken: savedToken,
          resumeRoot: Directory(
            '${(await getTemporaryDirectory()).path}/archive-resume',
          ),
        );
      }
    } catch (_) {
      _cloudError = '安全存储中的存档凭据不可用，请重新配置';
      _tokenController.clear();
    }
    if (savedPair != null && savedPair.isNotEmpty) {
      try {
        final metadata = jsonDecode(savedPair) as Map<String, dynamic>;
        final pair = LanQrPayload.fromJson(metadata);
        if (pair.version != 2) {
          // v1 carried a long-lived shared token. Do not preserve it as a
          // trusted-device credential. The owner must explicitly pair again.
          await prefs.remove('paired_pc');
          await SecureCredentials.deletePeerToken(pair.irohNodeId);
          throw const FormatException('旧版配对已失效，请重新扫码');
        }
        final token = await SecureCredentials.readPeerToken(pair.irohNodeId);
        if (token == null || !isValidAccessToken(token)) {
          await prefs.remove('paired_pc');
        } else {
          // Store only non-secret metadata in preferences.
          await prefs.setString(
            'paired_pc',
            jsonEncode({...pair.toJson(), 'token': ''}),
          );
          _pairedPc = LanQrPayload.fromJson({...metadata, 'token': token});
        }
      } catch (_) {
        _pairedPc = null;
        _lanError = '受保护配对信息不可用，请重新配对';
      }
    }

    if (!mounted) return;
    setState(() => _archiveLoaded = true);
    await _refreshCloud();
  }

  void _archiveDraftChanged({required bool urlChanged}) {
    if (urlChanged) _tokenController.clear();
    _cloudGeneration++;
    setState(() {
      _configuredArchive = null;
      _verifiedArchive = null;
      _archiveSession = null;
      _cloudFiles = const [];
      _onlinePeers = const [];
      _quota = null;
      _loadingCloud = false;
      _cloudError = '配置尚未保存，请保存并连接';
    });
  }

  Future<void> _saveRelaySettings() async {
    try {
      final normalized = RustBridge.validateRelayUrl(
        _relayController.text.trim(),
      );
      final prefs = await SharedPreferences.getInstance();
      if (!await prefs.setString('private_relay_url', normalized)) {
        throw const FormatException('中继设置无法保存');
      }
      if (!mounted) return;
      setState(() {
        _relaySaved = normalized;
        _relayController.text = normalized;
      });
      _showSnack('设置已保存，请彻底关闭应用后重新打开生效');
    } catch (_) {
      _showSnack('请输入自建 HTTPS 中继根地址；不要使用公共中继');
    }
  }

  Future<void> _saveSettings() async {
    if (_savingArchiveSettings || !_archiveLoaded) return;
    setState(() => _savingArchiveSettings = true);
    try {
      final candidate = ArchiveApiClient(
        baseUrl: _serverUrlController.text.trim(),
        authToken: _tokenController.text.trim(),
        resumeRoot: Directory(
          '${(await getTemporaryDirectory()).path}/archive-resume',
        ),
      );
      validateArchiveSettings(candidate.baseUrl, candidate.authToken);
      final session = await candidate.getSession();
      if (!session.mobileAllowed) {
        if (session.admin) {
          final prefs = await SharedPreferences.getInstance();
          await SecureCredentials.removeArchiveTokenIfMatches(
            candidate.baseUrl,
            candidate.authToken,
            prefs,
          );
          if (mounted) _tokenController.clear();
          _configuredArchive = null;
        }
        throw const FormatException('手机须使用电脑签发的独立读取令牌，不能使用管理员 Token');
      }
      final prefs = await SharedPreferences.getInstance();
      await SecureCredentials.saveArchiveToken(
        candidate.baseUrl,
        candidate.authToken,
        prefs,
      );
      if (!await prefs.setString('server_url', candidate.baseUrl)) {
        throw const FormatException('服务器地址未能保存');
      }
      _configuredArchive = candidate;
      _showSnack('独立设备凭据已安全保存');
      await _refreshCloud();
    } catch (e) {
      _showSnack('服务器配置未确认: $e');
    } finally {
      if (mounted) setState(() => _savingArchiveSettings = false);
    }
  }

  ArchiveApiClient get _api =>
      _verifiedArchive ?? (throw const FormatException('请先连接并验证独立设备凭据'));

  Future<void> _refreshCloud() async {
    if (!mounted) return;
    final generation = ++_cloudGeneration;
    final candidate = _configuredArchive;
    setState(() {
      _loadingCloud = true;
      _cloudError = null;
      _verifiedArchive = null;
      _archiveSession = null;
      _onlinePeers = const [];
      _cloudFiles = const [];
      _quota = null;
    });
    try {
      if (candidate == null) throw const FormatException('请先保存独立设备服务器配置');
      final session = await candidate.getSession();
      if (!mounted || generation != _cloudGeneration) return;
      if (session.admin) {
        final prefs = await SharedPreferences.getInstance();
        await SecureCredentials.removeArchiveTokenIfMatches(
          candidate.baseUrl,
          candidate.authToken,
          prefs,
        );
        if (mounted && generation == _cloudGeneration) {
          _configuredArchive = null;
          if (_tokenController.text.trim() == candidate.authToken)
            _tokenController.clear();
        }
        throw const FormatException('管理员 Token 不能在手机使用；请在电脑签发独立设备令牌');
      }
      if (!session.mobileAllowed) {
        throw const FormatException('此设备没有存档读取权限');
      }
      final results = await Future.wait([
        candidate.getQuota(),
        candidate.listFiles(),
        candidate.listPeers(),
        candidate.getCleanupSettings(),
      ]);
      if (!mounted || generation != _cloudGeneration) return;
      final peers = results[2] as List<PeerStatus>;
      final cleanup = results[3] as CleanupSettings;
      setState(() {
        _verifiedArchive = candidate;
        _archiveSession = session;
        _quota = results[0] as QuotaStatus;
        _cloudFiles = results[1] as List<FileEntry>;
        _onlinePeers = peers.where((p) => p.online).toList();
        _autoCleanup = cleanup.autoCleanupEnabled;
      });
    } catch (e) {
      if (mounted && generation == _cloudGeneration)
        setState(() {
          _cloudError = e.toString();
          _verifiedArchive = null;
          _archiveSession = null;
          _onlinePeers = const [];
          _cloudFiles = const [];
          _quota = null;
        });
    } finally {
      if (mounted && generation == _cloudGeneration)
        setState(() => _loadingCloud = false);
    }
  }

  Future<void> _openHistory() async {
    final api=_verifiedArchive;
    if(api==null || _archiveSession?.canHistoryRead!=true) return;
    await Navigator.push<void>(context,MaterialPageRoute<void>(builder:(_)=>ArchiveHistoryScreen(
      api:api,
      isCurrent:()=>mounted && identical(_verifiedArchive,api) && _archiveSession?.canHistoryRead==true,
      canRestore:()=>mounted && identical(_verifiedArchive,api) && _archiveSession?.canHistoryRestore==true,
    )));
    if(mounted) await _refreshCloud();
  }

  Future<void> _deleteCloudFile(FileEntry file) async {
    if (_archiveSession?.canDelete != true) {
      _showSnack('此设备没有删除存档权限');
      return;
    }
    final api=_verifiedArchive;
    if(api==null) return;
    final confirm=await showDialog<bool>(context:context,builder:(dialogContext)=>AlertDialog(
      title:const Text('移入服务器回收站？'),
      content:Text('${file.relativePath}\n原电脑文件不会删除。已存档旧版本由管理员或获准恢复历史的设备恢复。'),
      actions:[
        TextButton(onPressed:()=>Navigator.pop(dialogContext,false),child:const Text('取消')),
        FilledButton(onPressed:()=>Navigator.pop(dialogContext,true),child:const Text('确认删除存档')),
      ],
    ));
    if(!mounted || confirm!=true || !identical(_verifiedArchive,api) || _archiveSession?.canDelete!=true)return;
    try {
      final generation = _cloudGeneration;
      final updated = await api.deleteFile(file.relativePath);
      if (!mounted || generation != _cloudGeneration) return;
      setState(() {
        _quota = updated;
        _cloudFiles.removeWhere((f) => f.relativePath == file.relativePath);
      });
      _showSnack('已从服务器删除: ${file.fileName}');
    } catch (e) {
      _showSnack('删除失败: $e');
    }
  }

  bool _startTrackedDownload(String key, String title) {
    if(_activeDownloads.contains(key))return false;
    if(_activeDownloads.length>=4){
      _showSnack('最多同时下载四个文件，请等待现有任务完成');
      return false;
    }
    setState((){
      _activeDownloads.add(key);
      _transferViews[key]=_ActiveDownload(title,'正在连接',null);
      _lastTransferError=null;
    });
    return true;
  }

  void _trackDownload(String key,String title,String route,[DownloadProgress? progress]){
    if(!mounted||!_activeDownloads.contains(key))return;
    setState(()=>_transferViews[key]=_ActiveDownload(title,route,progress));
  }

  void _finishTrackedDownload(String key) {
    _activeDownloads.remove(key);
    _transferViews.remove(key);
    if(mounted)setState((){});
  }

  void _recordDownloadError(Object error){
    final message=safeDownloadError(error);
    if(mounted)setState(()=>_lastTransferError=message);
    _showSnack(message);
  }

  String _transferBytes(int bytes){
    if(bytes<1024)return '$bytes B';
    if(bytes<1024*1024)return '${(bytes/1024).toStringAsFixed(1)} KB';
    return '${(bytes/(1024*1024)).toStringAsFixed(1)} MB';
  }

  Widget _buildTransfers(){
    if(_transferViews.isEmpty && _lastTransferError==null)return const SizedBox.shrink();
    return Material(
      color:Theme.of(context).colorScheme.surfaceContainerLow,
      child:ConstrainedBox(
        constraints: BoxConstraints(maxHeight: MediaQuery.sizeOf(context).height * .32),
        child:SingleChildScrollView(
          padding:const EdgeInsets.fromLTRB(16,8,16,8),
          child:Column(crossAxisAlignment:CrossAxisAlignment.start,children:[
          if(_transferViews.isNotEmpty)Text('传输任务 ${_transferViews.length}/4',style:const TextStyle(fontWeight:FontWeight.w600)),
          for(final item in _transferViews.values) Padding(
            padding:const EdgeInsets.only(top:6),
            child:Column(crossAxisAlignment:CrossAxisAlignment.start,children:[
              Text('${item.title} · ${item.route}',maxLines:1,overflow:TextOverflow.ellipsis),
              LinearProgressIndicator(value:item.progress==null?null:
                item.progress!.phase==DownloadPhase.published?1.0:
                item.progress!.totalBytes==0?null:
                (item.progress!.writtenBytes/item.progress!.totalBytes).clamp(0.0,1.0).toDouble()),
              if(item.progress!=null)Text(
                '${switch(item.progress!.phase){DownloadPhase.receiving=>"已写入暂存",DownloadPhase.verifying=>"最终完整性校验中",DownloadPhase.published=>"校验完成"}} '
                '${_transferBytes(item.progress!.writtenBytes)} / ${_transferBytes(item.progress!.totalBytes)}'
                '${item.progress!.resumedBytes>0?" · 续传 "+_transferBytes(item.progress!.resumedBytes):""}',
                style:Theme.of(context).textTheme.bodySmall,
              ),
            ]),
          ),
          if(_lastTransferError!=null)Row(children:[
            Expanded(child:Text('传输未完成：$_lastTransferError',style:TextStyle(color:Theme.of(context).colorScheme.error))),
            IconButton(onPressed:()=>setState(()=>_lastTransferError=null),icon:const Icon(Icons.close),tooltip:'关闭提示'),
          ]),
        ]),
        ),
      ),
    );
  }

  Future<void> _openCloudFile(FileEntry file) async {
    final key = 'cloud:${file.relativePath}';
    if (!_startTrackedDownload(key,file.fileName)) return;

    File? destination;
    var previewOpened = false;
    try {
      final api = _api;
      final peerHints = _pairedPc != null && _rustVersion != null
          ? await _freshPeerHints()
          : const <PeerStatus>[];
      final routes = planDownloadRoutes(
        rustAvailable: _rustVersion != null,
        paired: _pairedPc,
        onlinePeers: peerHints,
      );
      destination = await createPreviewDestination(
        await getTemporaryDirectory(),
        file.fileName,
      );
      final destPath = destination.path;
      final usedRoute = await downloadWithFallback(
        routes: routes,
        file: file,
        destPath: destPath,
        archive: api,
        p2pTransfer: RustBridge.p2pDownloadFile,
        p2pProgressTransfer: RustBridge.p2pDownloadFile,
        onAttempt: (route) => _trackDownload(key,file.fileName,_routeLabel(route)),
        onProgress: (route,p) => _trackDownload(key,file.fileName,_routeLabel(route),p),
      );

      if (!mounted) return;
      previewOpened = true;
      await Navigator.push(
        context,
        MaterialPageRoute(
          builder: (_) => PreviewPage(
            title: file.fileName,
            localPath: destPath,
            routeLabel: usedRoute.displayLabel,
          ),
        ),
      );
    } catch (e) {
      _recordDownloadError(e);
    } finally {
      _finishTrackedDownload(key);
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
        return 'P2P（跨网地址候选）';
      default:
        return '服务器 10GB 存档';
    }
  }

  Future<void> _scanAndPairLan() async {
    if (_rustVersion == null) {
      _showSnack('受保护设备身份不可用，不能进行配对');
      return;
    }
    final raw = await Navigator.push<String>(
      context,
      MaterialPageRoute(builder: (_) => const QrScanPage()),
    );
    if (raw == null || raw.isEmpty || !mounted) return;
    try {
      final payload = RustBridge.parseQr(raw);
      if (payload.version != 2 ||
          !isValidAccessToken(payload.token) ||
          payload.irohNodeId.isEmpty ||
          payload.lanAddrs.isEmpty) {
        throw const FormatException('请使用电脑端新版一次性配对二维码');
      }
      // The QR token is an invite, not a credential. The server URL/Token are
      // independent and must never be overwritten by a QR scan.
      final response = await RustBridge.requestDevicePairing(
        nodeId: payload.irohNodeId,
        lanAddrs: payload.lanAddrs,
        invite: payload.token,
        label: 'Android 手机',
      );
      if (!mounted) return;
      setState(() {
        _pendingPair = LanQrPayload.fromJson({
          ...payload.toJson(),
          'token': '',
        });
        _pendingRequestId = response['request_id'] as String;
        _pendingFingerprint = response['device_node_id'] as String;
        _lanError = null;
      });
      _showSnack('请在电脑端核对设备指纹并在两分钟内批准只读访问');
    } catch (e) {
      _showSnack('可信配对申请失败: $e');
    }
  }

  Future<void> _claimPairing() async {
    final pending = _pendingPair;
    final request = _pendingRequestId;
    if (pending == null || request == null || _claimingPair) return;
    setState(() => _claimingPair = true);
    try {
      final response = await RustBridge.claimDevicePairing(
        nodeId: pending.irohNodeId,
        lanAddrs: pending.lanAddrs,
        requestId: request,
      );
      if (response['status'] == 'waiting') {
        _showSnack('等待电脑端批准');
        return;
      }
      final token = response['token'];
      if (response['status'] != 'granted' ||
          token is! String ||
          !isValidAccessToken(token) ||
          response['device_node_id'] != _pendingFingerprint) {
        throw const FormatException('授权响应不匹配');
      }
      final prefs = await SharedPreferences.getInstance();
      await SecureCredentials.writePeerToken(pending.irohNodeId, token);
      if (!await prefs.setString(
        'paired_pc',
        jsonEncode({...pending.toJson(), 'token': ''}),
      )) {
        await SecureCredentials.deletePeerToken(pending.irohNodeId);
        throw const FormatException('配对元数据保存失败，请在电脑端撤销旧申请后重试');
      }
      if (!mounted) return;
      final previous = _pairedPc;
      setState(() {
        _pairedPc = LanQrPayload.fromJson({
          ...pending.toJson(),
          'token': token,
        });
        _pendingPair = null;
        _pendingRequestId = null;
        _pendingFingerprint = null;
        _lanFiles = const [];
      });
      if (previous != null && previous.irohNodeId != pending.irohNodeId) {
        await SecureCredentials.deletePeerToken(previous.irohNodeId);
      }
      _showSnack('可信设备配对成功');
      await _refreshLanFiles();
    } catch (e) {
      _showSnack('领取授权失败: $e');
    } finally {
      if (mounted) setState(() => _claimingPair = false);
    }
  }

  Future<void> _forgetPairing() async {
    final pc = _pairedPc;
    if (pc == null) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await SecureCredentials.deletePeerToken(pc.irohNodeId);
      await prefs.remove('paired_pc');
      if (!mounted) return;
      setState(() {
        _pairedPc = null;
        _lanFiles = const [];
        _lanError = null;
      });
      _showSnack('本机已解除配对；可在电脑端撤销此设备授权');
    } catch (_) {
      _showSnack('解除配对失败');
    }
  }

  Future<List<PeerStatus>> _freshPeerHints() async {
    final api = _verifiedArchive;
    if (api == null) return const [];
    try {
      final peers = await api.listPeers();
      final online = peers.where((p) => p.online).toList();
      if (mounted && _verifiedArchive == api)
        setState(() => _onlinePeers = online);
      return _verifiedArchive == api ? online : const [];
    } catch (_) {
      if (mounted && _verifiedArchive == api)
        setState(() => _onlinePeers = const []);
      return const [];
    }
  }

  Future<List<DownloadCandidate>> _currentPcRoutes(LanQrPayload pc) async {
    final peers = await _freshPeerHints();
    if (_pairedPc?.irohNodeId != pc.irohNodeId ||
        _pairedPc?.token != pc.token) {
      return const [];
    }
    return planDownloadRoutes(
      rustAvailable: _rustVersion != null,
      paired: pc,
      onlinePeers: peers,
    ).where((r) => r.nodeId != null).toList();
  }

  Future<void> _refreshLanFiles() async {
    final pc = _pairedPc;
    if (pc == null || _loadingLan) return;
    setState(() {
      _loadingLan = true;
      _lanError = null;
      _lanFiles = const [];
      _pcListPath = null;
    });
    try {
      final routes = await _currentPcRoutes(pc);
      for (final candidate in routes) {
        try {
          final listing = await RustBridge.p2pListFiles(
            nodeId: candidate.nodeId!,
            lanAddrs: candidate.lanAddrs,
            relayUrl: candidate.relayUrl,
            useFreshHints: candidate.useFreshHints,
            token: candidate.token,
          );
          listing.files.sort((a, b) => b.modifiedAt.compareTo(a.modifiedAt));
          if (mounted && _pairedPc?.token == pc.token) {
            setState(() {
              _lanFiles = listing.files;
              _pcListPath = listing.transport.label;
            });
          }
          return;
        } catch (_) {
          /* Try next address of the exact trusted PC only. */
        }
      }
      throw StateError('电脑暂不可达，请检查电脑在线状态、自建中继或局域网连接');
    } catch (e) {
      if (mounted && _pairedPc?.token == pc.token)
        setState(() {
          _lanFiles = const [];
          _lanError = e.toString();
        });
    } finally {
      if (mounted) setState(() => _loadingLan = false);
    }
  }

  Future<void> _openLanFile(FileEntry file) async {
    final pc = _pairedPc;
    final key = 'lan:${file.relativePath}';
    if (pc == null || !_startTrackedDownload(key,file.fileName)) return;
    File? destination;
    var previewOpened = false;
    try {
      destination = await createPreviewDestination(
        await getTemporaryDirectory(),
        file.fileName,
      );
      final destPath = destination.path;
      final routes = await _currentPcRoutes(pc);
      final usedRoute = await downloadWithFallback(
        routes: routes,
        file: file,
        destPath: destPath,
        archive: null,
        p2pTransfer: RustBridge.p2pDownloadFile,
        p2pProgressTransfer: RustBridge.p2pDownloadFile,
        onAttempt: (route) => _trackDownload(key,file.fileName,_routeLabel(route)),
        onProgress: (route,p) => _trackDownload(key,file.fileName,_routeLabel(route),p),
      );
      if (!mounted) return;
      previewOpened = true;
      await Navigator.push(
        context,
        MaterialPageRoute(
          builder: (_) => PreviewPage(
            title: file.fileName,
            localPath: destPath,
            routeLabel: usedRoute.displayLabel,
          ),
        ),
      );
    } catch (e) {
      _recordDownloadError(e);
    } finally {
      _finishTrackedDownload(key);
      if (!previewOpened && destination != null) {
        try {
          await destination.parent.delete(recursive: true);
        } on FileSystemException {
          // Cache cleanup is best-effort.
        }
      }
    }
  }

  void _showSnack(String msg) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(msg)));
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _serverUrlController.dispose();
    _tokenController.dispose();
    _relayController.dispose();
    super.dispose();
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
      body: Column(children:[
        _buildTransfers(),
        Expanded(child:IndexedStack(
          index: _tabIndex,
          children: [_buildCloudTab(), _buildLanTab(), _buildSettingsTab()],
        )),
      ]),
      bottomNavigationBar: NavigationBar(
        selectedIndex: _tabIndex,
        onDestinationSelected: (idx) => setState(() => _tabIndex = idx),
        destinations: const [
          NavigationDestination(
            icon: Icon(Icons.cloud_done_outlined),
            label: '文档库',
          ),
          NavigationDestination(
            icon: Icon(Icons.qr_code_scanner),
            label: '电脑文件',
          ),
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
                      '${quota.isFull
                          ? '（已满）'
                          : quota.warningReached
                          ? '（超过 90%）'
                          : ''}',
                      style: TextStyle(fontSize: 12, color: barColor),
                    ),
                  ],
                ],
              ),
            ),
          ),
          if (_archiveSession?.canHistoryRead == true)
            Padding(
              padding: const EdgeInsets.only(bottom: 8),
              child: OutlinedButton.icon(
                onPressed: _openHistory,
                icon: const Icon(Icons.history),
                label: const Text('历史版本与回收站'),
              ),
            ),
          if (_cloudError != null)
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 12),
              child: Text(
                '连接服务器失败: $_cloudError',
                style: const TextStyle(color: Colors.red),
              ),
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
                  onPressed: _archiveSession?.canDelete == true
                      ? () => _deleteCloudFile(file)
                      : null,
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
                  pc == null ? '未配对电脑（首次请在同一局域网扫码）' : '已配对: ${pc.deviceName}',
                  style: const TextStyle(
                    fontSize: 16,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const SizedBox(height: 6),
                if (pc != null)
                  Text(
                    '局域网地址: ${pc.lanAddrs.join(', ')}\nNodeId: ${pc.irohNodeId.substring(0, pc.irohNodeId.length > 20 ? 20 : pc.irohNodeId.length)}...',
                    style: const TextStyle(fontSize: 12, color: Colors.grey),
                  ),
                if (_pendingPair != null)
                  SelectableText('待审批设备指纹：${_pendingFingerprint ?? ""}'),
                if (pc != null)
                  const Text(
                    '只读授权：文件回传待安全写入能力验证后开放',
                    style: TextStyle(color: Colors.grey, fontSize: 12),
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
                      OutlinedButton(
                        onPressed: _forgetPairing,
                        child: const Text('解除本机配对'),
                      ),
                    if (_pendingPair != null)
                      FilledButton(
                        onPressed: _claimingPair ? null : _claimPairing,
                        child: Text(_claimingPair ? '正在领取...' : '电脑已批准，领取授权'),
                      ),
                    if (_pendingPair != null)
                      OutlinedButton(
                        onPressed: _claimingPair
                            ? null
                            : () => setState(() {
                                _pendingPair = null;
                                _pendingRequestId = null;
                                _pendingFingerprint = null;
                              }),
                        child: const Text('取消申请'),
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
            child: Text(
              'P2P 错误: $_lanError',
              style: const TextStyle(color: Colors.red),
            ),
          ),
        if (_loadingLan)
          const Padding(
            padding: EdgeInsets.all(24),
            child: Center(child: CircularProgressIndicator()),
          ),
        if (_pcListPath != null && pc != null)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 8),
            child: Text('最近访问：${_pcListPath!}'),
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
                const Text(
                  '服务器连接设置',
                  style: TextStyle(fontSize: 16, fontWeight: FontWeight.w600),
                ),
                const SizedBox(height: 12),
                TextField(
                  controller: _serverUrlController,
                  enabled: _archiveLoaded && !_savingArchiveSettings,
                  onChanged: (_) => _archiveDraftChanged(urlChanged: true),
                  decoration: const InputDecoration(
                    labelText: '服务器地址',
                    hintText: 'https://archive.example.com',
                    border: OutlineInputBorder(),
                  ),
                ),
                const SizedBox(height: 12),
                TextField(
                  controller: _tokenController,
                  enabled: _archiveLoaded && !_savingArchiveSettings,
                  onChanged: (_) => _archiveDraftChanged(urlChanged: false),
                  obscureText: true,
                  decoration: const InputDecoration(
                    labelText: '独立设备访问 Token',
                    helperText: '请在电脑端签发独立读取凭据，不能使用管理员 Token',
                    border: OutlineInputBorder(),
                  ),
                ),
                const SizedBox(height: 12),
                FilledButton(
                  onPressed: _archiveLoaded && !_savingArchiveSettings
                      ? _saveSettings
                      : null,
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
            subtitle: const Text('此设置由管理员在电脑端修改，手机仅可查看'),
            value: _autoCleanup,
            onChanged: null,
          ),
        ),
        const SizedBox(height: 12),
        Card(
          child: Padding(
            padding: const EdgeInsets.all(16),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                const Text(
                  '自建中继（高级设置）',
                  style: TextStyle(fontWeight: FontWeight.w600),
                ),
                const SizedBox(height: 8),
                const Text('仅异地访问时需要。留空关闭；不连接公共中继。'),
                const SizedBox(height: 12),
                TextField(
                  enabled: _archiveLoaded,
                  controller: _relayController,
                  decoration: const InputDecoration(
                    labelText: '中继 HTTPS 地址',
                    hintText: 'https://relay.example.com',
                    border: OutlineInputBorder(),
                  ),
                ),
                const SizedBox(height: 8),
                FilledButton(
                  onPressed: _archiveLoaded ? _saveRelaySettings : null,
                  child: const Text('保存中继'),
                ),
                Text(
                  _relaySaved != _relayActive
                      ? '已保存，请彻底关闭应用后重新打开'
                      : _relayActive.isEmpty
                      ? '中继关闭'
                      : '已配置自建中继',
                ),
                if (_localNodeId != null)
                  SelectableText('设备公钥 ID（白名单）: $_localNodeId'),
              ],
            ),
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
