# Multi-root sharing review (#32 P2)

Decision: **keep the existing single-root mode and wire v3 behavior now**. There
is no multi-root setting, migration, automatic upload grant or changed sharing
scope in this release. The following is a migration design, not an implemented
feature.

* **Virtual namespace.** Allocate a random, immutable, locally persisted root
  ID at explicit owner enrollment (never derive from a path/name; never expose
  physical paths to peers). A virtual path is `<root-id>/<relative-path>`, and
  a separately stored user-editable label is presentation only. Validate and
  canonicalize each selected directory independently using a separate
  `SharedSandbox`; reject reparse points, overlap/nesting, aliases and any
  application-private directory overlap. A virtual traversal must choose one
  root ID first, then validate each relative component in that sandbox. Never
  concatenate untrusted input to a physical directory or accept a drive/UNC
  path from a peer. Removal revokes that root immediately without deleting local
  files or silently deleting archived records.
* **Archive and journal boundaries.** Existing `JournalScope` is the canonical
  physical root plus archive URL, with relative file paths as journal keys.
  Do not merge or reinterpret a legacy journal in place. Introduce a versioned
  scope keyed by stable root ID, archive identity/origin and immutable namespace
  binding; journal files remain in DPAPI application-private state. Each root
  has its own durable scan/upload/retry/conflict admission and watcher.
  Archive object paths must retain root ID so same-name files in different
  roots cannot overwrite one another. Preserve pre-existing archive/history
  paths and the old journal as read-only legacy namespace until the owner
  explicitly confirms a reviewed migration, including a collision report,
  copy/verify/rollback plan and no destructive automatic deletion. Changing
  physical root requires explicit re-binding and re-verification, never a silent
  journal inheritance.
* **Compatibility and enrollment.** Keep single-root v3 clients working
  unchanged for current paired devices. A versioned negotiated namespace
  capability, or separate new protocol version, is needed before multiple
  roots can be presented to peers; do not merely prefix paths on an existing
  v3 session. Existing peers remain read-only to their originally authorized
  root. Add explicit per-root allowlists and deny unknown/removed roots; never
  grant all new roots automatically. Upload is independent, per-device and
  default-denied; any future mobile upload must use an isolated
  `MobileUploads/<device-id>/` write boundary with its own verified staging,
  quota, revocation and no-clobber behavior, after #34's authorization backend.
  The present desktop permission preview is disabled and cannot alter grants.
* **Before enabling:** test root-ID persistence/renaming/rebinding, identical
  relative paths in different roots, overlap/reparse/symlink rejection,
  revoked root in an active transfer, legacy-client behavior, namespace
  collision/history preservation, failure/crash recovery, journal migration,
  independent credential scope, and no unauthorized write or private-state
  exposure. Require real Windows filesystem and Android version negotiation
  validation before making multi-root available.

## Tray / relay

The tray shows only a local configuration state and aggregate journal counts
(no path, address, token, raw error or filenames). Root opening reuses the
same validated Explorer boundary as the Files page. “立即重启客户端” is offered
only for a durably changed relay configuration in this session; it is
explicitly confirmed, not automatic. The journal worker and local mutation
commands hold the shared lifecycle gate; relaunch requires the exclusive
gate, the updater gate, and no active authorized P2P download. It waits for
nothing and instead refuses when busy so the user may retry. Existing durable
configuration and pending queue records are preserved. Tauri's official
desktop relaunch is used (the existing silent-launch argument, if any, may
return the app to the tray). No upgrade/install behavior is changed.
