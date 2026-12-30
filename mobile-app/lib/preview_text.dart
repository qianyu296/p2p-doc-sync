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
