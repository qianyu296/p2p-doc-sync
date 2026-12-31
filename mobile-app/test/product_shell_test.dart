import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:p2p_doc_sync_mobile/main.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUp(() {
    SharedPreferences.setMockInitialValues({});
    FlutterSecureStorage.setMockInitialValues({});
  });

  testWidgets('files-first navigation, setup isolation, theme and narrow layout', (tester) async {
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    await tester.pumpWidget(const P2pDocSyncApp());
    await tester.pumpAndSettle();
    expect(find.text('电脑文件'), findsOneWidget);
    expect(find.text('尚未配对电脑'), findsOneWidget);
    expect(find.text('扫码配对电脑'), findsOneWidget);
    // No native core in this isolated Linux widget test: pressing the real
    // first-run action must fail clearly rather than invent a device grant.
    await tester.tap(find.text('扫码配对电脑'));
    await tester.pump(const Duration(milliseconds: 300));
    expect(find.text('受保护设备身份不可用，不能进行配对'), findsOneWidget);
    await tester.pump(const Duration(seconds: 5));
    await tester.pumpAndSettle();
    expect(find.text('服务器地址'), findsNothing);
    await tester.tap(find.text('服务器存档'));
    await tester.pumpAndSettle();
    expect(find.text('尚未连接存档服务'), findsOneWidget);
    await tester.tap(find.text('传输').last);
    await tester.pumpAndSettle();
    expect(find.text('没有正在传输的文件'), findsOneWidget);
    expect(find.text('暂无已完成记录'), findsOneWidget);
    await tester.tap(find.text('我的').last);
    await tester.pumpAndSettle();
    expect(find.text('扫码配对'), findsOneWidget);
    expect(find.text('需要电脑端独立授权'), findsOneWidget);
    expect(find.text('服务器地址'), findsNothing);
    await tester.scrollUntilVisible(find.text('高级连接设置'), 200,
      scrollable: find.descendant(of: find.byKey(const ValueKey("my-settings")), matching: find.byType(Scrollable)).first);
    await tester.tap(find.text('高级连接设置'));
    await tester.pumpAndSettle();
    await tester.scrollUntilVisible(find.text('服务器地址'), 200,
      scrollable: find.descendant(of: find.byKey(const ValueKey("my-settings")), matching: find.byType(Scrollable)).first);
    expect(find.text('服务器地址'), findsOneWidget);
    expect(find.text('独立设备访问凭据'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('actual My diagnostic supports safe copy and failure fallback', (tester) async {
    SharedPreferences.setMockInitialValues({'private_relay_url':'https://secret-relay.invalid'});
    tester.view.physicalSize = const Size(390, 844);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    final messenger = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    String? copied;
    var failCopy = false;
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        if (failCopy) throw PlatformException(code: 'clipboard-denied');
        copied = (call.arguments as Map)['text'] as String;
      }
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(SystemChannels.platform, null));
    await tester.pumpWidget(const P2pDocSyncApp());
    await tester.pumpAndSettle();
    await tester.tap(find.text('我的').last);
    await tester.pumpAndSettle();
    await tester.scrollUntilVisible(find.byKey(const ValueKey('open-diagnostic')), 160,
      scrollable: find.descendant(of: find.byKey(const ValueKey('my-settings')), matching: find.byType(Scrollable)).first);
    await tester.tap(find.byKey(const ValueKey('open-diagnostic')));
    await tester.pumpAndSettle();
    final snapshot = tester.widget<SelectableText>(find.byKey(const ValueKey('diagnostic-text'))).data!;
    expect(snapshot, contains('尚未配对'));
    expect(snapshot, contains('存档授权：未配置'));
    expect(snapshot, contains('尚未生效'));
    expect(snapshot, isNot(contains('secret-relay.invalid')));
    expect(copied, isNull);
    await tester.tap(find.text('复制脱敏诊断'));
    await tester.pumpAndSettle();
    expect(copied, snapshot);
    expect(find.text('已复制脱敏诊断。'), findsOneWidget);
    failCopy = true;
    await tester.tap(find.text('复制脱敏诊断'));
    await tester.pumpAndSettle();
    expect(find.text('自动复制不可用，请长按诊断文字手动复制。'), findsOneWidget);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
  });

  for (final brightness in [Brightness.light, Brightness.dark]) {
    for (final scale in [1.5, 2.0]) {
      testWidgets('real shell narrow 320dp / large text ${scale}x / $brightness', (tester) async {
        tester.view.physicalSize = const Size(320, 700);
        tester.view.devicePixelRatio = 1;
        tester.platformDispatcher.textScaleFactorTestValue = scale;
        tester.platformDispatcher.platformBrightnessTestValue = brightness;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
        addTearDown(tester.platformDispatcher.clearPlatformBrightnessTestValue);
        await tester.pumpWidget(const P2pDocSyncApp());
        await tester.pumpAndSettle();
        expect(find.text('扫码配对电脑'), findsOneWidget);
        await tester.tap(find.text('服务器存档'));
        await tester.pumpAndSettle();
        expect(find.text('尚未连接存档服务'), findsOneWidget);
        await tester.tap(find.text('传输').last);
        await tester.pumpAndSettle();
        expect(find.text('没有正在传输的文件'), findsOneWidget);
        await tester.tap(find.text('我的').last);
        await tester.pumpAndSettle();
        final scrollable = find.descendant(of:find.byKey(const ValueKey('my-settings')),
          matching:find.byType(Scrollable)).first;
        await tester.scrollUntilVisible(find.text('高级连接设置'),200,scrollable:scrollable);
        await Scrollable.ensureVisible(tester.element(find.text('高级连接设置')), alignment: 0.4);
        await tester.pumpAndSettle();
        await tester.tap(find.text('高级连接设置'));
        await tester.pumpAndSettle();
        await tester.scrollUntilVisible(find.text('服务器地址'),200,scrollable:scrollable);
        expect(find.text('服务器地址'),findsOneWidget);
        expect(tester.takeException(),isNull);
      });
    }
  }

  test('diagnostic state distinguishes configured from verified and invalidates quota', () {
    String snapshot({required bool verified, required bool failed}) => formatMobileDiagnostic(
      loaded:true, coreReady:true, paired:true, pcRead:true, pcLoading:false, pcFailed:false,
      archiveConfigured:true, archiveVerified:verified, archiveLoading:false, archiveFailed:failed,
      historyRead:true, historyRestore:true, quotaKnown:true, quotaFull:true, quotaWarning:true,
      relayConfigured:true, relayRestartNeeded:false, activeTransfers:2, completedTransfers:3, transferFailed:false);
    final ready = snapshot(verified:true, failed:false);
    expect(ready, contains('最近验证通过（独立授权）'));
    expect(ready, contains('存档空间：已满'));
    expect(ready, contains('已配置，未证明中继连通'));
    final failed = snapshot(verified:false, failed:true);
    expect(failed, contains('存档授权：最近验证失败'));
    expect(failed, contains('存档空间：未验证'));
    expect(failed, contains('历史恢复：未确认'));
  });

  testWidgets('failed transfer notice offers explicit recovery and dismiss', (tester) async {
    var retried = 0, dismissed = 0;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: TransferRecoveryNotice(
      title: '文档.pdf', message: '网络连接中断或超时',
      onDismiss: () { dismissed++; },
      onRetry: () { retried++; },
    ))));
    expect(find.text('未完成：文档.pdf'), findsOneWidget);
    expect(find.text('网络连接中断或超时'), findsOneWidget);
    expect(retried, 0);
    await tester.tap(find.text('重新查找文件并重试'));
    expect(retried, 1);
    await tester.tap(find.byTooltip('关闭提示'));
    expect(dismissed, 1);
  });

  test('shared appearance uses cobalt and graphite in light and dark', () {
    final light = docSyncTheme(Brightness.light);
    final dark = docSyncTheme(Brightness.dark);
    expect(light.colorScheme.primary, const Color(0xFF315CC9));
    expect(dark.colorScheme.primary, const Color(0xFF9CB8FF));
    expect(light.scaffoldBackgroundColor, const Color(0xFFF6F7F9));
    expect(dark.scaffoldBackgroundColor, const Color(0xFF181B23));
  });
}
