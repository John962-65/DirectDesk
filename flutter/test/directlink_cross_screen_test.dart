import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart'
    show DesktopTabController, DesktopTabType, TabInfo;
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
    await open(blocked: 'Missing mouse permission');
    expect(find.text('开启跨屏'), findsNothing);
    await tester.tap(find.text('跨屏传文件'));
    await tester.pumpAndSettle();
    expect(result?.$1, ScreenAction.files);
  });

  testWidgets('Wayland offers pointer-only instructions and file actions',
      (tester) async {
    await tester.pumpWidget(const MaterialApp(
      home: Scaffold(body: ScreenChooser(wayland: true, filesAllowed: true)),
    ));
    expect(find.textContaining('Wayland'), findsOneWidget);
    expect(find.textContaining('Shift'), findsNothing);
    expect(find.textContaining('Esc'), findsNothing);
    expect(find.text('跨屏传文件'), findsOneWidget);
    await tester.pumpWidget(const MaterialApp(
      home: Scaffold(
          body: ScreenChooser(
              wayland: true,
              filesAllowed: true,
              edge: ScreenEdge.top,
              authorizing: true)),
    ));
    expect(find.textContaining('等待系统授权'), findsOneWidget);
    expect(find.text('关闭跨屏'), findsOneWidget);
  });

  testWidgets('only the current file tab accepts a drop, never behind a dialog',
      (tester) async {
    final tabs = DesktopTabController(tabType: DesktopTabType.fileTransfer);
    final state = tabs.state.value;
    for (final id in ['first', 'second']) {
      state.tabs.add(TabInfo(key: id, label: id, page: const SizedBox()));
    }
    final first = CrossFileTarget('first', tabs);
    final second = CrossFileTarget('second', tabs);
    await tester.pumpWidget(const MaterialApp(home: Scaffold()));
    final context = tester.element(find.byType(Scaffold));
    expect(first.acceptsDrop(context), isTrue);
    expect(second.acceptsDrop(context), isFalse);
    state.selected = 1;
    expect(first.acceptsDrop(context), isFalse);
    expect(second.acceptsDrop(context), isTrue);
    final dialog =
        showDialog<void>(context: context, builder: (_) => const AlertDialog());
    await tester.pumpAndSettle();
    expect(second.acceptsDrop(context), isFalse);
    Navigator.pop(context);
    await tester.pumpAndSettle();
    await dialog;
    expect(second.acceptsDrop(context), isTrue);
    state.tabs.clear();
    expect(second.acceptsDrop(context), isFalse);
  });

  test('file confirmation shows a stable device identifier', () {
    const target = CrossFileTarget('12345678', null);
    expect(target.label('workstation'), '12345678 · workstation');
    expect(target.label('alias\nother device'), '12345678');
    const private = CrossFileTarget('directlink-1234abcd-5678', null);
    expect(private.label('workstation'), '私网设备 1234abcd · workstation');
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
    final other = await Directory(path.join(dir.path, 'other')).create();
    final duplicate = await File(path.join(other.path, '屏幕 1.TXT')).create();
    await expectLater(
        localFiles([file.path, duplicate.path], windowsTarget: true),
        throwsFormatException);
    if (!Platform.isWindows) {
      final link = await Link('${dir.path}/link').create(file.path);
      final ads = await File('${dir.path}/a:b').create();
      final device = await File('${dir.path}/CON.txt').create();
      final deviceWithSpace = await File('${dir.path}/NUL .readme').create();
      final deviceWithSuperscript = await File('${dir.path}/COM¹.txt').create();
      for (final bad in [
        link.path,
        ads.path,
        device.path,
        deviceWithSpace.path,
        deviceWithSuperscript.path
      ]) {
        await expectLater(
            localFiles([bad], windowsTarget: true), throwsFormatException);
      }
    }
  });
}
