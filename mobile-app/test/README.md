# Mobile download regression tests

From the mobile-app directory, run `flutter test test/download_service_test.dart`. These tests use disposable local files, mock P2P transfer callbacks, and a loopback HTTP server. They check route order, device identity, cleanup after failed attempts, and streamed response integrity without producing an APK. Real Android/P2P integration is a separate test.
