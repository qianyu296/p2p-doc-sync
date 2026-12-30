// Tests the real QR route and mobile_scanner controller while replacing only
// its native camera platform. Device CameraX/MLKit still requires APK testing.
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mobile_scanner/mobile_scanner.dart';
import 'package:p2p_doc_sync_mobile/qr_scan_page.dart';

class _FakeCamera extends MobileScannerPlatform {
  final events = StreamController<BarcodeCapture?>.broadcast();
  final starts = <StartOptions>[];
  int stops = 0;
  int disposals = 0;
  MobileScannerException? failure;
  Completer<void>? startGate;

  @override
  Stream<BarcodeCapture?> get barcodesStream => events.stream;
  @override
  Stream<TorchState> get torchStateStream => const Stream.empty();
  @override
  Stream<double> get zoomScaleStateStream => const Stream.empty();

  @override
  Future<MobileScannerViewAttributes> start(StartOptions startOptions) async {
    starts.add(startOptions);
    await startGate?.future;
    if (failure case final MobileScannerException error) throw error;
    return MobileScannerViewAttributes(
      cameraDirection: startOptions.cameraDirection,
      currentTorchMode: TorchState.off,
      size: const Size(640, 480),
      numberOfCameras: 2,
      initialDeviceOrientation: DeviceOrientation.portraitUp,
    );
  }

  @override
  Future<void> stop() async {
    stops++;
  }

  @override
  Future<void> dispose() async {
    disposals++;
  }

  @override
  Widget buildCameraView() =>
      const ColoredBox(key: ValueKey('fake-camera'), color: Colors.blue);

  void detect(String raw) => events.add(
    BarcodeCapture(
      barcodes: [Barcode(rawValue: raw, format: BarcodeFormat.qrCode)],
    ),
  );
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late MobileScannerPlatform previous;
  late _FakeCamera camera;
  String? pairingResult;

  setUp(() {
    previous = MobileScannerPlatform.instance;
    MobileScannerController.resetPlatformSessionOwner();
    camera = _FakeCamera();
    MobileScannerPlatform.instance = camera;
    pairingResult = null;
  });

  tearDown(() async {
    MobileScannerPlatform.instance = previous;
    MobileScannerController.resetPlatformSessionOwner();
    await camera.events.close();
  });

  Future<void> openScanner(WidgetTester tester, {bool wait = true}) async {
    await tester.pumpWidget(
      MaterialApp(
        home: Builder(
          builder:
              (context) => Scaffold(
                body: Center(
                  child: FilledButton(
                    child: const Text('打开实际扫码页'),
                    onPressed: () async {
                      pairingResult = await Navigator.push<String>(
                        context,
                        MaterialPageRoute(builder: (_) => const QrScanPage()),
                      );
                    },
                  ),
                ),
              ),
        ),
      ),
    );
    await tester.tap(find.text('打开实际扫码页'));
    await tester.pump();
    if (wait) {
      await tester.pumpAndSettle();
    } else {
      await tester.pump(const Duration(milliseconds: 300));
    }
  }

  Future<void> cleanup(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump();
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
  }

  testWidgets(
    'permission rejection in caller is actionable; retry requests camera again',
    (tester) async {
      camera.failure = const MobileScannerException(
        errorCode: MobileScannerErrorCode.permissionDenied,
        errorDetails: MobileScannerErrorDetails(
          message: 'internal camera message',
        ),
      );
      await openScanner(tester);
      expect(find.text('没有相机权限'), findsOneWidget);
      expect(find.textContaining('应用权限'), findsOneWidget);
      expect(find.text('internal camera message'), findsNothing);
      expect(camera.starts, hasLength(1));

      camera.failure = null;
      await tester.tap(find.byKey(const ValueKey('scanner-retry')));
      await tester.pumpAndSettle();
      expect(camera.starts, hasLength(2));
      expect(camera.starts.last.formats, [BarcodeFormat.qrCode]);
      expect(find.byKey(const ValueKey('fake-camera')), findsOneWidget);
      await cleanup(tester);
      expect(camera.stops, 1);
    },
  );

