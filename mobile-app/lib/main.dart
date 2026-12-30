import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'api_client.dart';
import 'app_update.dart';
import 'download_service.dart';
import 'document_actions.dart';
import 'pairing_poll.dart';
import 'file_tree.dart';
import 'image_gallery.dart';
import 'download_job.dart';
import 'transfer_history.dart';
import 'transfer_history_widgets.dart';
import 'transfer_cancel_control.dart';
import 'file_browse.dart';
import 'file_browse_widgets.dart';
import 'archive_qr.dart';
import 'history_page.dart';
import 'transfer_failure.dart';
import 'models.dart';
import 'preview_page.dart';
import 'qr_scan_page.dart';
import 'rust_bridge.dart';
import 'secure_credentials.dart';
import 'archive_upload_service.dart';
import 'archive_upload_queue.dart';
import 'archive_upload_page.dart';
import 'inbound_documents.dart';

void main() {
  runApp(const P2pDocSyncApp());
}

// This formatter deliberately has no String, URL, error, credential, device
// object or document parameter. Only status flags and bounded counts can leave
// the client in a support snapshot.
String formatMobileDiagnostic({
  required bool loaded, required bool coreReady, required bool paired,
  required bool pcRead, required bool pcLoading, required bool pcFailed,
  required bool archiveConfigured, required bool archiveVerified,
  required bool archiveLoading, required bool archiveFailed,
  required bool historyRead, required bool historyRestore,
  required bool quotaKnown, required bool quotaFull, required bool quotaWarning,
  required bool relayConfigured, required bool relayRestartNeeded,
  required int activeTransfers, required int completedTransfers,
  required bool transferFailed,
}) {
  String count(int value) => value < 0 ? '未知' : value.toString();
  final archive = !loaded ? '未读取' : archiveLoading ? '正在验证'
      : archiveVerified ? '最近验证通过（独立授权）'
      : archiveFailed ? '最近验证失败' : archiveConfigured ? '已配置，未验证' : '未配置';
  final relay = !loaded ? '未读取' : relayRestartNeeded ? '已保存，尚未生效'
      : !coreReady ? '安全组件未就绪，连通性未知'
      : relayConfigured ? '已配置，未证明中继连通' : '关闭';
  final quota = !archiveVerified || !quotaKnown ? '未验证'
      : quotaFull ? '已满' : quotaWarning ? '接近上限' : '充足';
  return [
    'Doc Sync 连接诊断 v1 · Android',
    '安全组件：${coreReady ? '已就绪' : '未就绪'}',
    '电脑授权：${!loaded ? '未读取' : paired ? '已保存可信配对（只读）' : '尚未配对'}',
    '电脑文件：${!paired ? '未验证' : pcLoading ? '正在读取' : pcRead ? '最近读取成功' : pcFailed ? '最近读取失败' : '未验证'}',
    '存档授权：$archive',
    '历史读取：${archiveVerified && historyRead ? '已授权' : '未确认'}',
    '历史恢复：${archiveVerified && historyRestore ? '已授权' : '未确认'}',
    '存档空间：$quota',
    '私有中继：$relay',
    '正在传输：${count(activeTransfers)}；本次已完成：${count(completedTransfers)}',
    '待处理失败：${transferFailed ? '有' : '无'}',
  ].join('\n');
}

ThemeData docSyncTheme(Brightness brightness) {
  final dark = brightness == Brightness.dark;
  final scheme = ColorScheme.fromSeed(
    seedColor: const Color(0xFF315CC9),
    brightness: brightness,
  ).copyWith(
    primary: dark ? const Color(0xFF9CB8FF) : const Color(0xFF315CC9),
    onPrimary: dark ? const Color(0xFF18233B) : Colors.white,
    primaryContainer: dark ? const Color(0xFF293955) : const Color(0xFFE7EDF9),
    onPrimaryContainer: dark ? const Color(0xFFD6E2FF) : const Color(0xFF2447A3),
    surface: dark ? const Color(0xFF20242E) : Colors.white,
    onSurface: dark ? const Color(0xFFEDF0F6) : const Color(0xFF182033),
    onSurfaceVariant: dark ? const Color(0xFFB5BFCE) : const Color(0xFF545E70),
    surfaceContainerLow: dark ? const Color(0xFF181B23) : const Color(0xFFF6F7F9),
    surfaceContainerHighest: dark ? const Color(0xFF272D39) : const Color(0xFFEFF1F5),
    outlineVariant: dark ? const Color(0xFF343B49) : const Color(0xFFE0E3E9),
    error: dark ? const Color(0xFFFF9DA3) : const Color(0xFFAC4249),
  );
  return ThemeData(
    useMaterial3: true,
    colorScheme: scheme,
    scaffoldBackgroundColor: scheme.surfaceContainerLow,
    visualDensity: VisualDensity.standard,
    appBarTheme: AppBarTheme(
      backgroundColor: scheme.surfaceContainerLow,
      foregroundColor: scheme.onSurface,
      surfaceTintColor: Colors.transparent,
      titleTextStyle: TextStyle(color: scheme.onSurface, fontSize: 25, fontWeight: FontWeight.w700),
    ),
    cardTheme: CardThemeData(
      color: scheme.surface, elevation: 0,
      surfaceTintColor: Colors.transparent,
      margin: EdgeInsets.zero,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(10),
        side: BorderSide(color: scheme.outlineVariant),
      ),
    ),
    navigationBarTheme: NavigationBarThemeData(
      backgroundColor: scheme.surface,
      indicatorColor: scheme.primaryContainer,
      elevation: 0,
      surfaceTintColor: Colors.transparent,
    ),
    dividerColor: scheme.outlineVariant,
    inputDecorationTheme: InputDecorationThemeData(
      filled: true, fillColor: scheme.surface,
      contentPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
      border: OutlineInputBorder(borderRadius: BorderRadius.circular(9),
          borderSide: BorderSide(color: scheme.outlineVariant)),
      enabledBorder: OutlineInputBorder(borderRadius: BorderRadius.circular(9),
          borderSide: BorderSide(color: scheme.outlineVariant)),
    ),
  );
}

class P2pDocSyncApp extends StatefulWidget {
  const P2pDocSyncApp({super.key});
  @override
  State<P2pDocSyncApp> createState() => _P2pDocSyncAppState();
}
class _P2pDocSyncAppState extends State<P2pDocSyncApp> {
  ThemeMode _mode = ThemeMode.system;
  bool _chosen = false;
  @override
  void initState() {
    super.initState();
    unawaited(_loadTheme());
  }
  Future<void> _loadTheme() async {
    try {
      final saved = (await SharedPreferences.getInstance()).getString('appearance_mode');
      if (mounted && !_chosen) setState(() => _mode = switch(saved) {
        'light' => ThemeMode.light, 'dark' => ThemeMode.dark, _ => ThemeMode.system,
      });
    } catch (_) {}
  }
  void _changeTheme(ThemeMode mode) {
    _chosen = true;
    setState(() => _mode = mode);
    unawaited(_persistTheme(mode));
  }
  Future<void> _persistTheme(ThemeMode mode) async {
    try { await (await SharedPreferences.getInstance()).setString('appearance_mode', mode.name); } catch (_) {}
  }
  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Doc Sync',
      theme: docSyncTheme(Brightness.light),
      darkTheme: docSyncTheme(Brightness.dark),
      themeMode: _mode,
      home: HomePage(themeMode: _mode, onThemeChanged: _changeTheme),
    );
  }
}

class HomePage extends StatefulWidget {
  final ThemeMode themeMode;
  final ValueChanged<ThemeMode>? onThemeChanged;
  final AndroidUpdateService? updateService;
  const HomePage({super.key, this.themeMode = ThemeMode.system, this.onThemeChanged, this.updateService});
  @override
  State<HomePage> createState() => _HomePageState();
}

class _ActiveDownload {
  final String title;
  final String route;
  final DownloadProgress? progress;
  const _ActiveDownload(this.title,this.route,this.progress);
}

