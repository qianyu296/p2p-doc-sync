import 'transfer_failure.dart';

/// Terminal, typed cancellation. A requested cancellation is not a completed
/// one until the actual worker has stopped and cleanup has returned.
class TransferCancelled implements Exception {
  final bool cleanupFailed;
  const TransferCancelled({this.cleanupFailed = false});
  @override
  String toString() => cleanupFailed ? '取消后无法确认临时数据已清理' : '传输已取消';
}

/// Main-isolate job state. No worker, future, or stream is killed/abandoned.
/// A native worker owns its atomic publication race; HTTP owns a synchronous
/// Dart publication gate immediately before the private rename.
class DownloadJob {
  final void Function()? onChanged;
  bool _requested = false,
      _available = true,
      _finished = false,
      _published = false;
  bool Function()? _nativeCancel, _isCurrent;
  void Function()? _abort;
  DownloadJob({this.onChanged});

  bool get cancelRequested => _requested;
  bool get published => _published;
  bool get canCancel => !_finished && !_requested && _available;
  void _changed() {
    try {
      onChanged?.call();
    } catch (_) {}
  }

  bool requestCancel() {
    if (!canCancel) return false;
    final native = _nativeCancel;
    if (native != null && !native()) {
      // Too late / native worker no longer registered. Do not pretend that
      // cancellation was accepted, and wait for the authoritative result.
      _available = false;
      _changed();
      return false;
    }
    _requested = true;
    _available = false;
    try {
      _abort?.call();
    } catch (_) {
      /* Worker still checks cancellation. */
    }
    _changed();
    return true;
  }

  void checkpoint() {
    if (_requested) throw const TransferCancelled();
    if (_isCurrent?.call() == false)
      throw const TransferFailure(TransferFailureKind.authorization);
  }

  void startAttempt({required bool cancellable, bool Function()? isCurrent}) {
    _isCurrent = isCurrent;
    checkpoint();
    _nativeCancel = null;
    _abort = null;
    _available = cancellable;
    _changed();
  }

  void bindNative(bool Function() cancel) {
    checkpoint();
    _nativeCancel = cancel;
  }

  void unbindNative() {
    _nativeCancel = null;
    // Native result is being consumed; allow cancellation again only on a
    // subsequent attempt, never after native publication might have won.
    _available = false;
    _changed();
  }

  void bindAbort(void Function() abort) {
    checkpoint();
    _abort = abort;
  }

  void unbindAbort() {
    _abort = null;
  }

  /// HTTP calls this without any await before initiating its atomic rename.
  void beginPublication() {
    checkpoint();
    _available = false;
    _changed();
  }

  /// Authoritative verified publication wins a late cancel. In particular
  /// native returns success after a rejected (too-late) cancel request.
  void markPublished() {
    _published = true;
    _requested = false;
    _available = false;
    _changed();
  }

  void finish() {
    _finished = true;
    _isCurrent = null;
    _available = false;
    _nativeCancel = null;
    _abort = null;
    _changed();
  }
}
