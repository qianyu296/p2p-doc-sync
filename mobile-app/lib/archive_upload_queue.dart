import 'dart:convert';
import 'dart:io';

import 'archive_upload_service.dart';
import 'inbound_documents.dart';
import 'models.dart';

bool archiveUploadAllowed(ArchiveSession? session) =>
    session?.mobileAllowed == true && session?.canUpload == true;

/// Only immutable path and opaque resume commitment. No bearer or endpoint.
class UploadQueueEntry {
  final String path;
  final String fingerprint;
  final bool done;
  const UploadQueueEntry(this.path, this.fingerprint, this.done);
  Map<String, Object> toJson() => {
    'path': path,
    'fingerprint': fingerprint,
    'done': done,
  };
}

class UploadQueueJournal {
  final Directory directory;
  UploadQueueJournal(this.directory);
  File _file(String id) {
    if (!RegExp(r'^[a-f0-9]{32}$').hasMatch(id) || id.length != 32) {
      throw const FormatException('Invalid batch');
    }
    return File('${directory.path}/$id.json');
  }

  Future<List<UploadQueueEntry>?> load(InboundBatchSummary batch) async {
    final file = _file(batch.batchId);
    final type = await FileSystemEntity.type(file.path, followLinks: false);
    if (type == FileSystemEntityType.notFound) return null;
    if (type != FileSystemEntityType.file || await file.length() > 128 * 1024) {
      throw const FormatException('Invalid queue');
    }
    final raw = jsonDecode(await file.readAsString());
    if (raw is! Map ||
        raw['v'] != 1 ||
        raw['batch'] != batch.batchId ||
        raw['entries'] is! List ||
        (raw['entries'] as List).length != batch.files.length) {
      throw const FormatException('Invalid queue');
    }
    final paths = <String>{};
    final result = <UploadQueueEntry>[];
    for (final row in raw['entries'] as List) {
      if (row is! Map ||
          row['path'] is! String ||
          !validArchiveUploadPath(row['path']) ||
          !paths.add((row['path'] as String).toLowerCase()) ||
          row['fingerprint'] is! String ||
          (row['fingerprint'] as String).length != 132 ||
          !RegExp(
            r'^v1:[a-f0-9]{64}:[a-f0-9]{64}$',
          ).hasMatch(row['fingerprint']) ||
          row['done'] is! bool) {
        throw const FormatException('Invalid queue');
      }
      result.add(
        UploadQueueEntry(row['path'], row['fingerprint'], row['done']),
      );
    }
    return result;
  }

  Future<void> save(String id, List<UploadQueueEntry> entries) async {
    await directory.create(recursive: true);
    final file = _file(id);
    final temporary = File('${file.path}.tmp');
    await temporary.writeAsString(
      jsonEncode({
        'v': 1,
        'batch': id,
        'entries': entries.map((e) => e.toJson()).toList(),
      }),
      flush: true,
    );
    await temporary.rename(file.path);
  }

  Future<void> remove(String id) async {
    final file = _file(id);
    if (await file.exists()) await file.delete();
  }
}
