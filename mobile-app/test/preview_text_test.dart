import 'dart:io';
import 'dart:convert';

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
  test(
    'strict UTF-8 segments preserve multibyte boundaries and interior BOM',
    () async {
      final dir = await Directory.systemTemp.createTemp('preview-segment');
      addTearDown(() => dir.delete(recursive: true));
      final file = File('${dir.path}/unicode.txt');
      final input = 'A中🙂B﻿C中文🙂末尾';
      await file.writeAsBytes(utf8.encode(input));
      final stat = await file.stat();
      var offset = 0;
      final actual = StringBuffer();
      while (offset < stat.size) {
        final page = await readPreviewTextSegment(
          file,
          offset: offset,
          expectedSize: stat.size,
          expectedModified: stat.modified,
          maxBytes: 2,
        );
        expect(page.startByte, offset);
        expect(page.endByte - page.startByte, inInclusiveRange(1, 5));
        actual.write(page.text);
        offset = page.endByte;
      }
      expect(actual.toString(), input);
      expect(offset, stat.size);
      // A leading BOM only at offset 0 is a signature, not content.
      await file.writeAsBytes(utf8.encode('﻿abc'));
      final bom = await readPreviewTextSegment(
        file,
        offset: 0,
        expectedSize: 6,
        maxBytes: 3,
      );
      expect(bom.text, isEmpty);
      expect(bom.endByte, 3);
    },
  );

  test(
    'large logs page without accumulating; late invalid UTF-8 and changed bytes fail',
    () async {
      final dir = await Directory.systemTemp.createTemp('preview-large');
      addTearDown(() => dir.delete(recursive: true));
      final file = File('${dir.path}/large.log');
      await file.writeAsBytes(List.filled(maxPreviewTextBytes + 8192, 65));
      final stat = await file.stat();
      final first = await readPreviewTextSegment(
        file,
        offset: 0,
        expectedSize: stat.size,
        expectedModified: stat.modified,
      );
      expect(first.text.length, maxPreviewSegmentBytes);
      expect(first.hasNext, isTrue);
      final next = await readPreviewTextSegment(
        file,
        offset: first.endByte,
        expectedSize: stat.size,
        expectedModified: stat.modified,
      );
      expect(next.startByte, maxPreviewSegmentBytes);
      expect(next.text.length, maxPreviewSegmentBytes);
      await file.setLastModified(stat.modified.add(const Duration(seconds: 2)));
      await expectLater(
        readPreviewTextSegment(
          file,
          offset: next.endByte,
          expectedSize: stat.size,
          expectedModified: stat.modified,
        ),
        throwsA(isA<PreviewTextChanged>()),
      );
      await file.writeAsBytes([65, 66, 67, 68, 0xff, 69]);
      final valid = await readPreviewTextSegment(
        file,
        offset: 0,
        expectedSize: 6,
        maxBytes: 4,
      );
      expect(valid.text, 'ABCD');
      expect(valid.hasNext, isTrue);
      await expectLater(
        readPreviewTextSegment(
          file,
          offset: valid.endByte,
          expectedSize: 6,
          maxBytes: 4,
        ),
        throwsFormatException,
      );
      await expectLater(
        readPreviewTextSegment(file, offset: 0, expectedSize: 7),
        throwsA(isA<PreviewTextChanged>()),
      );
    },
  );
}
