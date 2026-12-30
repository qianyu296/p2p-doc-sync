import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/preview_text.dart';

void main() {
  test('valid UTF-8 and size boundary', () async {
    final dir = await Directory.systemTemp.createTemp('preview-test');
    addTearDown(() => dir.delete(recursive: true));
    final f = File('${dir.path}/valid');
    await f.writeAsString('中');
    expect(await readBoundedPreviewText(f, maxBytes: 3), '中');
    await expectLater(
      readBoundedPreviewText(f, maxBytes: 2),
      throwsA(isA<PreviewTextTooLarge>()),
    );
  });
  test('invalid text and oversized binary fail explicitly', () async {
    final dir = await Directory.systemTemp.createTemp('preview-test');
    addTearDown(() => dir.delete(recursive: true));
    final f = File('${dir.path}/bad');
    await f.writeAsBytes([0xFF, 0xFE]);
    await expectLater(readBoundedPreviewText(f), throwsFormatException);
    await f.writeAsBytes(List.filled(1025, 65));
    await expectLater(
      readBoundedPreviewText(f, maxBytes: 1024),
      throwsA(isA<PreviewTextTooLarge>()),
    );
  });
}