  testWidgets(
    'native initialization failure can select front camera and scan once',
    (tester) async {
      camera.failure = const MobileScannerException(
        errorCode: MobileScannerErrorCode.genericError,
        errorDetails: MobileScannerErrorDetails(
          message: 'sensitive platform log',
        ),
      );
      await openScanner(tester);
      expect(find.text('无法启动相机'), findsOneWidget);
      expect(find.text('An unexpected error occurred.'), findsNothing);
      expect(find.text('sensitive platform log'), findsNothing);

      camera.failure = null;
      await tester.tap(find.byKey(const ValueKey('scanner-switch-camera')));
      await tester.pumpAndSettle();
      expect(camera.starts, hasLength(2));
      expect(camera.starts.first.cameraDirection, CameraFacing.back);
      expect(camera.starts.last.cameraDirection, CameraFacing.front);
      expect(find.byKey(const ValueKey('fake-camera')), findsOneWidget);

      camera.detect('pair-json-1');
      camera.detect('duplicate');
      await tester.pumpAndSettle();
      expect(pairingResult, 'pair-json-1');
      expect(find.text('打开实际扫码页'), findsOneWidget);
      await cleanup(tester);
    },
  );

  testWidgets(
    'permission lifecycle transitions serialize start; background suspends and resumes',
    (tester) async {
      final gate = Completer<void>();
      camera.startGate = gate;
      await openScanner(tester, wait: false);
      expect(camera.starts, hasLength(1));

      // The OS permission dialog can make the app inactive, then resumed, while
      // the original camera start is still in flight.
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await tester.pump();
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pump();
      expect(camera.starts, hasLength(1));
      expect(camera.stops, 0);
      gate.complete();
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey('fake-camera')), findsOneWidget);
      expect(camera.starts, hasLength(1));

      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await tester.pumpAndSettle();
      expect(camera.stops, 1);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();
      expect(camera.starts, hasLength(2));
      expect(find.byKey(const ValueKey('fake-camera')), findsOneWidget);
      await cleanup(tester);
      expect(camera.stops, 2);
    },
  );

  testWidgets(
    'paste dialog suspends camera and returns raw invite through existing route',
    (tester) async {
      await openScanner(tester);
      await tester.tap(find.byTooltip('粘贴配对信息'));
      await tester.pumpAndSettle();
      expect(camera.stops, 1);
      camera.detect('unexpected-code-while-dialog-open');
      await tester.pump();
      expect(pairingResult, isNull);

      await tester.enterText(find.byType(TextField), '  pair-json-paste  ');
      await tester.tap(find.text('确定'));
      await tester.pumpAndSettle();
      expect(pairingResult, 'pair-json-paste');
      await cleanup(tester);
    },
  );

  testWidgets(
    'native startup timeout remains usable without a duplicate camera request',
    (tester) async {
      final gate = Completer<void>();
      camera.startGate = gate;
      await openScanner(tester, wait: false);
      await tester.pump(const Duration(seconds: 21));
      expect(find.text('相机启动时间过长'), findsOneWidget);
      final retry = tester.widget<FilledButton>(
        find.byKey(const ValueKey('scanner-retry')),
      );
      expect(retry.onPressed, isNull);
      expect(camera.starts, hasLength(1));
      await tester.tap(find.byKey(const ValueKey('scanner-paste-fallback')));
      await tester.pumpAndSettle();
      expect(find.text('手动粘贴配对 JSON'), findsOneWidget);
      await tester.enterText(find.byType(TextField), 'pair-json-timeout');
      await tester.tap(find.text('确定'));
      await tester.pumpAndSettle();
      expect(pairingResult, 'pair-json-timeout');

      // Even if a late-native start finishes after the route was popped, it
      // must be released and must not pop another route or reopen the camera.
      gate.complete();
      await tester.pumpAndSettle();
      expect(camera.starts, hasLength(1));
      expect(camera.stops, 1);
      await cleanup(tester);
    },
  );
}
