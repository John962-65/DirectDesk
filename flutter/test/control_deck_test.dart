import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/directlink/control_deck.dart';

void main() {
  Future<List<String>> open(WidgetTester tester, Size size,
      {bool mac = false}) async {
    await tester.binding.setSurfaceSize(size);
    addTearDown(() => tester.binding.setSurfaceSize(null));
    final events = <String>[];
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: Stack(children: [
          Positioned.fill(
              child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTap: () => events.add('canvas'))),
          Positioned.fill(
            child: ControlDeck(
              move: (_) => events.add('move'),
              scroll: (steps) => events.add('wheel $steps'),
              button: (left, down) =>
                  events.add('${left ? "left" : "right"} $down'),
              keyPress: events.add,
              shortcut: (key) => events.add('shortcut $key'),
              macHost: mac,
              keyboard: () => events.add('keyboard'),
            ),
          ),
        ]),
      ),
    ));
    await tester.tap(find.byTooltip('触控板与快捷键'));
    await tester.pumpAndSettle();
    return events;
  }

  final pad = find.byKey(const ValueKey('directdesk-pad'));

  testWidgets('phone tap, drag and cancel keep the canvas independent',
      (tester) async {
    final events = await open(tester, const Size(320, 580));
    await tester.tap(pad);
    final left = await tester.startGesture(tester.getCenter(find.text('左键')));
    final drag = await tester.startGesture(tester.getCenter(pad));
    await drag.moveBy(const Offset(15, 10));
    await drag.up();
    await left.cancel();
    await tester.tap(find.text('Esc'));
    await tester.tap(find.byTooltip('软键盘'));
    await tester.tapAt(const Offset(35, 50));
    expect(events, [
      'left true',
      'left false',
      'left true',
      'move',
      'left false',
      'VK_ESCAPE',
      'keyboard',
      'canvas'
    ]);
  });

  testWidgets('tablet two-finger scroll cannot synthesize a tap',
      (tester) async {
    final events = await open(tester, const Size(1024, 768));
    final a = await tester.startGesture(tester.getCenter(pad));
    final b =
        await tester.startGesture(tester.getCenter(pad) + const Offset(38, 0));
    await a.moveBy(const Offset(0, 20));
    await b.moveBy(const Offset(0, 20));
    await a.up();
    await b.up();
    expect(events, ['wheel 1']);
    final right = await tester.startGesture(tester.getCenter(find.text('右键')));
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await right.up();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    expect(events, ['wheel 1', 'right true', 'right false']);
  });

  testWidgets(
      'editing shortcuts follow the remote keyboard on phone and tablet',
      (tester) async {
    for (final mac in [false, true]) {
      final events = await open(
          tester, mac ? const Size(1000, 760) : const Size(340, 650),
          mac: mac);
      final shortcut = find.text(mac ? 'Cmd+V' : 'Ctrl+V');
      await tester.ensureVisible(shortcut);
      await tester.pumpAndSettle();
      await tester.tap(shortcut);
      expect(events, ['shortcut VK_V']);
      await tester.pumpWidget(const SizedBox.shrink());
    }
  });

  testWidgets('closing the control deck releases held buttons once',
      (tester) async {
    final events = await open(tester, const Size(568, 235));
    final drag = await tester.startGesture(tester.getCenter(find.text('左键')));
    await tester.tap(find.byTooltip('收起触控板'));
    await tester.pump();
    await drag.up();
    expect(events, ['left true', 'left false']);
  });
}
