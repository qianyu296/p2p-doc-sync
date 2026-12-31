import 'download_service.dart';
import 'models.dart';
import 'rust_bridge.dart';

/// The UI passes only exact scoped candidates. Production implementation
/// uses the unchanged, verified Rust FFI path and native cancellation ABI.
abstract interface class PcAccessTransport {
  bool get available;
  Future<PcListingReceipt> list(DownloadCandidate candidate);
  P2pTransfer get transfer;
  P2pProgressTransfer? get progressTransfer;
  CancellableP2pTransfer? get cancellableTransfer;
}

class RustPcAccessTransport implements PcAccessTransport {
  final bool Function() coreReady;
  RustPcAccessTransport(this.coreReady);
  @override
  bool get available => coreReady();
  @override
  Future<PcListingReceipt> list(DownloadCandidate candidate) =>
      RustBridge.p2pListFiles(
        nodeId: candidate.nodeId!,
        lanAddrs: candidate.lanAddrs,
        relayUrl: candidate.relayUrl,
        useFreshHints: candidate.useFreshHints,
        token: candidate.token,
      );
  @override
  P2pTransfer get transfer => RustBridge.p2pDownloadFile;
  @override
  P2pProgressTransfer get progressTransfer => RustBridge.p2pDownloadFile;
  @override
  CancellableP2pTransfer? get cancellableTransfer =>
      RustBridge.supportsDownloadCancellation()
          ? RustBridge.p2pDownloadCancellable
          : null;
}
