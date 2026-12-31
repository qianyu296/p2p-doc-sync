import 'dart:io';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';

/// Bounds both encoded file reads and decoded pixel count; first frame only.
/// Reject giant source images rather than relying on codec downsampling to
/// guarantee original decoder memory use.
const maxEncodedImageBytes = 32 * 1024 * 1024;
const maxSourceImagePixels = 24 * 1024 * 1024;
const maxDecodedImageEdge = 2048;

Future<ui.Image> decodeBoundedImage(File file, int expectedSize) async {
  if (expectedSize <= 0 ||
      expectedSize > maxEncodedImageBytes ||
      await file.length() != expectedSize) {
    throw const FormatException('image size');
  }
  final handle = await file.open();
  final Uint8List bytes;
  try {
    bytes = await handle.read(expectedSize + 1);
  } finally {
    await handle.close();
  }
  if (bytes.length != expectedSize)
    throw const FormatException('image changed');
  final buffer = await ui.ImmutableBuffer.fromUint8List(bytes);
  try {
    final descriptor = await ui.ImageDescriptor.encoded(buffer);
    try {
      if (descriptor.width <= 0 ||
          descriptor.height <= 0 ||
          descriptor.width * descriptor.height > maxSourceImagePixels) {
        throw const FormatException('image dimensions');
      }
      final ratio =
          maxDecodedImageEdge /
          (descriptor.width > descriptor.height
              ? descriptor.width
              : descriptor.height);
      final codec = await descriptor.instantiateCodec(
        targetWidth:
            ratio < 1
                ? (descriptor.width * ratio).round().clamp(
                  1,
                  maxDecodedImageEdge,
                )
                : descriptor.width,
        targetHeight:
            ratio < 1
                ? (descriptor.height * ratio).round().clamp(
                  1,
                  maxDecodedImageEdge,
                )
                : descriptor.height,
      );
      try {
        return (await codec.getNextFrame()).image;
      } finally {
        codec.dispose();
      }
    } finally {
      descriptor.dispose();
    }
  } finally {
    buffer.dispose();
  }
}

class BoundedImagePreview extends StatefulWidget {
  final File file;
  final int expectedSize;
  final ValueChanged<bool>? onZoomChanged;
  final ValueChanged<int>? onSwipe;
  const BoundedImagePreview({
    super.key,
    required this.file,
    required this.expectedSize,
    this.onZoomChanged,
    this.onSwipe,
  });
  @override
  State<BoundedImagePreview> createState() => _BoundedImagePreviewState();
}

class _BoundedImagePreviewState extends State<BoundedImagePreview> {
  final _transform = TransformationController();
  ui.Image? _image;
  bool _failed = false;
  int? _pointer;
  Offset? _down;
  bool _multi = false;
  bool _wasZoomed = false;
  @override
  void initState() {
    super.initState();
    _transform.addListener(_scaleChanged);
    _decode();
  }

  Future<void> _decode() async {
    try {
      final image = await decodeBoundedImage(widget.file, widget.expectedSize);
      if (!mounted) {
        image.dispose();
        return;
      }
      setState(() => _image = image);
    } catch (_) {
      if (mounted) setState(() => _failed = true);
    }
  }

  void _scaleChanged() {
    final zoomed = _transform.value.getMaxScaleOnAxis() > 1.02;
    if (zoomed != _wasZoomed) {
      _wasZoomed = zoomed;
      widget.onZoomChanged?.call(zoomed);
    }
  }

  @override
  void dispose() {
    _transform.dispose();
    _image?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    if (_failed)
      return const Center(
        child: Padding(
          padding: EdgeInsets.all(24),
          child: Text('图片过大或无法解码，请使用本地应用打开原文件。'),
        ),
      );
    if (_image == null) return const Center(child: CircularProgressIndicator());
    return Listener(
      onPointerDown: (event) {
        if (_pointer != null) {
          _multi = true;
          return;
        }
        _pointer = event.pointer;
        _down = event.position;
        _multi = _wasZoomed;
      },
      onPointerCancel: (_) {
        _pointer = null;
        _down = null;
      },
      onPointerUp: (event) {
        if (event.pointer != _pointer) return;
        final delta = event.position - (_down ?? event.position);
        final swipe =
            !_multi &&
            !_wasZoomed &&
            delta.dx.abs() > 70 &&
            delta.dx.abs() > delta.dy.abs() * 2;
        _pointer = null;
        _down = null;
        if (swipe) widget.onSwipe?.call(delta.dx < 0 ? 1 : -1);
      },
      child: InteractiveViewer(
        transformationController: _transform,
        minScale: 1,
        maxScale: 5,
        child: Center(child: RawImage(image: _image, fit: BoxFit.contain)),
      ),
    );
  }
}
