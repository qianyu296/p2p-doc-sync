import 'package:flutter/material.dart';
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
    expect(find.text('前往配对'), findsOneWidget);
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

  test('shared appearance uses cobalt and graphite in light and dark', () {
    final light = docSyncTheme(Brightness.light);
    final dark = docSyncTheme(Brightness.dark);
    expect(light.colorScheme.primary, const Color(0xFF315CC9));
    expect(dark.colorScheme.primary, const Color(0xFF9CB8FF));
    expect(light.scaffoldBackgroundColor, const Color(0xFFF6F7F9));
    expect(dark.scaffoldBackgroundColor, const Color(0xFF181B23));
  });
}
