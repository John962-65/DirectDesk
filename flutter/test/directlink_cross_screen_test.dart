import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/directlink/cross_files.dart';
import 'package:flutter_hbb/directlink/screen_chooser.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as path;

void main() {
  testWidgets('edge selection is explicit, reversible and permission aware',
      (tester) async {
    (ScreenAction, ScreenEdge)? result;
    Future<void> open(
        {ScreenEdge? edge, bool files = true, String? blocked}) async {
      await tester.pumpWidget(MaterialApp(
        home: Scaffold(
          body: Builder(
              builder: (context) => TextButton(
                    onPressed: () async {
                      result = await showDialog<(ScreenAction, ScreenEdge)>(
                        context: context,
                        builder: (_) => ScreenChooser(
                          edge: edge,
                          filesAllowed: files,
                          unavailable: blocked,
                        ),
                      );
                    },
                    child: const Text('test'),
                  )),
        ),
      ));
      await tester.tap(find.text('test'));
      await tester.pumpAndSettle();
    }

    await open();
    expect(result, isNull);
    for (final edge in ScreenEdge.values) {
      await tester.tap(find.text(edge.label));
      await tester.pumpAndSettle();
      expect(find.textContaining('本机屏幕${edge.label}边缘'), findsOneWidget);
    }
    await tester.tap(find.text('开启跨屏'));
    await tester.pumpAndSettle();
    expect(result, (ScreenAction.enable, ScreenEdge.bottom));
    await open(edge: ScreenEdge.bottom, files: false);
    expect(find.text('跨屏传文件'), findsNothing);
    await tester.tap(find.text('关闭跨屏'));
    await tester.pumpAndSettle();
    expect(result, (ScreenAction.disable, ScreenEdge.bottom));
    await open(blocked: 'X11 required');
    expect(find.text('开启跨屏'), findsNothing);
    await tester.tap(find.text('跨屏传文件'));
    await tester.pumpAndSettle();
    expect(result?.$1, ScreenAction.files);
  });

  test('a drop is an upload of local files, never a remote read', () async {
    final dir = await Directory.systemTemp.createTemp();
    addTearDown(() => dir.delete(recursive: true));
    final file =
        await File(path.join(dir.path, '屏幕 1.txt')).writeAsString('abc');
    final selected =
        await localFiles([file.path, file.path], windowsTarget: true);
    expect(selected.isLocal, isTrue);
    expect(selected.items.single.name, '屏幕 1.txt');
    expect(selected.items.single.size, 3);
    for (final bad in [
      dir.path,
      'relative',
      '../secret',
      '//example/x',
      '${dir.path}/../屏幕 1.txt'
    ]) {
      await expectLater(
          localFiles([bad], windowsTarget: true), throwsFormatException);
    }
    if (!Platform.isWindows) {
      final link = await Link('${dir.path}/link').create(file.path);
      final ads = await File('${dir.path}/a:b').create();
      final device = await File('${dir.path}/CON.txt').create();
      for (final bad in [link.path, ads.path, device.path]) {
        await expectLater(
            localFiles([bad], windowsTarget: true), throwsFormatException);
      }
    }
  });
}