class TransferRecoveryNotice extends StatelessWidget {
  final String? title;
  final String message;
  final VoidCallback onDismiss;
  final VoidCallback? onRetry;
  const TransferRecoveryNotice({
    super.key, required this.title, required this.message,
    required this.onDismiss, this.onRetry,
  });
  @override
  Widget build(BuildContext context) {
    return Card(child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      ListTile(
        leading: Icon(Icons.error_outline, color: Theme.of(context).colorScheme.error),
        title: Text(title == null ? '传输未完成' : '未完成：$title'),
        subtitle: Text(message),
        trailing: IconButton(onPressed: onDismiss, icon: const Icon(Icons.close), tooltip: '关闭提示'),
      ),
      if (onRetry != null)
        Padding(padding: const EdgeInsets.fromLTRB(16, 0, 16, 12),
          child: OutlinedButton.icon(onPressed: onRetry,
            icon: const Icon(Icons.refresh), label: const Text('重新查找文件并重试'))),
    ]));
  }
}

class _HomePageState extends State<HomePage> with WidgetsBindingObserver {
  int _tabIndex = 0;
  int _fileSource = 0; // 0: paired computer; 1: archive
  final _folders = ['', ''];
  final _searchBySource = ['', ''];
  final _fileBrowseOptions = [const FileBrowseOptions(), const FileBrowseOptions()];
  bool _advancedOpen = false;
  final _searchController = TextEditingController();
  bool _resumingNetwork = false;
  bool _pruningCaches = false;
  late final AndroidUpdateService _updateService;
  UpdateCheck? _updateCheck;
  DateTime? _lastUpdateCheck;
  bool _checkingUpdate = false;
  bool _installingUpdate = false;
  double? _updateProgress;
  String? _updateFeedback;
  AndroidUpdate? get _availableUpdate => _updateCheck?.available;

  final _serverUrlController = TextEditingController();
  final _tokenController = TextEditingController();
  final _relayController = TextEditingController();
  String? _localNodeId;
  String _relayActive = "";
  String _relaySaved = "";

  String? _rustVersion;
  bool _loadingCloud = false;
  bool _loadingLan = false;
  int _lanGeneration = 0;
  final _galleryEpochs = [ValueNotifier<int>(0), ValueNotifier<int>(0)];
  void _invalidateGallery(int source) => _galleryEpochs[source].value++;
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
  String? _lastFailedTitle;
  int? _lastFailedSource;
  final _history = TransferHistoryStore();
  final Map<String,DownloadJob> _downloadJobs = {};
  final Map<String,TransferHistoryTicket> _historyTickets = {};
  bool _historyWarning=false;
  Future<void> _loadTransferHistory() async {
    try { await _history.load(); if(mounted && _historyWarning) setState(()=>_historyWarning=false); }
    catch (_) { if(mounted) setState(()=>_historyWarning=true); }
  }
  CancellableP2pTransfer? get _cancellableP2p =>
    RustBridge.supportsDownloadCancellation() ? RustBridge.p2pDownloadCancellable : null;
  bool _autoCleanup = false;

  LanQrPayload? _pairedPc;
  LanQrPayload? _pendingPair;
  String? _pendingRequestId;
  String? _pendingFingerprint;
  bool _claimingPair = false;
  final _pairPoller = PairClaimPoller();
  bool _autoClaiming = false;
  List<FileEntry> _lanFiles = const [];
  String? _pcListPath;

  final _inboundDocuments = AndroidInboundDocuments();
  int _inboundCount = 0;
  bool _uploadPageOpen = false;

  Future<void> _refreshInbound() async {
    if (!Platform.isAndroid || _uploadPageOpen) return;
    try {
      final queue = await _inboundDocuments.listBatches();
      if (mounted && !_uploadPageOpen) setState(() => _inboundCount = queue.batches.length);
    } catch (_) { /* Queue screen presents bounded errors. */ }
  }

