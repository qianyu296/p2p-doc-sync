# Optional actual-server Flutter upload UI lab

Base: 4ccffa6a905eb12f215f8737060159df7014849d (PR36). Uses existing production ArchiveUploadPage, UploadQueueJournal, ArchiveUploadService, ArchiveApiClient, permission predicate and real AndroidInboundDocuments Dart channel adapter; only the inbound native MethodChannel is mocked. Synthetic generated private staging records, independent read/upload/reader/admin fixture credentials, temp directories and one actual archive-server binary. No actual Android provider, device, signed APK, production server, external DNS/HTTP, or credentials from user data.

Run from mobile-app after normal dependency installation:

    python3 tool/archive_upload_ui_real_lab.py /absolute/path/archive-server /absolute/path/flutter/bin/flutter

Harness starts real ELF on explicit 127.0.0.1 ephemeral port using fresh temp storage/state and synthetic master token, issues real independent tokens through admin API. Two loopback HTTP relays forward requests to that same actual server (second origin is a separately authorized fixture for binding test). They are fault injectors only: forward normal requests unchanged, drop the connection or hold a second-chunk request before forwarding, never fake a server upload ACK. Relay event trace contains only HTTP method or numeric chunk offset, no paths, credentials, bodies or URL. Launcher checks stdout/stderr and server logs for the synthetic credentials, shuts down processes, deletes temporary fixtures, and fails on assertion/time limit.

Acceptance exercised by real widget taps:
- Actual independent read-only and admin sessions disable confirmation; shared-file batch opening/cancelled dialog performs no native claim or remote mutation. Exact target, two Chinese filenames and total displayed; user explicitly confirms.
- Two real files published to Chinese paths, checked byte-for-byte and per-file durable completion. Guarded 409 conflict cannot replace original content.
- 6 MiB synthetic file: first actual 4 MiB server receipt produces visible acknowledged-byte UI text; second chunk connection dropped, UI reports network failure, actual server private part is 4 MiB, no public partial.
- Reopened page with different valid device token or different valid loopback origin cannot rebind existing journal; after confirmation there is not even a new network request. Same original valid target resumes, actual forwarded second chunk uses offset 4194304, never offset 0; final server bytes verified by SHA-256.
- Another 6 MiB file: real 4 MiB acknowledged progress, second chunk held, user clicks actual cancel, DELETE forwarded to actual server, UI stops, no canceled public file or orphan server partial.

This is real Flutter UI-to-actual Linux server acceptance with a mocked Android provider bridge and deterministic loopback network faults, not physical Android provider/OS permission, HTTPS, process-kill, or real-device end-to-end acceptance. The same service's separate archive_upload_real_lab.py covers actual worker/server restart and revocation. No production edits.
