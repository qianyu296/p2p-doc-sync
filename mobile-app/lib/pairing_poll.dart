import 'dart:async';

enum PairClaimOutcome { waiting, granted, error, busy }

/// A single-flight, bounded retry loop; it never stores credentials. A change
/// of request/cancel invalidates delayed work, and manual claim remains usable.
class PairClaimPoller {
  final Duration interval, window;
  final int maxAttempts, maxErrors;
  final DateTime Function() now;
  Timer? _timer;
  int _epoch = 0;
  bool _running = false;
  bool get running => _running;

  PairClaimPoller({
    this.interval = const Duration(seconds: 2),
    this.window = const Duration(minutes: 2),
    this.maxAttempts = 45,
    this.maxErrors = 3,
    DateTime Function()? now,
  }) : now = now ?? DateTime.now;

  void stop() {
    _epoch++;
    _running = false;
    _timer?.cancel();
    _timer = null;
  }

  void start(
    Future<PairClaimOutcome> Function() claim, {
    required void Function() onStopped,
  }) {
    stop();
    _running = true;
    final epoch = _epoch;
    final deadline = now().add(window);
    var attempts = 0, errors = 0;
    void end() {
      if (epoch != _epoch) return;
      stop();
      onStopped();
    }

    Future<void> tick() async {
      if (!_running || epoch != _epoch) return;
      if (!now().isBefore(deadline) ||
          attempts >= maxAttempts ||
          errors >= maxErrors) {
        end();
        return;
      }
      attempts++;
      PairClaimOutcome result;
      try {
        result = await claim();
      } catch (_) {
        result = PairClaimOutcome.error;
      }
      if (!_running || epoch != _epoch) return;
      if (result == PairClaimOutcome.granted) {
        stop();
        return;
      }
      if (result == PairClaimOutcome.error) errors++;
      if (result == PairClaimOutcome.waiting) errors = 0;
      _timer = Timer(interval, () => unawaited(tick()));
    }

    _timer = Timer(interval, () => unawaited(tick()));
  }
}
