import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/file_tree.dart';
import 'package:p2p_doc_sync_mobile/models.dart';

FileEntry item(String path, {bool dir = false}) => FileEntry(
  relativePath: path,
  sizeBytes: dir ? 0 : 10,
  modifiedAt: DateTime.utc(2026),
  isDir: dir,
);

void main() {
  test(
    'virtual folders preserve exact download entries and search globally',
    () {
      final photo = item('项目/图片/设计 图.png');
      final nested = item('项目/会议/记录.txt');
      final root = item('readme.txt');
      final tree = FileTree([photo, nested, root, item('empty', dir: true)]);
      expect(tree.children('').map((x) => x.relativePath), [
        'empty',
        '项目',
        'readme.txt',
      ]);
      expect(tree.children('项目').map((x) => x.relativePath).toSet(), {
        '项目/图片',
        '项目/会议',
      });
      expect(tree.children('项目/图片').single, same(photo));
      expect(tree.search('设计 图').single, same(photo));
      expect(tree.search('会议').map((x) => x.relativePath), [
        '项目/会议',
        '项目/会议/记录.txt',
      ]);
      expect(tree.nearestDirectory('项目/图片/removed'), '项目/图片');
      expect(tree.nearestDirectory('removed'), '');
      expect(FileTree.parentOf('项目/图片'), '项目');
      expect(FileTree.parentOf('项目'), '');
    },
  );

  test(
    'reject invalid segments and impossible file-as-parent combinations',
    () {
      final tree = FileTree([
        item('a'),
        item('a/b.txt'),
        item('../bad'),
        item('/bad'),
        item('x//f'),
        item('x/./f'),
        item(r'a\b'),
        item('valid/okay'),
      ]);
      expect(tree.children('').map((x) => x.relativePath), ['valid', 'a']);
      expect(tree.search('b.txt'), isEmpty);
      expect(tree.search('bad'), isEmpty);
      expect(tree.children('valid').single.relativePath, 'valid/okay');
    },
  );
}