  Future<void> _openUploadQueue() async {
    if (!Platform.isAndroid || _uploadPageOpen) return;
    _uploadPageOpen = true;
    final api = _verifiedArchive;
    final allowed = api != null && archiveUploadAllowed(_archiveSession);
    var published = false;
    try {
      final dir = await getApplicationSupportDirectory();
      if (!mounted) return;
      final service = allowed ? ArchiveUploadService(baseUrl: api.baseUrl, authToken: api.authToken) : null;
      await Navigator.push<void>(context, MaterialPageRoute(builder: (_) => ArchiveUploadPage(
        documents: _inboundDocuments,
        journal: UploadQueueJournal(Directory('${dir.path}/archive-upload-journal')),
        service: service, target: allowed ? api.baseUrl : null,
        initialFolder: _fileSource == 1 ? _folders[1] : '',
        isCurrent: () => mounted && allowed && identical(_configuredArchive, api),
        onPublished: () => published = true,
      )));
    } catch (_) { _showSnack('无法打开存档上传，请检查应用私有存储。'); }
    finally {
      _uploadPageOpen = false;
      if (mounted) {
        _inboundDocuments.setOnChanged(() => unawaited(_refreshInbound()));
        unawaited(_refreshInbound());
        if (published) unawaited(_refreshCloud());
      }
    }
  }

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    if (Platform.isAndroid) {
      _inboundDocuments.setOnChanged(() => unawaited(_refreshInbound()));
      unawaited(_refreshInbound());
    }
    _updateService = widget.updateService ?? AndroidUpdateService();
    unawaited(_checkAppUpdate());
    unawaited(_loadTransferHistory());
    _initialize();
    unawaited(_pruneDownloadCaches());
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      unawaited(_refreshInbound());
      unawaited(_loadTransferHistory());
      unawaited(_checkAppUpdate());
      unawaited(_pruneDownloadCaches());
      if (_archiveLoaded) unawaited(_onAppResumed());
    }
  }

  Future<void> _checkAppUpdate({bool manual = false}) async {
    if (!_updateService.enabled || _checkingUpdate || _installingUpdate) return;
    final last = _lastUpdateCheck;
    if (!manual && last != null &&
        DateTime.now().difference(last) < const Duration(minutes: 15)) return;
    _lastUpdateCheck = DateTime.now();
    if (!mounted) return;
    setState(() {
      _checkingUpdate = true;
      _updateFeedback = null;
    });
    try {
      final state = await _updateService.check();
      if (!mounted) return;
      setState(() {
        _updateCheck = state;
        _updateFeedback = state.available == null
            ? '当前稳定更新渠道没有可用新版本。'
            : '发现新版本 ${state.available!.version}';
      });
    } catch (_) {
      if (mounted) setState(() {
        // A temporary network failure must not remove an earlier known update
        // badge, nor claim that the installed version is current.
        _updateFeedback = '暂时无法检查更新，请稍后重试。';
      });
    } finally {
      if (mounted) setState(() => _checkingUpdate = false);
    }
  }

  Future<void> _downloadAppUpdate() async {
    final update = _availableUpdate;
    if (update == null || _checkingUpdate || _installingUpdate) return;
    if (_activeDownloads.isNotEmpty) {
      _showSnack('请等待正在进行的文件传输完成后再更新应用。');
      return;
    }
    setState(() {
      _installingUpdate = true;
      _updateProgress = 0;
      _updateFeedback = '正在下载安装包…';
    });
    try {
      final result = await _updateService.downloadAndInstall(update, (received, total) {
        if (mounted) setState(() {
          _updateProgress = (received / total).clamp(0.0, 1.0).toDouble();
          _updateFeedback = received == total ? '正在验证安装包…' : '正在下载安装包…';
        });
      });
      if (!mounted) return;
      setState(() {
        _updateFeedback = result == InstallResult.permissionRequired
            ? '请允许本应用安装未知来源应用，返回后再次点击下载并安装。'
            : '请在系统安装界面确认覆盖安装，完成后打开应用。';
      });
    } on PlatformException catch (error) {
      if (mounted) setState(() {
        _updateFeedback = error.code == 'signature'
            ? '当前应用签名与新版不同，无法保留数据覆盖更新。请联系维护者，不要卸载旧版。'
            : '安装包验证或系统安装失败，请重新检查更新。';
      });
    } catch (_) {
      if (mounted) setState(() {
        _updateFeedback = '更新下载或完整性验证失败，未进行安装，请重试。';
      });
    } finally {
      if (mounted) setState(() {
        _installingUpdate = false;
        _updateProgress = null;
      });
    }
  }

  Widget _updateSettingsCard() {
    final update = _availableUpdate;
    final installed = _updateCheck?.installed;
    return Card(child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      ListTile(
        key: const ValueKey('app-update-settings'),
        leading: Badge(
          isLabelVisible: update != null,
          backgroundColor: Colors.red.shade700,
          child: const Icon(Icons.system_update_alt),
        ),
        title: const Text('应用更新'),
        subtitle: Text(installed == null ? '检查 GitHub 正式版本' :
            '当前版本 ${installed.version}（${installed.versionCode}）'),
        trailing: _checkingUpdate ? const SizedBox(width: 20, height: 20,
            child: CircularProgressIndicator(strokeWidth: 2)) : null,
      ),
      if (_updateFeedback != null || _updateProgress != null)
        Padding(padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            if (_updateFeedback != null) Text(_updateFeedback!,
              key: const ValueKey('app-update-feedback')),
            if (_updateProgress != null) ...[
              const SizedBox(height: 8),
              LinearProgressIndicator(value: _updateProgress),
              const SizedBox(height: 4),
              Text('${(_updateProgress! * 100).round()}%'),
            ],
          ])),
      if (update != null || _updateService.enabled)
        Padding(padding: const EdgeInsets.fromLTRB(16, 0, 16, 12),
          child: Wrap(spacing: 8, runSpacing: 8, children: [
            if (update != null) FilledButton.icon(
              key: const ValueKey('app-update-install'),
              onPressed: _checkingUpdate || _installingUpdate ? null : _downloadAppUpdate,
              icon: const Icon(Icons.download),
              label: Text('下载并安装 ${update.version}'),
            ),
            OutlinedButton(
              key: const ValueKey('app-update-check'),
              onPressed: _checkingUpdate || _installingUpdate ? null :
                  () => _checkAppUpdate(manual: true),
              child: const Text('检查更新'),
            ),
          ])),
    ]));
  }

  Future<void> _pruneDownloadCaches() async {
    if (_pruningCaches) return;
    _pruningCaches = true;
    try {
      final tmp = await getTemporaryDirectory();
      await Future.wait<void>([
        ArchiveApiClient.pruneResumeCache(Directory('${tmp.path}/archive-resume')),
        RustBridge.pruneResumeCache(),
      ]);
    } catch (_) {
      // Cache hygiene must not gate pairing, startup or access to valid files.
    } finally {
      _pruningCaches = false;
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
      if (mounted && _tabIndex == 0 && _fileSource == 0 && _pairedPc != null) {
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
          _fileSource = 0;
          _pairedPc = LanQrPayload.fromJson({...metadata, 'token': token});
        }
      } catch (_) {
        _pairedPc = null;
        _lanError = '受保护配对信息不可用，请重新配对';
      }
    }

    if (!mounted) return;
    setState(() => _archiveLoaded = true);
    if (_configuredArchive != null) unawaited(_refreshCloud());
    if (_pairedPc != null) await _refreshLanFiles();
  }

  void _archiveDraftChanged({required bool urlChanged}) {
    if (urlChanged) _tokenController.clear();
    _cloudGeneration++;
    _invalidateGallery(1);
    setState(() {
      _configuredArchive = null;
      _verifiedArchive = null;
      _archiveSession = null;
      _folders[1] = '';
      _searchBySource[1] = '';
      if (_fileSource == 1) _searchController.clear();
      _cloudFiles = const [];
      _onlinePeers = const [];
      _quota = null;
      _loadingCloud = false;
      _cloudError = '配置尚未保存，请保存并连接';
      if (_lastFailedSource == 1) { _lastTransferError = null; _lastFailedSource = null; _lastFailedTitle = null; }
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
      if (!mounted) return;
      _invalidateGallery(1);
      _configuredArchive = candidate;
      _showSnack('独立设备凭据已安全保存');
      await _refreshCloud();
    } catch (e) {
      _showSnack(e is FormatException ? e.message.toString() : _describeCloudError(e));
    } finally {
      if (mounted) setState(() => _savingArchiveSettings = false);
    }
  }

  Future<void> _scanArchiveConfiguration() async {
    if (!_archiveLoaded || _savingArchiveSettings) return;
    final raw = await Navigator.push<String>(context,
      MaterialPageRoute(builder: (_) => const QrScanPage(archiveConfiguration: true)));
    if (raw == null || raw.isEmpty || !mounted || _savingArchiveSettings) return;
    try {
      final config = ArchiveQrConfiguration.parse(raw);
      final confirmed = await showDialog<bool>(context: context, builder: (dialogContext) => AlertDialog(
        title: const Text('导入存档独立授权？'),
        content: Text('将验证并连接 HTTPS 存档服务：\n${config.serverUrl}\n'
            '成功后会替换当前存档连接配置，不影响 P2P 可信设备。'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(dialogContext, false), child: const Text('取消')),
          FilledButton(onPressed: () => Navigator.pop(dialogContext, true), child: const Text('验证并保存')),
        ],
      ));
      if (!mounted || confirmed != true || _savingArchiveSettings) return;
      config.requireFresh();
      setState(() => _savingArchiveSettings = true);
      try {
        final candidate = ArchiveApiClient(baseUrl: config.serverUrl,
          authToken: config.deviceToken,
          resumeRoot: Directory('${(await getTemporaryDirectory()).path}/archive-resume'));
        final ArchiveSession session;
        try { session = await candidate.getSession(); } catch (_) {
          throw const FormatException('无法验证存档独立授权，请检查服务状态及设备凭据');
        }
        config.requireIndependentSession(session);
        config.requireFresh();
        final prefs = await SharedPreferences.getInstance();
        final previousUrl = prefs.getString('server_url') ?? '';
        String? previousToken;
        try {
          if (previousUrl.isNotEmpty) previousToken =
            await SecureCredentials.loadArchiveToken(prefs, previousUrl);
        } catch (_) {
          // Existing damaged credentials are never sent to the new endpoint.
        }
        config.requireFresh();
        await SecureCredentials.saveArchiveToken(candidate.baseUrl, candidate.authToken, prefs);
        try {
          if (!await prefs.setString('server_url', candidate.baseUrl)) {
            throw const FormatException('服务器地址未能保存');
          }
        } catch (_) {
          if (previousToken != null && previousUrl.isNotEmpty) {
            await SecureCredentials.saveArchiveToken(previousUrl, previousToken, prefs);
          } else {
            await SecureCredentials.removeArchiveTokenIfMatches(candidate.baseUrl, candidate.authToken, prefs);
          }
          throw const FormatException('服务器地址未能保存');
        }
        if (!mounted) return;
        setState(() {
          _serverUrlController.text = candidate.baseUrl;
          _tokenController.text = candidate.authToken;
          _invalidateGallery(1);
          _configuredArchive = candidate;
          _verifiedArchive = null;
          _folders[1] = '';
          _searchBySource[1] = '';
          if (_fileSource == 1) _searchController.clear();
          _archiveSession = null;
          _cloudFiles = const [];
          _quota = null;
          _onlinePeers = const [];
        });
        _showSnack('独立设备凭据已验证并保存，可访问存档；P2P 配对未改变');
        await _refreshCloud();
      } finally {
        if (mounted) setState(() => _savingArchiveSettings = false);
      }
    } catch (error) {
      // Never log the QR text or a platform/network exception containing it.
      _showSnack(error is FormatException ? error.message.toString() :
        '存档二维码验证失败，未导入新配置，请检查服务和设备授权。');
    }
  }

  ArchiveApiClient get _api =>
      _verifiedArchive ?? (throw const FormatException('请先连接并验证独立设备凭据'));

  Future<void> _refreshCloud() async {
    if (!mounted) return;
    final generation = ++_cloudGeneration;
    _invalidateGallery(1);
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
          _cloudError = _describeCloudError(e);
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

  String _describeCloudError(Object error) {
    final text = error.toString();
    if (text.contains('管理员 Token')) return '手机必须使用独立设备凭据，不能使用管理员凭据。';
    if (text.contains('HTTP 401') || text.contains('HTTP 403') || text.contains('读取权限')) {
      return '设备授权无效或已撤销，请在电脑重新授权。';
    }
    if (text.contains('HTTP 429') || text.contains('HTTP 503')) return '服务正忙，请稍后重试。';
    if (_configuredArchive == null) return '尚未配置存档服务，请在「我的」中完成连接。';
    return '暂时无法读取存档，请检查服务状态、网络与配置后重试。';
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
      _showSnack('删除未确认，请刷新存档并检查授权。');
    }
  }

  DownloadJob? _startTrackedDownload(String key, String title, {GalleryScope? scope}) {
    if(_activeDownloads.contains(key))return null;
    if(_activeDownloads.length>=4){
      _showSnack('最多同时下载四个文件，请等待现有任务完成');
      return null;
    }
    late final DownloadJob job;
    job=DownloadJob(onChanged:() {
      if(mounted && identical(_downloadJobs[key],job)) setState((){});
      scope?.jobChanged();
    });
    setState((){
      _activeDownloads.add(key);
      _downloadJobs[key]=job;
      _historyTickets[key]=_history.begin();
      _transferViews[key]=_ActiveDownload(title,'正在连接',null);
      _lastTransferError=null;
      _lastFailedSource=null;_lastFailedTitle=null;
    });
    scope?.attachJob(job);
    return job;
  }

  void _trackDownload(String key,DownloadJob job,String title,String route,[DownloadProgress? progress]){
    if(!mounted||!identical(_downloadJobs[key],job)||job.cancelRequested)return;
    setState(()=>_transferViews[key]=_ActiveDownload(title,route,progress));
  }

  void _finishTrackedDownload(String key,DownloadJob job) {
    if(!identical(_downloadJobs[key],job))return;
    _activeDownloads.remove(key);
    _downloadJobs.remove(key);
    _historyTickets.remove(key);
    _transferViews.remove(key);
    job.finish();
    if(mounted)setState((){});
  }

  void _recordDownloadError(Object error, FileEntry file, {required int source}) {
    if(error is TransferCancelled) {
      // Explicit cancellation is a terminal outcome, never a failure/retry.
      _showSnack(error.toString());
      return;
    }
    final message = safeDownloadError(error);
    if(mounted)setState(() {
      _lastTransferError = message;
      _lastFailedTitle = file.fileName;
      _lastFailedSource = source;
    });
    _showSnack(message);
  }

  void _returnToRetryFile() {
    final source = _lastFailedSource;
    final title = _lastFailedTitle;
    if (source == null || title == null) return;
    setState(() {
      _tabIndex = 0;
      _changeFileSource(source);
      _searchController.text = title;
      _searchBySource[source] = title;
      _fileBrowseOptions[source] = _fileBrowseOptions[source].withFilter(FileTypeFilter.all);
    });
    // Refresh under the *current* authorization and ask the user to select
    // the file again. Never retry a stale saved path/token automatically.
    unawaited(_refreshSelectedFiles());
  }

  String _transferBytes(int bytes){
    if(bytes<1024)return '$bytes B';
    if(bytes<1024*1024)return '${(bytes/1024).toStringAsFixed(1)} KB';
    if(bytes<1024*1024*1024)return '${(bytes/(1024*1024)).toStringAsFixed(1)} MiB';
    return '${(bytes/(1024*1024*1024)).toStringAsFixed(2)} GiB';
  }

  void _completeTrackedDownload(String key,DownloadJob job,String title,DownloadReceipt receipt) {
    if (!identical(_downloadJobs[key],job)) return;
    final ticket=_historyTickets[key];
    final elapsed=receipt.attemptElapsedMs;
    if(ticket!=null && elapsed!=null) {
      unawaited(() async {
        try {
          final record=TransferHistoryRecord.fromVerifiedReceipt(receipt,attemptElapsedMs:elapsed,
            archiveResumedBytes:receipt.archiveResumedBytes);
          final stored=await _history.add(ticket,record,sessionTitle:title);
          if(stored && mounted && _historyWarning) setState(()=>_historyWarning=false);
        } catch (_) {
          if(mounted) setState(()=>_historyWarning=true);
        }
      }());
    }
    _finishTrackedDownload(key,job);
  }

  Widget _buildTransfersTab() {
    return ListView(
      padding: const EdgeInsets.fromLTRB(16, 4, 16, 24),
      children: [
        _sectionLabel('正在传输', '${_transferViews.length}/4 项'),
        if (_transferViews.isEmpty)
          _infoCard(Icons.swap_vert, '没有正在传输的文件', '打开文件时可以在这里查看实际下载进度。'),
        for (final entry in _transferViews.entries)
          ActiveTransferCard(title:entry.value.title,route:entry.value.route,
            progress:entry.value.progress,job:_downloadJobs[entry.key]!),
        if (_lastTransferError != null)
          TransferRecoveryNotice(
            title: _lastFailedTitle,
            message: _lastTransferError!,
            onDismiss: () => setState(() {
              _lastTransferError = null; _lastFailedSource = null; _lastFailedTitle = null;
            }),
            onRetry: _lastFailedSource != null && _lastFailedTitle != null ? _returnToRetryFile : null,
          ),
        const SizedBox(height: 16),
        TransferHistoryPanel(store:_history),
        if(_historyWarning) const Text('部分历史统计未能读取或保存；已校验文件不受影响。'),
        const SizedBox(height: 8),
        Text('通过完整性校验后可预览、分享或「保存到手机」。预览缓存会被系统回收；已保存的公共文件可离线访问。',
          style: Theme.of(context).textTheme.bodySmall),
      ],
    );
  }

  Future<void> _openImageGallery(FileEntry selected, int source) async {
    final pc = _pairedPc;
    final archive = _verifiedArchive;
    final epoch = _galleryEpochs[source].value;
    bool current() => mounted && _galleryEpochs[source].value == epoch &&
      (source == 0 ? pc != null && identical(pc, _pairedPc) :
        archive != null && identical(archive, _configuredArchive) &&
        identical(archive, _verifiedArchive) && _archiveSession?.mobileAllowed == true);
    final scope = GalleryScope(current, _galleryEpochs[source]);
    if (!scope.active) return;
    final entries = galleryEntries(source == 0 ? _lanFiles : _cloudFiles, selected, _fileBrowseOptions[source]);
    final index = entries.indexWhere((entry) => entry.relativePath == selected.relativePath);
    if (index < 0) return;
    await Navigator.push<void>(context, MaterialPageRoute(builder: (_) =>
      ImageGalleryPage(entries: entries, initialIndex: index, scope: scope,
        load: (entry, request) => _loadGalleryImage(entry, source, pc, archive, request))));
    scope.close();
  }

  Future<GalleryDocument> _loadGalleryImage(FileEntry file, int source,
      LanQrPayload? pc, ArchiveApiClient? archive, GalleryScope scope) async {
    scope.requireActive();
    final key = '${source == 0 ? 'lan' : 'cloud'}:${file.relativePath}';
    final job=_startTrackedDownload(key,file.fileName,scope:scope);
    if(job==null) throw StateError('download busy');
    File? destination;
    var keep = false;
    try {
      destination = await createPreviewDestination(await getTemporaryDirectory(), file.fileName);
      job.checkpoint();
      scope.requireActive();
      // Archive gallery entries are downloaded from the archive itself, never
      // an identically named PC file; PC entries never fall back to archive.
      final routes = source == 0 ? await _currentPcRoutes(pc!) : [const DownloadCandidate('ServerArchive')];
      job.checkpoint();
      scope.requireActive();
      final receipt=await downloadWithFallback(routes:routes,file:file,
        destPath:destination.path,archive:source==1?archive:null,
        p2pTransfer:RustBridge.p2pDownloadFile,p2pProgressTransfer:RustBridge.p2pDownloadFile,
        job:job,cancellableP2pTransfer:_cancellableP2p,isCurrent:()=>scope.active,
        onAttempt:(r){if(scope.active) _trackDownload(key,job,file.fileName,_routeLabel(r));},
        onProgress:(r,p){if(scope.active) _trackDownload(key,job,file.fileName,_routeLabel(r),p);});
      scope.requireActive();
      final document = VerifiedDocument.fromDownload(destination.path, receipt);
      _completeTrackedDownload(key, job, file.fileName, receipt);
      keep = true;
      return GalleryDocument(document, receipt);
    } on PublishedTransferFailure {
      keep=true;
      rethrow;
    } finally {
      _finishTrackedDownload(key,job);
      if (!keep && destination != null) {
        try { await destination.parent.delete(recursive: true); }
        on FileSystemException { if(job.cancelRequested) throw const TransferCancelled(cleanupFailed:true); }
      }
    }
  }

  Future<void> _openCloudFile(FileEntry file, {DocumentAction action = DocumentAction.preview}) async {
    if (action == DocumentAction.preview && isGalleryImage(file)) {
      await _openImageGallery(file, 1);
      return;
    }
    final key = 'cloud:${file.relativePath}';
    final job=_startTrackedDownload(key,file.fileName);
    if(job==null) return;

    File? destination;
    var previewOpened = false;
    var preserveUnconfirmedPublication=false;
    try {
      final api = _api;
      final paired = _pairedPc;
      job.checkpoint();
      final peerHints = _pairedPc != null && _rustVersion != null
          ? await _freshPeerHints()
          : const <PeerStatus>[];
      job.checkpoint();
      final routes = planDownloadRoutes(
        rustAvailable: _rustVersion != null,
        paired: paired,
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
        job:job,cancellableP2pTransfer:_cancellableP2p,
        isCurrent:()=>mounted && identical(_verifiedArchive,api) && identical(_pairedPc,paired),
        onAttempt: (route) => _trackDownload(key,job,file.fileName,_routeLabel(route)),
        onProgress: (route,p) => _trackDownload(key,job,file.fileName,_routeLabel(route),p),
      );

      if (!mounted || !identical(_verifiedArchive,api) || !identical(_pairedPc,paired)) return;
      final document = VerifiedDocument.fromDownload(destPath, usedRoute);
      _completeTrackedDownload(key, job, file.fileName, usedRoute);
      if (action == DocumentAction.preview) {
        previewOpened = true;
        await Navigator.push(
          context,
          MaterialPageRoute(
            builder: (_) => PreviewPage(
              title: file.fileName,
              document: document,
              routeLabel: usedRoute.displayLabel,
              listedModifiedAt: file.modifiedAt,
            ),
          ),
        );
      } else {
        await presentDocumentAction(context, document, action);
      }
    } catch (e) {
      Object error=e;
      if(e is PublishedTransferFailure) preserveUnconfirmedPublication=true;
      if(e is TransferCancelled && destination!=null) {
        try { await destination.parent.delete(recursive:true); destination=null; }
        on FileSystemException { error=const TransferCancelled(cleanupFailed:true); }
      }
      _recordDownloadError(error, file, source: 1);
    } finally {
      _finishTrackedDownload(key,job);
      // Successful previews remain in the app cache for external file viewers.
      if (!previewOpened && !preserveUnconfirmedPublication && destination != null) {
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
    if (_claimingPair) { _showSnack('正在领取授权，请稍候'); return; }
    if (_rustVersion == null) {
      _showSnack('受保护设备身份不可用，不能进行配对');
      return;
    }
    // A new scan is explicit; never claim an older request while the scanner
    // is open. If scanning is cancelled, its manual claim remains available.
    _pairPoller.stop();
    if (_autoClaiming) setState(() => _autoClaiming = false);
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
      final requestId = response['request_id'];
      final fingerprint = response['device_node_id'];
      if (requestId is! String || requestId.isEmpty || fingerprint is! String ||
          fingerprint.isEmpty || fingerprint != _localNodeId) {
        throw const FormatException('配对请求身份不匹配');
      }
      setState(() {
        _tabIndex = 2;
        _pendingPair = LanQrPayload.fromJson({
          ...payload.toJson(),
          'token': '',
        });
        _pendingRequestId = requestId;
        _pendingFingerprint = fingerprint;
        _autoClaiming = true;
        _lanError = null;
      });
      _pairPoller.start(() {
        if (_pendingRequestId != requestId) return Future.value(PairClaimOutcome.granted);
        return _claimPairing(automatic: true);
      }, onStopped: () {
        if (mounted && _pendingRequestId == requestId) setState(() => _autoClaiming = false);
      });
      _showSnack('请在电脑端批准可浏览、下载的访问权限，手机将自动领取。');
    } catch (_) {
      _showSnack('配对申请未确认，请检查电脑和邀请码后重试。');
    }
  }

  Future<PairClaimOutcome> _claimPairing({bool automatic = false}) async {
    final pending = _pendingPair;
    final request = _pendingRequestId;
    final fingerprint = _pendingFingerprint;
    if (pending == null || request == null) return PairClaimOutcome.granted;
    if (_claimingPair) return PairClaimOutcome.busy;
    if (!mounted) return PairClaimOutcome.error;
    setState(() => _claimingPair = true);
    try {
      final response = await RustBridge.claimDevicePairing(
        nodeId: pending.irohNodeId,
        lanAddrs: pending.lanAddrs,
        requestId: request,
      );
      if (response['status'] == 'waiting') {
        if (!automatic) _showSnack('等待电脑端批准');
        return PairClaimOutcome.waiting;
      }
      final token = response['token'];
      if (_pendingRequestId != request || response['status'] != 'granted' ||
          token is! String || !isValidAccessToken(token) ||
          response['device_node_id'] != fingerprint || fingerprint != _localNodeId) {
        throw const FormatException('授权响应不匹配');
      }
      final previous = _pairedPc;
      final prefs = await SharedPreferences.getInstance();
      await SecureCredentials.writePeerToken(pending.irohNodeId, token);
      if (!await prefs.setString(
        'paired_pc',
        jsonEncode({...pending.toJson(), 'token': ''}),
      )) {
        // Preserve an older valid same-PC credential if replacing metadata
        // fails, instead of silently wiping the existing pairing.
        if (previous != null && previous.irohNodeId == pending.irohNodeId) {
          await SecureCredentials.writePeerToken(previous.irohNodeId, previous.token);
        } else {
          await SecureCredentials.deletePeerToken(pending.irohNodeId);
        }
        throw const FormatException('配对元数据保存失败，请在电脑端撤销旧申请后重试');
      }
      _pairPoller.stop();
      if (!mounted) return PairClaimOutcome.granted;
      setState(() {
        _lanGeneration++;
        _invalidateGallery(0);
        _loadingLan = false;
        _pairedPc = LanQrPayload.fromJson({...pending.toJson(), 'token': token});
        _pendingPair = null;
        _pendingRequestId = null;
        _pendingFingerprint = null;
        _autoClaiming = false;
        _pcListPath = null;
        _lanFiles = const [];
        _folders[0] = '';
        _tabIndex = 0;
        _changeFileSource(0);
        _searchBySource[0] = '';
        _searchController.clear();
      });
      if (previous != null && previous.irohNodeId != pending.irohNodeId) {
        try { await SecureCredentials.deletePeerToken(previous.irohNodeId); } catch (_) {}
      }
      _showSnack('配对成功，可以浏览及下载电脑文件，无需存档授权');
      await _refreshLanFiles();
      return PairClaimOutcome.granted;
    } catch (_) {
      if (!automatic) _showSnack('领取授权未确认，请在电脑核对批准状态后重试。');
      return PairClaimOutcome.error;
    } finally {
      if (mounted) setState(() => _claimingPair = false);
    }
  }

  void _cancelPendingPair() {
    if (_claimingPair) return;
    _pairPoller.stop();
    setState(() {
      _pendingPair = null;
      _pendingRequestId = null;
      _pendingFingerprint = null;
      _autoClaiming = false;
    });
  }

  Future<void> _forgetPairing() async {
    if (_claimingPair || _pendingPair != null) {
      _showSnack('请先完成或取消正在领取的配对申请。');
      return;
    }
    final pc = _pairedPc;
    if (pc == null) return;
    final confirmed = await showDialog<bool>(context: context, builder: (dialogContext) => AlertDialog(
      title: const Text('解除本机配对？'),
      content: const Text('本机会移除保存的配对信息。电脑端授权仍需在电脑上撤销，不会删除文件。'),
      actions: [
        TextButton(onPressed: () => Navigator.pop(dialogContext, false), child: const Text('取消')),
        FilledButton(onPressed: () => Navigator.pop(dialogContext, true), child: const Text('解除配对')),
      ],
    ));
    if (!mounted || confirmed != true || _pairedPc?.token != pc.token ||
        _claimingPair || _pendingPair != null) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await SecureCredentials.deletePeerToken(pc.irohNodeId);
      await prefs.remove('paired_pc');
      if (!mounted) return;
      setState(() {
        _lanGeneration++;
        _invalidateGallery(0);
        _loadingLan = false;
        _pairedPc = null;
        _folders[0] = '';
        _searchBySource[0] = '';
        if (_fileSource == 0) _searchController.clear();
        if (_lastFailedSource == 0) { _lastTransferError = null; _lastFailedTitle = null; _lastFailedSource = null; }
        _pcListPath = null;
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
    final generation = ++_lanGeneration;
    setState(() {
      _loadingLan = true;
      _lanError = null;
      _lanFiles = const [];
      _pcListPath = null;
    });
    try {
      final routes = await _currentPcRoutes(pc);
      for (final candidate in routes) {
        if (!mounted || generation != _lanGeneration || _pairedPc?.token != pc.token) return;
        try {
          final listing = await RustBridge.p2pListFiles(
            nodeId: candidate.nodeId!,
            lanAddrs: candidate.lanAddrs,
            relayUrl: candidate.relayUrl,
            useFreshHints: candidate.useFreshHints,
            token: candidate.token,
          );
          listing.files.sort((a, b) => b.modifiedAt.compareTo(a.modifiedAt));
          if (mounted && generation == _lanGeneration && _pairedPc?.token == pc.token) {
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
    } catch (_) {
      if (mounted && generation == _lanGeneration && _pairedPc?.token == pc.token)
        setState(() {
          _lanFiles = const [];
          _lanError = "电脑暂不可达，请检查电脑是否在线、局域网或私有中继后重试。";
        });
    } finally {
      if (mounted && generation == _lanGeneration) setState(() => _loadingLan = false);
    }
  }

  Future<void> _openLanFile(FileEntry file, {DocumentAction action = DocumentAction.preview}) async {
    if (action == DocumentAction.preview && isGalleryImage(file)) {
      await _openImageGallery(file, 0);
      return;
    }
    final pc = _pairedPc;
    final key = 'lan:${file.relativePath}';
    if(pc==null) return;
    final job=_startTrackedDownload(key,file.fileName);
    if(job==null) return;
    File? destination;
    var previewOpened = false;
    var preserveUnconfirmedPublication=false;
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
        job:job,cancellableP2pTransfer:_cancellableP2p,
        isCurrent:()=>mounted && identical(_pairedPc,pc),
        onAttempt: (route) => _trackDownload(key,job,file.fileName,_routeLabel(route)),
        onProgress: (route,p) => _trackDownload(key,job,file.fileName,_routeLabel(route),p),
      );
      if (!mounted || !identical(_pairedPc,pc)) return;
      final document = VerifiedDocument.fromDownload(destPath, usedRoute);
      _completeTrackedDownload(key, job, file.fileName, usedRoute);
      if (action == DocumentAction.preview) {
        previewOpened = true;
        await Navigator.push(
          context,
          MaterialPageRoute(
            builder: (_) => PreviewPage(
              title: file.fileName,
              document: document,
              routeLabel: usedRoute.displayLabel,
              listedModifiedAt: file.modifiedAt,
            ),
          ),
        );
      } else {
        await presentDocumentAction(context, document, action);
      }
    } catch (e) {
      Object error=e;
      if(e is PublishedTransferFailure) preserveUnconfirmedPublication=true;
      if(e is TransferCancelled && destination!=null) {
        try { await destination.parent.delete(recursive:true); destination=null; }
        on FileSystemException { error=const TransferCancelled(cleanupFailed:true); }
      }
      _recordDownloadError(error, file, source: 0);
    } finally {
      _finishTrackedDownload(key,job);
      if (!previewOpened && !preserveUnconfirmedPublication && destination != null) {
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
    _pairPoller.stop();
    if (Platform.isAndroid) _inboundDocuments.setOnChanged(null);
    _history.dispose();
    for (final epoch in _galleryEpochs) { epoch.dispose(); }
    _serverUrlController.dispose();
    _tokenController.dispose();
    _relayController.dispose();
    _searchController.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final titles = ['文件', '传输', '我的'];
    final scheme = Theme.of(context).colorScheme;
    return Scaffold(
      appBar: AppBar(
        title: Text(titles[_tabIndex]),
        actions: [
          if (Platform.isAndroid && (_tabIndex == 0 || _tabIndex == 1))
            IconButton(icon: const Icon(Icons.upload_file), tooltip: "存档上传与分享接收", onPressed: _openUploadQueue),
          if (_tabIndex == 0)
            IconButton(
              icon: const Icon(Icons.refresh), tooltip: '刷新文件',
              onPressed: _refreshSelectedFiles,
            ),
          if (_tabIndex == 2)
            IconButton(icon: const Icon(Icons.add), tooltip: '配对设备', onPressed: _scanAndPairLan),
        ],
      ),
      body: Column(children: [
        if (Platform.isAndroid && _inboundCount > 0)
          ListTile(leading: const Icon(Icons.inbox), title: Text("有 $_inboundCount 批文件待处理"),
            subtitle: const Text("需手动确认存档上传"), onTap: _openUploadQueue),
        if (_tabIndex != 1 && (_transferViews.isNotEmpty || _lastTransferError != null))
          Material(color: scheme.primaryContainer, child: ListTile(
            dense: true,
            leading: const Icon(Icons.swap_vert),
            title: Text(_transferViews.isNotEmpty ? '正在传输 ${_transferViews.length} 项' : '有传输失败待查看'),
            trailing: const Icon(Icons.chevron_right),
            onTap: () => setState(() => _tabIndex = 1),
          )),
        Expanded(child: IndexedStack(
          index: _tabIndex,
          children: [_buildFilesTab(), _buildTransfersTab(), _buildMyTab()],
        )),
      ]),
      bottomNavigationBar: NavigationBar(
        selectedIndex: _tabIndex,
        onDestinationSelected: (idx) {
          setState(() => _tabIndex = idx);
          if (idx == 0 && _fileSource == 0 && _pairedPc != null && _pcListPath == null && !_loadingLan) {
            unawaited(_refreshLanFiles());
          }
        },
        destinations: [
          const NavigationDestination(icon: Icon(Icons.folder_outlined), selectedIcon: Icon(Icons.folder), label: '文件'),
          const NavigationDestination(icon: Icon(Icons.swap_vert), label: '传输'),
          NavigationDestination(icon: Badge(
            key: const ValueKey('app-update-badge'),
            isLabelVisible: _availableUpdate != null,
            backgroundColor: Colors.red.shade700,
            child: const Icon(Icons.devices_outlined),
          ), label: '我的'),
        ],
      ),
    );
  }

  Widget _sectionLabel(String title, [String? detail]) => Padding(
    padding: const EdgeInsets.fromLTRB(1, 6, 1, 10),
    child: Row(children: [
      Expanded(child: Text(title, style: Theme.of(context).textTheme.titleMedium?.copyWith(fontWeight: FontWeight.w600))),
      if (detail != null) Text(detail, style: Theme.of(context).textTheme.bodySmall),
    ]),
  );

  Widget _infoCard(IconData icon, String title, String subtitle, {Widget? action}) {
    final scheme = Theme.of(context).colorScheme;
    return Card(child: Padding(
      padding: const EdgeInsets.all(16),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Icon(icon, color: scheme.primary),
          const SizedBox(width: 12),
          Expanded(child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(title, style: const TextStyle(fontWeight: FontWeight.w600)),
            const SizedBox(height: 4),
            Text(subtitle, style: Theme.of(context).textTheme.bodySmall),
          ])),
        ]),
        if (action != null) ...[const SizedBox(height: 12), action],
      ]),
    ));
  }

  Future<void> _refreshSelectedFiles() async {
    if (_fileSource == 0) {
      if (_pairedPc != null) await _refreshLanFiles();
    } else if (_configuredArchive != null) {
      await _refreshCloud();
    }
  }

  void _changeFileSource(int index) {
    _searchBySource[_fileSource] = _searchController.text;
    _fileSource = index;
    _searchController.text = _searchBySource[index];
  }

  void _selectSource(int index) {
    if (_fileSource == index) return;
    setState(() => _changeFileSource(index));
    unawaited(_refreshSelectedFiles());
  }

  void _openMy({bool advanced = false}) {
    setState(() {
      _tabIndex = 2;
      if (advanced) _advancedOpen = true;
    });
  }

  Widget _buildFilesTab() {
    final pc = _pairedPc;
    final archive = _fileSource == 1;
    final loading = archive ? _loadingCloud : _loadingLan;
    final error = archive ? _cloudError : _lanError;
    final source = archive ? _cloudFiles : _lanFiles;
    final tree = FileTree(source);
    final browse = FileBrowseView.fromTree(tree, _folders[_fileSource],
      _searchController.text, _fileBrowseOptions[_fileSource]);
    final query = browse.query;
    final folder = browse.folder;
    final files = loading ? const <FileEntry>[] : browse.rows;
    void clearFilters() {
      setState(() {
        _searchController.clear();
        _searchBySource[_fileSource] = '';
        _fileBrowseOptions[_fileSource] = browse.options.withFilter(FileTypeFilter.all);
      });
    }
    void enterFolder(String path) {
      setState(() {
        _folders[_fileSource] = tree.nearestDirectory(path);
        _searchController.clear();
        _searchBySource[_fileSource] = '';
      });
    }
    final scheme = Theme.of(context).colorScheme;
    final hasAccess = archive ? _verifiedArchive != null : pc != null && _pcListPath != null;
    final headers = <Widget>[
      FileSourceSelector(source:_fileSource,onChanged:_selectSource),
      const SizedBox(height: 12),
      if (!_archiveLoaded)
        _infoCard(Icons.hourglass_empty, '正在读取配置', '正在初始化本机身份和访问设置。')
      else if (!archive && pc == null)
        _infoCard(Icons.devices, _pendingPair == null ? '尚未配对电脑' : '等待电脑批准',
          _pendingPair == null ? '首次请在同一局域网。电脑设置共享文件夹后扫码配对，即可浏览及下载文件，不会修改电脑文件。' :
            (_autoClaiming ? '请在电脑核对指纹并批准，手机将自动领取。' : '自动领取已暂停，请到「我的」手动领取或重新扫码。'),
          action: FilledButton.icon(
            onPressed: _pendingPair == null ? _scanAndPairLan : () => _openMy(),
            icon: const Icon(Icons.qr_code_scanner),
            label: Text(_pendingPair == null ? '扫码配对电脑' : '查看配对申请')))
      else if (archive && _configuredArchive == null)
        _infoCard(Icons.cloud_off_outlined, '尚未连接存档服务', _cloudError ?? '局域网电脑文件可以独立访问。需要存档时，使用电脑签发的设备凭据。',
          action: OutlinedButton(onPressed: () => _openMy(advanced: true), child: const Text('连接存档服务')))
      else
        _infoCard(archive ? Icons.cloud_outlined : Icons.computer,
          archive ? '服务器存档' : pc!.deviceName,
          loading ? '正在读取文件列表' : hasAccess ?
            (archive ? '设备读取授权已验证' : '可浏览、下载 · 不修改电脑文件 · 最近一次列表读取成功') :
            '尚未取得文件列表，请检查连接',
          action: !archive && _pcListPath != null ? Text('最近一次读取路径：$_pcListPath',
            style: Theme.of(context).textTheme.bodySmall) : null),
      if (archive && _quota != null) ...[
        const SizedBox(height: 10),
        Card(child: Padding(padding: const EdgeInsets.all(14), child: Column(
          crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text('存档空间 ${_transferBytes(_quota!.usedBytes)} / ${_transferBytes(_quota!.limitBytes)}'),
            const SizedBox(height: 7),
            LinearProgressIndicator(value: _quota!.ratio, minHeight: 6,
              borderRadius: BorderRadius.circular(4),
              color: _quota!.isFull ? scheme.error : _quota!.warningReached ? Colors.amber.shade800 : scheme.primary),
            if (_quota!.warningReached) Text(_quota!.isFull ? '空间已满' : '空间使用超过 90%'),
          ],
        ))),
      ],
      const SizedBox(height: 12),
      if (error != null && (archive ? _configuredArchive != null : pc != null))
        _infoCard(Icons.error_outline, '无法读取文件', error,
          action: OutlinedButton.icon(onPressed: _refreshSelectedFiles, icon: const Icon(Icons.refresh), label: const Text('重试'))),
      if (hasAccess || source.isNotEmpty) ...[
        TextField(controller: _searchController, onChanged: (value) => setState(() {
          _searchBySource[_fileSource] = value;
        }),
          decoration: InputDecoration(prefixIcon: const Icon(Icons.search), hintText: '搜索文件名称或路径',
            suffixIcon: query.isEmpty ? null : IconButton(icon: const Icon(Icons.clear), tooltip: '清除搜索',
              onPressed: () => setState(() {
                _searchController.clear();
                _searchBySource[_fileSource] = '';
              })))),
        const SizedBox(height: 8),
        FileBrowseControls(options:browse.options,onChanged:(options) => setState(() {
          _fileBrowseOptions[_fileSource] = options;
        })),
        const SizedBox(height: 10),
        if (query.isNotEmpty)
          Text('搜索全部文件夹', style: Theme.of(context).textTheme.bodySmall)
        else ...[
          Wrap(spacing: 2, crossAxisAlignment: WrapCrossAlignment.center, children: [
            TextButton(onPressed: folder.isEmpty ? null : () => enterFolder(''), child: const Text('根目录')),
            if (folder.isNotEmpty)
              for (var i = 0; i < folder.split('/').length; i++) ...[
                const Icon(Icons.chevron_right, size: 16),
                TextButton(
                  onPressed: i == folder.split('/').length - 1 ? null :
                    () => enterFolder(folder.split('/').take(i + 1).join('/')),
                  child: Text(folder.split('/')[i], overflow: TextOverflow.ellipsis),
                ),
              ],
          ]),
          if (folder.isNotEmpty)
            OutlinedButton.icon(onPressed: () => enterFolder(FileTree.parentOf(folder)),
              icon: const Icon(Icons.arrow_upward), label: const Text('返回上级目录')),
        ],
        const SizedBox(height: 6),
        if (!loading) _sectionLabel('文件与文件夹', '${files.length} 项'),
        if (!loading && (browse.noMatch || files.isEmpty))
          FileBrowseStatus(noMatch:browse.noMatch,hasFolders:files.any((file)=>file.isDir),
            onClear:browse.noMatch?clearFilters:null),
      ],
      if (loading) const FileBrowseStatus(loading:true),
      if (archive && _archiveSession?.canHistoryRead == true)
        Padding(padding: const EdgeInsets.symmetric(vertical: 8), child: OutlinedButton.icon(
          onPressed: _openHistory, icon: const Icon(Icons.history), label: const Text('历史版本与回收站'),
        )),
    ];
    return RefreshIndicator(
      onRefresh: _refreshSelectedFiles,
      child: ListView.builder(
        physics: const AlwaysScrollableScrollPhysics(),
        padding: const EdgeInsets.fromLTRB(16, 4, 16, 24),
        itemCount: headers.length + files.length,
        itemBuilder: (context, index) {
          if (index < headers.length) return headers[index];
          final file = files[index - headers.length];
          final key = '${archive ? "cloud" : "lan"}:${file.relativePath}';
          return ColoredBox(color: scheme.surface, child: Column(children: [
            FileBrowseRow(
              entry:file,
              searching:query.isNotEmpty,
              enabled:hasAccess&&!loading,
              busy:_activeDownloads.contains(key),
              onAction:(action) {
                if (archive) { unawaited(_openCloudFile(file, action: action)); }
                else { unawaited(_openLanFile(file, action: action)); }
              },
              onDelete:archive && _archiveSession?.canDelete == true ?
                () => unawaited(_deleteCloudFile(file)) : null,
              onOpen:() {
                if (file.isDir) { enterFolder(file.relativePath); }
                else if (archive) { unawaited(_openCloudFile(file)); }
                else { unawaited(_openLanFile(file)); }
              },
            ),
            Divider(height: 1, color: scheme.outlineVariant),
          ]));
        },
      ),
    );
  }

  String _diagnosticSnapshot() => formatMobileDiagnostic(
    loaded: _archiveLoaded, coreReady: _rustVersion != null, paired: _pairedPc != null,
    pcRead: _pcListPath != null, pcLoading: _loadingLan, pcFailed: _lanError != null,
    archiveConfigured: _configuredArchive != null, archiveVerified: _verifiedArchive != null,
    archiveLoading: _loadingCloud, archiveFailed: _cloudError != null,
    historyRead: _archiveSession?.canHistoryRead == true,
    historyRestore: _archiveSession?.canHistoryRestore == true,
    quotaKnown: _quota != null, quotaFull: _quota?.isFull == true,
    quotaWarning: _quota?.warningReached == true,
    relayConfigured: _relayActive.isNotEmpty, relayRestartNeeded: _relaySaved != _relayActive,
    activeTransfers: _transferViews.length, completedTransfers: _history.entries.length,
    transferFailed: _lastTransferError != null,
  );

  Future<void> _showDiagnostic() async {
    var snapshot = _diagnosticSnapshot();
    var feedback = '仅限状态和数量；不含文件名、路径、地址、密钥或凭据。';
    var busy = false;
    await showDialog<void>(context: context, builder: (dialogContext) => StatefulBuilder(
      builder: (context, updateDialog) => AlertDialog(
        title: const Text('连接诊断'),
        content: SingleChildScrollView(child: Column(
          mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(feedback, key: const ValueKey('diagnostic-feedback')),
            const SizedBox(height: 12),
            SelectableText(snapshot, key: const ValueKey('diagnostic-text')),
          ],
        )),
        actions: [
          TextButton(onPressed: busy ? null : () async {
            updateDialog(() { busy = true; feedback = '正在重新检查已配置连接…'; });
            try {
              await Future.wait([
                if (_pairedPc != null) _refreshLanFiles(),
                if (_configuredArchive != null) _refreshCloud(),
              ]);
              if (!dialogContext.mounted || !mounted) return;
              updateDialog(() { snapshot = _diagnosticSnapshot(); feedback = '已更新检查；配置不代表已连通。'; });
            } finally {
              if (dialogContext.mounted) updateDialog(() { busy = false; });
            }
          }, child: const Text('重新检查')),
          FilledButton(onPressed: busy ? null : () async {
            try {
              await Clipboard.setData(ClipboardData(text: snapshot));
              if (dialogContext.mounted) updateDialog(() => feedback = '已复制脱敏诊断。');
            } catch (_) {
              if (dialogContext.mounted) updateDialog(() => feedback = '自动复制不可用，请长按诊断文字手动复制。');
            }
          }, child: const Text('复制脱敏诊断')),
          TextButton(onPressed: () => Navigator.of(dialogContext).pop(), child: const Text('关闭')),
        ],
      ),
    ));
  }

  Widget _buildMyTab() {
    final pc = _pairedPc;
    final scheme = Theme.of(context).colorScheme;
    return ListView(
      key: const ValueKey("my-settings"),
      padding: const EdgeInsets.fromLTRB(16, 4, 16, 24),
      children: [
        _sectionLabel('P2P 可信设备'),
        _infoCard(Icons.computer, pc == null ? '尚未配对电脑' : pc.deviceName,
          pc == null ? '在电脑生成邀请，扫码后由电脑确认身份。' :
            (_onlinePc != null ? '可信配对 · 最近心跳在线 · 可浏览、下载，不改电脑文件' : '可信配对 · 可浏览、下载，不改电脑文件'),
          action: Wrap(spacing: 8, runSpacing: 8, children: [
            FilledButton.icon(onPressed: _scanAndPairLan, icon: const Icon(Icons.qr_code_scanner),
              label: Text(pc == null ? '扫码配对' : '重新配对')),
            if (pc != null) OutlinedButton(onPressed: _forgetPairing, child: const Text('解除本机配对')),
            if (_pendingPair != null) FilledButton(onPressed: _claimingPair ? null : () => _claimPairing(),
              child: Text(_claimingPair ? '正在领取授权' : '手动领取授权')),
            if (_pendingPair != null) OutlinedButton(onPressed: _claimingPair ? null : _cancelPendingPair,
              child: const Text('取消申请')),
          ])),
        if (_pendingPair != null) ...[
          const SizedBox(height: 8),
          _infoCard(Icons.shield_outlined, '请在电脑核对设备指纹',
            '${_pendingFingerprint ?? '等待安全配对信息'}\n'
            '${_autoClaiming ? '批准后手机将自动领取。' : '自动领取已暂停，可手动领取或重新扫码。'}'),
        ],
        if (pc != null)
          ExpansionTile(title: const Text('配对详情'), children: [
            Padding(padding: const EdgeInsets.all(12), child: SelectableText(
              '局域网地址：${pc.lanAddrs.join(", ")}\n设备公钥：${pc.irohNodeId}')),
          ]),
        const SizedBox(height: 14),
        _sectionLabel('存档服务器独立授权（可选）'),
        Card(child: Column(children: [
          ListTile(leading: Icon(Icons.cloud_outlined, color: scheme.primary),
            title: Text(_verifiedArchive != null ? '存档服务已验证' : '存档服务'),
            subtitle: Text(_verifiedArchive != null ? '独立设备凭据 · 读取授权' : '可选，不影响 P2P 浏览及下载；需电脑签发设备凭据'),
            trailing: const Icon(Icons.chevron_right), onTap: () => setState(() => _advancedOpen = true)),
          const Divider(height: 1),
          ListTile(leading: const Icon(Icons.history), title: const Text('历史版本与回收站'),
            subtitle: Text(_archiveSession?.canHistoryRead == true ? '已获得独立历史读取权限' : '需要电脑端独立授权'),
            trailing: const Icon(Icons.chevron_right), onTap: _archiveSession?.canHistoryRead == true ? _openHistory : null),
        ])),
        const SizedBox(height: 16),
        _sectionLabel('偏好与设置'),
        if (_updateService.enabled) ...[
          _updateSettingsCard(),
          const SizedBox(height: 10),
        ],
        Card(child: ListTile(leading: const Icon(Icons.contrast), title: const Text('外观'),
          trailing: DropdownButton<ThemeMode>(
            value: widget.themeMode, onChanged: widget.onThemeChanged == null ? null : (value) { if (value != null) widget.onThemeChanged!(value); },
            items: const [
              DropdownMenuItem(value: ThemeMode.system, child: Text('跟随系统')),
              DropdownMenuItem(value: ThemeMode.light, child: Text('浅色')),
              DropdownMenuItem(value: ThemeMode.dark, child: Text('深色')),
            ],
          ))),
        const SizedBox(height: 10),
        Card(child: ListTile(
          key: const ValueKey('open-diagnostic'),
          leading: const Icon(Icons.monitor_heart_outlined),
          title: const Text('连接诊断'),
          subtitle: const Text('检查连接、授权和传输状态；可安全复制'),
          trailing: const Icon(Icons.chevron_right),
          onTap: _showDiagnostic,
        )),
        const SizedBox(height: 10),
        Card(child: ListTile(
          leading: const Icon(Icons.settings_outlined),
          title: const Text('高级连接设置'),
          subtitle: const Text('可选：存档服务、独立设备凭据与私有中继'),
          trailing: Icon(_advancedOpen ? Icons.expand_less : Icons.expand_more),
          onTap: () => setState(() => _advancedOpen = !_advancedOpen),
        )),
        if (_advancedOpen) ...[
          const SizedBox(height: 10),
          ..._buildAdvancedSettings(),
        ],
      ],
    );
  }

  List<Widget> _buildAdvancedSettings() {
    return [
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
                OutlinedButton.icon(
                  key: const ValueKey('scan-archive-configuration'),
                  onPressed: _archiveLoaded && !_savingArchiveSettings ? _scanArchiveConfiguration : null,
                  icon: const Icon(Icons.qr_code_scanner),
                  label: const Text('扫描存档独立凭据二维码'),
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
                    labelText: '独立设备访问凭据',
                    helperText: '请在电脑端签发独立读取凭据，不可使用管理员凭据',
                    helperMaxLines: 3,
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
                  ExpansionTile(title: const Text('设备公钥（白名单）'), children: [SelectableText(_localNodeId!)]),
              ],
            ),
          ),
        ),
        const SizedBox(height: 12),
        Card(
          child: ListTile(
            leading: Icon(
              _rustVersion != null ? Icons.verified : Icons.warning_amber,
              color: _rustVersion != null ? Theme.of(context).colorScheme.primary : Theme.of(context).colorScheme.error,
            ),
            title: const Text('设备安全组件'),
            subtitle: Text(_rustVersion ?? '设备安全组件未就绪'),
          ),
        ),
    ];
  }
}
