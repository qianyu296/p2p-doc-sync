import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

const int maxPreviewTextBytes = 2 * 1024 * 1024;

class PreviewTextTooLarge implements Exception {
  const PreviewTextTooLarge();
}

/// Bound both the pre-check and actual read in case a file grows meanwhile.
/// Text/Markdown previews explicitly reject invalid UTF-8, rather than spin.
Future<String> readBoundedPreviewText(
  File file, {
  int maxBytes = maxPreviewTextBytes,
}) async {
  if (maxBytes <= 0) throw ArgumentError.value(maxBytes);
  if (await file.length() > maxBytes) throw const PreviewTextTooLarge();
  final bytes = BytesBuilder(copy: false);
  await for (final chunk in file.openRead(0, maxBytes + 1)) {
    bytes.add(chunk);
    if (bytes.length > maxBytes) throw const PreviewTextTooLarge();
  }
  return utf8.decode(bytes.takeBytes());
}

/// Each pure-text page retains at most this many bytes (+3 for a complete UTF-8
/// code point). Navigation replaces the current page rather than accumulating
/// arbitrarily large text or decoding a whole log into memory.
const int maxPreviewSegmentBytes = 128 * 1024;

class PreviewTextChanged implements Exception {
  const PreviewTextChanged();
}

class PreviewTextSegment {
  final String text;
  final int startByte, endByte, totalBytes;
  const PreviewTextSegment(
    this.text,
    this.startByte,
    this.endByte,
    this.totalBytes,
  );
  bool get hasNext => endByte < totalBytes;
}

/// Read a bounded, strict UTF-8 page from a previously published local file.
/// The returned endByte is a complete code-point boundary and must be used
/// as the next page's offset. A page is decoded strictly, but a valid prefix
/// never claims that subsequent pages also contain valid UTF-8.
Future<PreviewTextSegment> readPreviewTextSegment(
  File file, {
  required int offset,
  required int expectedSize,
  DateTime? expectedModified,
  int maxBytes = maxPreviewSegmentBytes,
}) async {
  if (maxBytes <= 0 ||
      maxBytes > maxPreviewTextBytes ||
      offset < 0 ||
      expectedSize < 0 ||
      offset > expectedSize) {
    throw ArgumentError('invalid text preview bounds');
  }
  final before = await file.stat();
  if (before.type != FileSystemEntityType.file ||
      before.size != expectedSize ||
      expectedModified != null && before.modified != expectedModified) {
    throw const PreviewTextChanged();
  }
  final expected = expectedSize - offset;
  final requested = expected < maxBytes + 3 ? expected : maxBytes + 3;
  final bytes = BytesBuilder(copy: false);
  if (requested > 0) {
    await for (final chunk in file.openRead(offset, offset + requested)) {
      bytes.add(chunk);
      if (bytes.length > requested) throw const PreviewTextChanged();
    }
  }
  final after = await file.stat();
  if (bytes.length != requested ||
      after.type != FileSystemEntityType.file ||
      after.size != before.size ||
      after.modified != before.modified) {
    throw const PreviewTextChanged();
  }
  final data = bytes.takeBytes();
  var end = data.length < maxBytes ? data.length : maxBytes;
  // A character may straddle the nominal page boundary. Read up to three
  // additional continuation bytes, never an unbounded line or code point.
  while (end < data.length && (data[end] & 0xc0) == 0x80) {
    end++;
  }
  final page = Uint8List.sublistView(data, 0, end);
  var text = utf8.decode(page, allowMalformed: false);
  // Dart's UTF-8 decoder strips leading BOM; only the actual file's initial
  // BOM is a signature. An interior U+FEFF at the start of a later page is
  // real text and must not disappear.
  if (offset > 0 &&
      page.length >= 3 &&
      page[0] == 0xef &&
      page[1] == 0xbb &&
      page[2] == 0xbf) {
    text = '\uFEFF' + text;
  }
  return PreviewTextSegment(text, offset, offset + end, expectedSize);
}
