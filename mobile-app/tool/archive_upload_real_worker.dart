// Local Linux archive integration worker. Credentials are synthetic and read
// only from the inherited environment; no token, URL or path in stdout.
import 'dart:convert';
import 'dart:io';
import 'package:p2p_doc_sync_mobile/archive_upload_service.dart';

Future<void> main(List<String> args) async {
  final mode = args[0];
  final file = File(args[1]);
  try {
    final service = ArchiveUploadService(
      baseUrl: Platform.environment['TEST_ARCHIVE_URL']!,
      authToken: Platform.environment['TEST_ARCHIVE_DEVICE_TOKEN']!,
    );
    final binding = File('${file.path}.fingerprint');
    final job = await service.prepareUpload(
      stagedFile: file,
      uploadRoot: file.parent,
      relativePath: args[2],
      expectedResumeFingerprint:
          mode == 'resume' ? binding.readAsStringSync() : null,
    );
    if (mode == 'interrupt') {
      binding.writeAsStringSync(job.resumeFingerprint, flush: true);
    }
    if (mode == 'prepare') {
      print('prepared');
      return;
    }
    final receipt = await service.upload(
      job,
      onProgress: (progress) {
        if (progress.phase == ArchiveUploadPhase.uploading) {
          if (mode == 'interrupt' &&
              progress.acknowledgedBytes == archiveUploadChunkBytes) {
            // Abrupt process exit (no Dart finally/cleanup) immediately after
            // server-acknowledged first chunk, before the second is sent.
            exit(75);
          }
        }
      },
    );
    print(
      jsonEncode({
        'size': receipt.sizeBytes,
        'digest': receipt.sha256,
        'resumed': receipt.resumedBytes,
        'confirmedByStart': receipt.confirmedByStart,
        'quotaPresent': receipt.quota != null,
      }),
    );
  } on ArchiveUploadFailure catch (error) {
    print(
      jsonEncode({
        'failure': error.kind.name,
        'status': error.httpStatus,
        'mayHaveCommitted': error.mayHaveCommitted,
      }),
    );
    exitCode = 20;
  } catch (_) {
    // Unhandled details could contain a path/secret. Keep test logs safe.
    print('unexpected worker failure');
    exitCode = 21;
  }
}
