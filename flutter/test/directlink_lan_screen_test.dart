import 'package:flutter/material.dart';
import 'package:flutter_hbb/directlink/backend.dart';
import 'package:flutter_hbb/directlink/lan_screen.dart';
import 'package:flutter_hbb/directlink/models.dart';
import 'package:flutter_test/flutter_test.dart';

class _Screens extends DirectLinkBackend {
  Json view = {'enabled': false, 'phase': 'off'};
  final actions = <Json>[];
  @override
  Future<Json> lanScreen(String action, [Json fields = const {}]) async {
    if (action != 'status') actions.add({'action': action, ...fields});
    return view;
  }
}

Future<void> _open(WidgetTester tester, _Screens api) async {
  await tester
      .pumpWidget(MaterialApp(home: Scaffold(body: LanScreenPage(api: api))));
  await tester.pump();
}

Future<void> _click(WidgetTester tester, String text) async {
  await tester.ensureVisible(find.text(text));
  await tester.tap(find.text(text));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets(
      'disabled until enabled and only the selected nearby identity gets a direction',
      (tester) async {
    final api = _Screens();
    await _open(tester, api);
    expect(api.actions, isEmpty);
    expect(find.text('请求配对'), findsNothing);
    api.view = {
      'enabled': true,
      'phase': 'discovering',
      'discovery': 90,
      'nearby': [
        {'id': 'first', 'name': 'Linux · AAAAAA'},
        {'id': 'second', 'name': 'Windows · BBBBBB'}
      ]
    };
    await _click(tester, '启用局域网跨屏');
    expect(api.actions.single, {'action': 'enable', 'enabled': true});
    await tester.tap(find.text('连接此电脑').last);
    await tester.pumpAndSettle();
    await _click(tester, '左侧');
    await _click(tester, '请求配对');
    expect(api.actions.last,
        {'action': 'pair', 'device': 'second', 'edge': 'left'});
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
      'incoming request waits for approval, explicit login choice and expiry',
      (tester) async {
    final api = _Screens();
    api.view = {
      'enabled': true,
      'phase': 'confirm',
      'pending': {
        'name': 'macOS · 123ABC',
        'ticket': 'first',
        'edge': null,
        'code': '12345 67890',
        'seconds': 50,
        'approved': false
      }
    };
    await _open(tester, api);
    expect(find.textContaining('对方的鼠标'), findsOneWidget);
    expect(find.text('12345 67890'), findsOneWidget);
    expect(api.actions, isEmpty);
    await _click(tester, '登录系统后自动连接');
    await _click(tester, '数字一致，允许控制');
    expect(api.actions.single, {
      'action': 'confirm',
      'ticket': 'first',
      'accept': true,
      'login': false
    });
    api.view = {'enabled': true, 'phase': 'discovering', 'issue': 'expired'};
    await tester.pump(const Duration(milliseconds: 600));
    await tester.pump();
    expect(find.text('12345 67890'), findsNothing);
    expect(find.textContaining('已过期'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
      'an incoming-only pair cannot swap roles and forgetting needs confirmation',
      (tester) async {
    final api = _Screens();
    api.view = {
      'enabled': true,
      'phase': 'online',
      'peer': 'Windows · 123ABC',
      'login': true
    };
    await _open(tester, api);
    expect(find.text('已连接'), findsOneWidget);
    expect(find.text('更改屏幕位置'), findsNothing);
    await _click(tester, '解除配对');
    await _click(tester, '取消');
    expect(api.actions, isEmpty);
    await _click(tester, '解除配对');
    await _click(tester, '确认解除');
    expect(api.actions.single, {'action': 'forget'});
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('offline pair keeps the original edge and allows switching it',
      (tester) async {
    final api = _Screens();
    api.view = {
      'enabled': true,
      'phase': 'waiting',
      'peer': 'Linux · 123ABC',
      'login': true,
      'edge': 'right'
    };
    await _open(tester, api);
    expect(find.textContaining('右侧边缘'), findsOneWidget);
    await _click(tester, '更改屏幕位置');
    await _click(tester, '下方');
    await _click(tester, '保存位置');
    expect(api.actions.single, {'action': 'direction', 'edge': 'bottom'});
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('login entry stays opt-in on both roles and pause closes sharing',
      (tester) async {
    final api = _Screens();
    api.view = {
      'enabled': true,
      'phase': 'online',
      'peer': 'Linux · 123ABC',
      'login': false,
      'edge': 'right',
    };
    await _open(tester, api);
    await _click(tester, '登录系统后自动连接');
    expect(api.actions.last, {'action': 'login', 'enabled': true});
    api.view = {...api.view, 'enabled': false, 'phase': 'off'};
    await _click(tester, '启用局域网跨屏');
    expect(api.actions.last, {'action': 'enable', 'enabled': false});
    expect(find.text('已暂停'), findsOneWidget);
    expect(find.text('选择文件'), findsNothing);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
      'file approvals show names and cancellation is bound to one offer',
      (tester) async {
    final api = _Screens();
    api.view = {
      'enabled': true,
      'phase': 'online',
      'peer': 'Linux · 123ABC',
      'files': {
        'session': 'live',
        'transfer': {
          'id': 'one-off',
          'stage': 'incoming',
          'total': 7,
          'done': 0,
          'items': [
            {'name': 'note.txt', 'size': 7}
          ]
        }
      }
    };
    await _open(tester, api);
    expect(find.textContaining('note.txt'), findsOneWidget);
    expect(find.text('选择文件'), findsNothing);
    expect(api.actions, isEmpty);
    await _click(tester, '取消传输');
    expect(api.actions.single,
        {'action': 'cancel_files', 'session': 'live', 'id': 'one-off'});
    api.view = {...api.view, 'phase': 'waiting'};
    await tester.pump(const Duration(milliseconds: 600));
    await tester.pump();
    expect(find.textContaining('note.txt'), findsNothing);
    await tester.pumpWidget(const SizedBox());
  });
}
