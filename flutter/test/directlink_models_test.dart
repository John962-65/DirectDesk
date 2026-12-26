import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter/gestures.dart' show kSecondaryMouseButton;
import 'package:flutter_hbb/directlink/wake_panel.dart';
import 'package:flutter_hbb/directlink/backend.dart';
import 'package:flutter_hbb/directlink/controller.dart';
import 'package:flutter_hbb/directlink/id_connect.dart';
import 'package:flutter_hbb/directlink/models.dart';
import 'package:flutter_hbb/directlink/page.dart';
import 'package:flutter_hbb/directlink/session_metrics.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';
import 'package:qr_flutter/qr_flutter.dart';

class FakeBackend extends DirectLinkBackend {
  bool paired = false, controlled = false;
  List<Json> peers = [];
  String link = 'lan', mode = 'lan';
  List<String> seeds = [];
  bool trust = false;
  final pins = <String>{};
  final wakePackets = <String>[];
  @override
  Future<void> wakeLocal(String mac) async {
    wakePackets.add(mac);
  }

  @override
  Future<Json> trustStatus() async =>
      {'enabled': trust, 'devices': pins.toList()};
  @override
  Future<void> setTrustMode(bool enabled) async {
    trust = enabled;
  }

  @override
  Future<void> trustDevice(String peer, String key) async {
    pins.add(peer);
  }

  @override
  Future<void> revokeTrust(String peer) async {
    pins.remove(peer);
  }

  final usernames = <String, String?>{};
  final calls = <String>[];
  Json options = {
    'direct_cidrs': <String>[],
    'lan': true,
    'bind_device': false,
    'upnp': false,
    'pba': true,
    'proxy_guard': true,
    'stun_servers': ['stun.invalid']
  };
  @override
  Stream<Json> get events => const Stream.empty();
  @override
  Future<Json> status() async => {
        'runtime': {'phase': paired ? 'online' : 'unpaired', 'peers': peers},
        'controlled': controlled
      };
  @override
  Future<String> pairCreate(String networkName, String mode,
      {List<String> seeds = const [], String? name}) async {
    calls.add([mode, ...seeds].join(' '));
    paired = true;
    return 'fixture-invite';
  }

  @override
  Future<String> pairCode() async => 'fixture-invite';
  @override
  Future<void> copyPairCode() async {
    calls.add('sensitive-copy');
  }

  @override
  Future<void> leaveNetwork() async {
    calls.add('leave');
    paired = false;
  }

  @override
  Future<List<Json>> listPeers() async => [
        {
          'id': 'device',
          'name': 'Fixture peer',
          'os': 'Linux',
          'link': link,
          'carrier': 'udp',
          'latency': '12.5',
          'loss': '4%'
        }
      ];
  @override
  Future<String> sessionAlias(String peerId) async => 'directlink-$peerId';
  @override
  Future<void> setControlled(bool enabled) async {
    controlled = enabled;
  }

  @override
  Future<void> forceDisconnect() async {
    calls.add('force');
  }

  @override
  Future<String?> sshUsername(String peerId) async => usernames[peerId];
  @override
  Future<void> setSshUsername(String peerId, String? username) async {
    usernames[peerId] = username;
  }

  @override
  Future<void> openSsh(String peerId) async {
    calls.add('ssh-$peerId');
  }

  @override
  Future<Json> acceleration() async => {
        'mode': mode,
        'transport': 'quic',
        'relays': seeds,
        'options': options,
        'status': {
          'proxy': {
            'state': 'verified',
            'controller': 'pipe',
            'tun_enabled': true,
            'exclusions': ['192.0.2.0/24']
          },
          'discovery': {
            'gateway': options['upnp'] == true ? 'mapped' : 'disabled',
            'mapped_port': options['upnp'] == true ? 41121 : null,
            'metadata': 'verified',
          },
          'pba': {
            'state': 'probing',
            'blocks': [
              {'block': 0, 'first': 2048, 'last': 15872, 'mapping': 'cone'}
            ]
          },
        }
      };
  @override
  Future<void> setSignaling(
      String mode, List<String> seeds, String transport) async {
    calls.add('configure $mode $transport');
    this.mode = mode;
    this.seeds = seeds;
  }

  @override
  Future<void> setAcceleration(Json value) async {
    options = value;
  }

  @override
  Future<Json> diagnose() async => {
        'local': {'gateway_found': false},
        'proxy': {
          'controller': 'checked',
          'outbounds': {'direct': 2, 'proxied': 1, 'unknown': 0},
          'routes': []
        },
        'tunnel': null,
        'relays': []
      };
}

class EventBackend extends FakeBackend {
  final stream = StreamController<Json>.broadcast(sync: true);
  int reads = 0;
  Completer<List<Json>>? deferred;

  @override
  Stream<Json> get events => stream.stream;

  @override
  Future<List<Json>> listPeers() {
    reads++;
    return deferred?.future ?? super.listPeers();
  }

  Future<void> send(String? next) async {
    if (next != null) link = next;
    peers = [
      if (next != null)
        {
          'device': 'device',
          'link': next,
          'carrier': 'udp',
          'latency_ms': 17.5,
        }
    ];
    stream.add(await status());
  }
}

Future<void> tapText(WidgetTester tester, String text) async {
  final item = find.text(text).first;
  await tester.ensureVisible(item);
  await tester.tap(item);
  await tester.pumpAndSettle();
}

Future<void> openAccess(WidgetTester tester) async {
  await tapText(tester, '设置');
  await tapText(tester, '安全与访问');
}

Future<void> expectSshEnabled(WidgetTester tester, bool enabled) async {
  await tester.tap(find.byTooltip('设备操作'));
  await tester.pumpAndSettle();
  final ssh = find.ancestor(
      of: find.text('打开 SSH'),
      matching: find.byWidgetPredicate((widget) => widget is PopupMenuItem));
  expect(tester.widget<PopupMenuItem>(ssh).enabled, enabled);
  await tester.tapAt(const Offset(20, 20));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('desktop password hides on rotation, timeout, and refresh',
      (tester) async {
    var refreshes = 0;
    Future<void> show(String value) => tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: TemporaryAccess(
                password: value,
                onRefresh: () {
                  refreshes++;
                }))));
    await show('fixture-a');
    expect(find.text('fixture-a'), findsNothing);
    await tester.tap(find.byTooltip('显示一次性密码'));
    await tester.pump();
    expect(find.text('fixture-a'), findsOneWidget);
    await tester.pump(const Duration(seconds: 15));
    expect(find.text('fixture-a'), findsNothing);
    await tester.tap(find.byTooltip('显示一次性密码'));
    await tester.pump();
    await show('fixture-b');
    expect(find.text('fixture-b'), findsNothing);
    await tester.tap(find.byTooltip('显示一次性密码'));
    await tester.pump();
    await tester.tap(find.byTooltip('刷新一次性密码'));
    await tester.pump();
    expect(find.text('fixture-b'), findsNothing);
    expect(refreshes, 1);
  });

  testWidgets(
      'one compact connection page, device library and protected access',
      (tester) async {
    final api = FakeBackend()..paired = true;
    final controller = DirectLinkController(api: api);
    addTearDown(() => tester.binding.setSurfaceSize(null));
    await tester.binding.setSurfaceSize(const Size(540, 540));
    var opened = '';
    await tester.pumpWidget(MaterialApp(
        theme: ThemeData.dark(),
        home: DirectLinkPage(
          controller: controller,
          idConnect: IdConnect(
              localId: '321654987',
              ready: true,
              access: TemporaryAccess(password: 'fixture-a', onRefresh: () {}),
              onConnect: (id) async => opened = id),
          contacts: const Text('Peer directory'),
          openSession: (alias, _) => opened = alias,
          onLeave: () {},
        )));
    await tester.pumpAndSettle();
    expect(find.byType(TextField), findsOneWidget);
    expect(find.text('代理与加速'), findsNothing);
    expect(find.text('允许被 DirectLink 同网控制'), findsNothing);
    expect(find.text('fixture-a'), findsNothing);
    await tapText(tester, '我的设备');
    expect(find.byType(TextField), findsNothing);
    await tapText(tester, 'Fixture peer');
    expect(opened, 'directlink-device');
    await tapText(tester, '通讯录');
    expect(find.text('Peer directory'), findsOneWidget);
    await tapText(tester, '返回我的设备');
    await tapText(tester, '远程开机');
    expect(find.text('唤醒本地局域网电脑'), findsOneWidget);
    await tapText(tester, '远程控制');
    expect(find.byType(TextField), findsOneWidget);
    await tester.enterText(find.byType(TextField), '123456789');
    await tapText(tester, '连接');
    expect(opened, '123456789');
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    controller.dispose();
  });

  testWidgets('desktop temporary access is hidden on blur or navigation',
      (tester) async {
    final controller = DirectLinkController(api: FakeBackend());
    await tester.pumpWidget(MaterialApp(
      home: DirectLinkPage(
        controller: controller,
        idConnect: IdConnect(
          localId: '123456789',
          ready: true,
          access: TemporaryAccess(password: 'fixture-a', onRefresh: () {}),
          onConnect: (_) async {},
        ),
        openSession: (_, __) {},
        onLeave: () {},
      ),
    ));
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('显示一次性密码'));
    await tester.pumpAndSettle();
    expect(find.text('fixture-a'), findsOneWidget);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    expect(find.text('fixture-a'), findsNothing);
    await tester.tap(find.byTooltip('显示一次性密码'));
    await tester.pumpAndSettle();
    await tapText(tester, '设置');
    await tapText(tester, '远程控制');
    expect(find.text('fixture-a'), findsNothing);
    await tester.pumpWidget(const SizedBox());
    controller.dispose();
  });

  testWidgets('other session types use the same guarded target field',
      (tester) async {
    final submitted = <(String, ConnectionAction)>[];
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: IdConnect(
          localId: '123456789',
          ready: true,
          onConnect: (_) async => fail('unexpected normal session'),
          onAction: (id, action) async => submitted.add((id, action)),
        ),
      ),
    ));
    for (final (target, action) in [
      ('123456789', '传输文件'),
      ('directlink-fixture', '请求对方确认'),
      ('987 654 321', '请求对方确认'),
      ('Test-PC', '传输文件'),
    ]) {
      await tester.enterText(find.byType(TextField), target);
      await tester.tap(find.byTooltip('更多连接方式'));
      await tester.pumpAndSettle();
      await tapText(tester, action);
    }
    expect(submitted, [
      ('987654321', ConnectionAction.approve),
      ('Test-PC', ConnectionAction.files),
    ]);
  });

  test('recent names never expose private routing keys or substitute for IDs',
      () {
    expect(
        recentDeviceName('123456', ' Workstation ', 'fixture'), 'Workstation');
    expect(recentDeviceName('123456', '123 456', 'fixture'), 'fixture');
    expect(recentDeviceName('123456', 'directlink-device', '...'), isNull);
    expect(recentDeviceName('123456', 'user@pc', 'fixture\nlabel'), isNull);
    expect(recentDeviceName('123456', '::1', '192.0.2.1'), isNull);
    expect(recentDeviceName('123456', 'a\u202ehost', ''), isNull);
  });

  test('home shows available paths first without shuffling by latency', () {
    final controller = DirectLinkController(api: FakeBackend());
    addTearDown(controller.dispose);
    controller.devices = [
      for (final (index, path)
          in ['pending', 'relay', 'p2p', 'lan', 'lan'].indexed)
        DirectLinkDevice.fromJson(
            {'id': 'peer$index', 'name': 'same', 'link': path}),
    ];
    expect(controller.homeDevices.map((d) => d.id),
        ['peer1', 'peer2', 'peer3', 'peer4']);
    expect(controller.devices.first.id, 'peer0');
  });

  testWidgets('navigation during an older refresh loads only the final panel',
      (tester) async {
    final api = EventBackend()..paired = true;
    final controller = DirectLinkController(api: api);
    addTearDown(api.stream.close);
    final reply = Completer<List<Json>>();
    api.deferred = reply;
    controller.initialize();
    await tester.pump();
    expect(api.reads, 1);
    controller.select(DirectLinkSection.access);
    controller.select(DirectLinkSection.settings);
    controller.select(DirectLinkSection.acceleration);
    reply.complete([
      {'id': 'old', 'name': 'Old entry', 'link': 'lan'}
    ]);
    await tester.pump();
    expect(controller.devices, isEmpty);
    expect(controller.trustLoaded, isFalse);
    expect(controller.acceleration?.mode, 'lan');
    expect(controller.parent, DirectLinkSection.settings);
    controller.dispose();
  });

  testWidgets('mobile paste validates IDs without initiating a session',
      (tester) async {
    tester.view.physicalSize = const Size(320, 640);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    var data = '123 456 789';
    final calls = <String>[];
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.getData') return {'text': data};
      return null;
    });
    addTearDown(() =>
        messenger.setMockMethodCallHandler(SystemChannels.platform, null));
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: IdConnect(
      mobile: true,
      localId: null,
      ready: true,
      onConnect: (id) async {
        calls.add(id);
      },
    ))));
    await tester.tap(find.byTooltip('粘贴设备 ID'));
    await tester.pumpAndSettle();
    expect(calls, isEmpty);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(calls, ['123456789']);
    data = 'invalid@target';
    await tester.tap(find.byTooltip('粘贴设备 ID'));
    await tester.pumpAndSettle();
    expect(find.textContaining('剪贴板中没有有效'), findsOneWidget);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.textContaining('请输入有效的设备 ID'), findsOneWidget);
    expect(calls, ['123456789']);
  });

  testWidgets('wake requires an explicit valid unicast target', (tester) async {
    final api = FakeBackend();
    final controller = DirectLinkController(api: api);
    addTearDown(controller.dispose);
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: ListView(children: [WakePanel(controller: controller)]))));
    await tester.tap(find.text('远程开机'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('唤醒本地局域网电脑'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextFormField), 'ff:ff:ff:ff:ff:ff');
    await tester.tap(find.text('发送唤醒包'));
    await tester.pumpAndSettle();
    expect(api.wakePackets, isEmpty);
    await tester.enterText(find.byType(TextFormField), '02:00:00:00:00:01');
    await tester.tap(find.text('发送唤醒包'));
    await tester.pumpAndSettle();
    expect(api.wakePackets, ['02:00:00:00:00:01']);
  });

  test('quick connect accepts only native device IDs', () {
    expect(deviceId(' 123\u00a0456 789\t'), '123456789');
    expect(deviceId(' Demo_PC-2 '), 'Demo_PC-2');
    for (final text in [
      '',
      '127.0.0.1',
      'demo:22',
      'peer@server',
      '123456/r',
      '123456\\r',
      'directlink-abcd',
      'directlink://invite',
      '12345678901234567',
    ]) {
      expect(deviceId(text), isNull);
    }
  });

  testWidgets(
      'unpaired ID connect uses native login and keeps pairing optional',
      (tester) async {
    final api = FakeBackend();
    final controller = DirectLinkController(api: api);
    final opened = <String>[];
    final pending = Completer<void>();
    await tester.pumpWidget(MaterialApp(
        home: DirectLinkPage(
      controller: controller,
      idConnect: IdConnect(
        localId: '321 654 987',
        ready: true,
        onConnect: (id) async {
          opened.add(id);
          await pending.future;
        },
      ),
      openSession: (_, __) => fail('used overlay instead of native ID'),
      onLeave: () {},
    )));
    await tester.pumpAndSettle();
    expect(find.text('321 654 987'), findsOneWidget);
    expect(find.textContaining('ID 连接无需配对'), findsOneWidget);
    expect(find.text('前往配对'), findsOneWidget);
    expect(find.text('尚未加入私有网络'), findsNothing);
    await tapText(tester, '前往配对');
    await tapText(tester, '返回远程控制');
    await tapText(tester, '远程开机');
    await tapText(tester, '返回远程控制');
    expect(find.byType(Switch), findsNothing);
    final field = find.byType(TextField);
    await tester.enterText(field, '321654987');
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.textContaining('这是本机 ID'), findsOneWidget);
    await tester.enterText(field, 'directlink://fixture');
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.textContaining('有效的设备 ID'), findsOneWidget);
    expect(opened, isEmpty);
    await tester.enterText(field, '123 456 789');
    await tester.testTextInput.receiveAction(TextInputAction.go);
    await tester.pump();
    await tester.tap(find.text('连接中…'));
    pending.complete();
    await tester.pumpAndSettle();
    expect(opened, ['123456789']);
    expect(api.calls, isEmpty);
    expect(api.paired, isFalse);
    await tester.pumpWidget(const SizedBox());
    controller.dispose();
  });

  testWidgets(
      'recent IDs reconnect through the normal action and exclude private targets',
      (tester) async {
    final opened = <String>[];
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: SizedBox(
      width: 340,
      child: IdConnect(
        localId: '321654987',
        ready: true,
        recentIds: const [
          '321 654 987',
          '123456789',
          '123 456 789',
          'Test-PC',
          'test-pc',
          'directlink-node',
          '127.0.0.1:2222',
          '123456789@other',
        ],
        onConnect: (id) async => opened.add(id),
      ),
    ))));
    expect(find.text('123 456 789'), findsNothing);
    await tester.tap(find.byTooltip('最近连接'));
    await tester.pumpAndSettle();
    expect(find.byType(PopupMenuItem<String>), findsNWidgets(2));
    expect(find.text('123 456 789'), findsOneWidget);
    await tester.tap(find.text('123 456 789'));
    await tester.pumpAndSettle();
    expect(opened, ['123456789']);
    expect(tester.widget<TextField>(find.byType(TextField)).controller?.text,
        '123 456 789');
    expect(tester.takeException(), isNull);
  });

  testWidgets('ID controls follow direction restrictions and recover on errors',
      (tester) async {
    Widget card(String? local, Future<void> Function(String)? open) =>
        MaterialApp(
            home: Scaffold(
                body: SizedBox(
          width: 340,
          child: IdConnect(localId: local, ready: false, onConnect: open),
        )));
    await tester.pumpWidget(card('654321', null));
    expect(find.text('服务未就绪'), findsOneWidget);
    expect(find.byType(TextField), findsNothing);
    final opened = <String>[];
    await tester.pumpWidget(card(null, (id) async {
      opened.add(id);
      if (opened.length == 1) throw Exception('private details');
    }));
    expect(find.text('本机 ID'), findsNothing);
    await tester.enterText(find.byType(TextField), 'Test-PC');
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(find.textContaining('无法打开远程桌面'), findsOneWidget);
    expect(find.textContaining('private details'), findsNothing);
    await tester.tap(find.text('连接'));
    await tester.pumpAndSettle();
    expect(opened, ['Test-PC', 'Test-PC']);
  });

  testWidgets(
      'one native event updates cards, SSH and session metrics without reloading names',
      (tester) async {
    final api = EventBackend()..paired = true;
    await api.send('pending');
    final controller = DirectLinkController(api: api);
    addTearDown(api.stream.close);
    await tester.pumpWidget(MaterialApp(
        home: DirectLinkPage(
            controller: controller, openSession: (_, __) {}, onLeave: () {})));
    await tester.pumpAndSettle();
    await expectSshEnabled(tester, false);
    expect(api.reads, 1);
    var updates = 0;
    controller.sessionPeers.addListener(() => updates++);
    await api.send('p2p');
    await tester.pump();
    expect(find.text('P2P 直连 · UDP'), findsOneWidget);
    expect(find.textContaining('17.5 ms'), findsOneWidget);
    await expectSshEnabled(tester, true);
    await api.send('p2p');
    await tester.pump(const Duration(seconds: 4));
    expect(updates, 1);
    await api.send('pending');
    await tester.pump();
    await expectSshEnabled(tester, false);
    expect(controller.sessionPeers.value['directlink-device']!.usable, isFalse);
    await api.send(null);
    await tester.pumpAndSettle();
    expect(find.text('Fixture peer'), findsNothing);
    expect(controller.sessionPeers.value, isEmpty);
    expect(api.reads, 1);
    await api.send('p2p');
    await tester.pumpAndSettle();
    expect(find.text('Fixture peer'), findsOneWidget);
    expect(api.reads, 2);
    await tester.pumpWidget(const SizedBox());
    controller.dispose();
  });

  testWidgets(
      'a late device response cannot restore a revoked route or a departed peer',
      (tester) async {
    final api = EventBackend()..paired = true;
    final controller = DirectLinkController(api: api);
    addTearDown(api.stream.close);
    await api.send('p2p');
    controller.initialize();
    await tester.pump();
    expect(controller.devices.single.path.usable, isTrue);
    for (final next in ['pending', null]) {
      final reply = Completer<List<Json>>();
      api.deferred = reply;
      final pending = controller.refresh();
      await tester.pump();
      await api.send(next);
      reply.complete([
        {'id': 'device', 'name': 'Fixture peer', 'os': 'Linux', 'link': 'p2p'}
      ]);
      await pending;
      if (next == null) {
        expect(controller.devices, isEmpty);
      } else {
        expect(controller.devices.single.path.link, 'pending');
      }
    }
    await tester.pumpWidget(const SizedBox());
    controller.dispose();
  });

  testWidgets(
      'only local mapping or reachability failures show the uplink hint',
      (tester) async {
    Future<void> show(String status) => tester.pumpWidget(MaterialApp(
          home: TrialMetrics(
              {'directdesk_trial': status}, (key, value) => Text(value)),
        ));
    for (final state in [
      'ice_local_mapping',
      'ice_no_mapping',
      'ice_unreachable'
    ]) {
      await show(state);
      expect(find.text('常规 → WebRTC'), findsOneWidget);
    }
    for (final state in ['ice_peer_mapping', 'ice_identity', 'ice', 'slow']) {
      await show(state);
      expect(find.text('常规 → WebRTC'), findsNothing);
    }
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('relay monitor distinguishes a slow trial from ordinary retries',
      (tester) async {
    Future<void> show(String status, String ms) => tester.pumpWidget(
          MaterialApp(
            home: TrialMetrics(
                {'directdesk_trial': status, 'directdesk_rtt': ms},
                (name, value) => Text(value)),
          ),
        );
    expect(RouteTrial.fromEvent(null), isNull);
    expect(
        RouteTrial.fromEvent(
            {'directdesk_trial': 'slow', 'directdesk_rtt': '120'})?.summary,
        '直连延迟较高 · 直连试测 120 ms');
    expect(
        RouteTrial.fromEvent(
            {'directdesk_trial': 'retry', 'directdesk_rtt': '222'})?.summary,
        '稍后重试直连');
    await show('ice', '99');
    expect(find.text('正在尝试 ID 直连'), findsOneWidget);
    expect(find.text('中继'), findsOneWidget);
    expect(find.text('99 ms'), findsNothing);
    await show('ice_failed', '');
    expect(find.text('ID 打洞未成功，稍后重试'), findsOneWidget);
    for (final item in {
      'ice_mapped': '正在试测 IPv4 公网映射',
      'preview_timeout': '直连试帧超时',
      'preview_interrupted': '直连验证中断',
      'commit_declined': '直连切换未确认',
      'ice_signal': '直连协商未完成',
      'ice_local_mapping': '本机未获得公网映射',
      'ice_peer_mapping': '未收到对端公网映射',
      'ice_no_mapping': '双方均无公网映射',
      'ice_unreachable': '已有映射，直连未通',
      'ice_handshake': '直连握手未完成',
      'ice_identity': '直连身份验证未通过',
    }.entries) {
      await show(item.key, '234');
      expect(find.text(item.value), findsOneWidget);
      expect(find.text('中继'), findsOneWidget);
      expect(find.text('234 ms'), findsNothing);
    }
    await show('waiting', '');
    expect(find.text('等待私网直连'), findsOneWidget);
    expect(find.text('中继'), findsOneWidget);
    await show('verifying', '');
    expect(find.text('验证直连画面'), findsOneWidget);
    await show('slow', '122');
    expect(find.text('直连延迟较高'), findsOneWidget);
    expect(find.text('122 ms'), findsOneWidget);
    await show('retry', '122');
    expect(find.text('稍后重试直连'), findsOneWidget);
    expect(find.text('122 ms'), findsNothing);
    await show('slow_frame', '1030');
    expect(find.text('画面传输较慢'), findsOneWidget);
    expect(find.text('1030 ms'), findsOneWidget);
    await show('slow', 'untrusted');
    expect(find.textContaining('untrusted'), findsNothing);
    await show('ignored', '122');
    expect(find.byType(Text), findsNothing);
  });

  testWidgets('monitor tracks the selected tunnel peer and clears stale stats',
      (tester) async {
    final api = FakeBackend()..paired = true;
    final controller = DirectLinkController(api: api);
    addTearDown(controller.dispose);
    await tester.pumpWidget(MaterialApp(
      home: ChangeNotifierProvider.value(
        value: controller,
        child: SessionMetrics('directlink-b', (name, value) => Text(value)),
      ),
    ));
    expect(find.text('链路未知'), findsOneWidget);
    api.peers = [
      {'device': 'a', 'link': 'lan', 'latency_ms': 2},
      {
        'device': 'b',
        'link': 'p2p',
        'carrier': 'udp',
        'latency_ms': 13.5,
        'loss_percent': 0.2
      },
    ];
    await controller.refresh();
    await tester.pump();
    expect(find.text('P2P 直连 · UDP'), findsOneWidget);
    expect(find.text('13.5 ms'), findsOneWidget);
    expect(find.text('0.2%'), findsOneWidget);
    api.peers = [
      {'device': 'b', 'link': 'relay', 'carrier': 'udp', 'loss_percent': 0}
    ];
    await controller.refresh();
    await tester.pump();
    expect(find.text('中继'), findsOneWidget);
    expect(find.text('—'), findsNWidgets(2));
    await controller.leaveNetwork();
    await tester.pump();
    expect(find.text('链路未知'), findsOneWidget);
    expect(find.text('中继'), findsNothing);
  });

  test('session tab badges distinguish direct, relay and unavailable routes',
      () {
    for (final entry in const {
      'lan': '局域网',
      'p2p': 'P2P',
      'relay': '中继',
      'pending': '待确认',
      'unknown': '待确认',
      'local': '待确认',
    }.entries) {
      final path =
          DirectLinkPath.fromJson({'link': entry.key, 'carrier': 'udp'});
      expect(path.shortLabel, entry.value);
    }
  });

  test(
      'route estimates and inactive transports cannot masquerade as direct metrics',
      () {
    final relay = DirectLinkPath.fromJson({
      'link': 'relay',
      'carrier': 'tcp',
      'estimated_latency_ms': 25,
      'loss_percent': 0,
    });
    expect(relay.label, '中继');
    expect(relay.summary, '路由估算 25.0 ms · 丢包 —');
    expect(relay.usable, isTrue);
    final invalid = DirectLinkPath.fromJson({
      'link': 'p2p',
      'carrier': 'tcp://192.0.2.10:11010',
      'latency': '0',
      'loss': '150%'
    });
    expect(invalid.label, 'P2P 直连');
    expect(invalid.latencyText, '—');
    expect(invalid.lossText, '—');
  });

  testWidgets(
      'pending devices enable desktop and SSH only after a direct path arrives',
      (tester) async {
    final api = FakeBackend()
      ..paired = true
      ..link = 'pending';
    final controller = DirectLinkController(api: api);
    String? opened;
    await tester.pumpWidget(MaterialApp(
        home: DirectLinkPage(
      controller: controller,
      openSession: (alias, _) => opened = alias,
      onLeave: () {},
    )));
    await tester.pumpAndSettle();
    expect(find.text('等待直连'), findsOneWidget);
    expect(find.textContaining('仅允许直连'), findsOneWidget);
    await expectSshEnabled(tester, false);
    await tester.tap(find.text('Fixture peer'));
    await tester.pumpAndSettle();
    expect(opened, isNull);
    api.link = 'p2p';
    await controller.refresh();
    await tester.pumpAndSettle();
    expect(find.text('P2P 直连 · UDP'), findsOneWidget);
    await expectSshEnabled(tester, true);
    await tester.tap(find.text('Fixture peer'));
    await tester.pumpAndSettle();
    expect(opened, 'directlink-device');
    await tester.pumpWidget(const SizedBox());
    controller.dispose();
  });

  testWidgets(
      'changing signaling keeps the transport and separates private relay addresses',
      (tester) async {
    final api = FakeBackend()
      ..paired = true
      ..mode = 'community'
      ..seeds = ['udp://seed.invalid:11010'];
    final controller = DirectLinkController(api: api);
    await tester.pumpWidget(MaterialApp(
        home: DirectLinkPage(
      controller: controller,
      openSession: (_, __) {},
      onLeave: () {},
    )));
    await tester.pumpAndSettle();
    await tapText(tester, '设置');
    await tester.tap(find.text('代理与加速'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('本机信令模式'));
    await tester.pumpAndSettle();
    expect(
        tester
            .widget<FilledButton>(find.widgetWithText(FilledButton, '应用并重启隧道'))
            .onPressed,
        isNull);
    await tester.tap(find.byType(DropdownButtonFormField<String>));
    await tester.pumpAndSettle();
    await tester.tap(find.text('自建 / 自营中继').last);
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(find.byType(TextField)).controller!.text,
        isEmpty);
    expect(
        tester
            .widget<FilledButton>(find.widgetWithText(FilledButton, '应用并重启隧道'))
            .onPressed,
        isNull);
    await tester.enterText(find.byType(TextField),
        'tcp://relay.invalid:11010, tcp://relay.invalid:11010');
    await tester.pumpAndSettle();
    await tester.tap(find.text('应用并重启隧道'));
    await tester.pumpAndSettle();
    expect(api.calls, ['configure self-hosted quic']);
    expect(api.seeds, ['tcp://relay.invalid:11010']);
    expect(api.paired, isTrue);
    expect(find.text('自建 / 自营中继'), findsOneWidget);
    await tester.tap(find.text('本机信令模式'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(api.calls, hasLength(1));
    await tester.pumpWidget(const SizedBox());
    controller.dispose();
  });

  test('concurrent signaling edits are not overwritten by a stale dialog',
      () async {
    final api = FakeBackend()..paired = true;
    final controller = DirectLinkController(api: api);
    addTearDown(controller.dispose);
    final previous = DirectLinkAcceleration.fromJson(await api.acceleration());
    api.mode = 'community';
    api.seeds = ['tcp://other.invalid:11010'];
    expect(await controller.setSignaling(previous, 'lan', []), isFalse);
    expect(api.calls, isEmpty);
  });

  test('device metrics handle unavailable and percentage wire values', () {
    expect(DirectLinkPath.metric('23%'), 23);
    for (final value in [null, 'N/A', 'NaN', -1]) {
      expect(DirectLinkPath.metric(value), isNull);
    }
  });

  testWidgets(
      'invite hides at 60 seconds and confirmed leave clears network state',
      (tester) async {
    final api = FakeBackend(), c = DirectLinkController(api: api);
    await tester.pumpWidget(MaterialApp(
        home: DirectLinkPage(
            controller: c, openSession: (_, __) {}, onLeave: () {})));
    await tester.pumpAndSettle();
    await tester.tap(find.text('前往配对'));
    await tester.pumpAndSettle();
    await c.createNetwork('lab', 'community', ['udp://signal.invalid:11010']);
    await tester.pumpAndSettle();
    expect(api.calls, contains('community udp://signal.invalid:11010'));
    expect(find.byType(QrImageView), findsOneWidget);
    await tester.tap(find.text('复制配对码'));
    await tester.pump();
    expect(api.calls, contains('sensitive-copy'));
    await tester.pump(const Duration(seconds: 60));
    await tester.pump();
    expect(find.byType(QrImageView), findsNothing);
    await tester.tap(find.text('显示配对码'));
    await tester.pumpAndSettle();
    expect(find.byType(QrImageView), findsOneWidget);
    await tester.tap(find.text('退出并切换网络'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(api.paired, isTrue);
    await tester.tap(find.text('退出并切换网络'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('退出并切换'));
    await tester.pumpAndSettle();
    expect(api.paired, isFalse);
    expect(c.pairingCode, isNull);
    await tester.pumpWidget(const SizedBox());
    c.dispose();
  });

  testWidgets(
      'native alias, preserved acceleration options and distinct proxy verdicts',
      (tester) async {
    final api = FakeBackend()..paired = true;
    final c = DirectLinkController(api: api);
    String? opened;
    await tester.pumpWidget(MaterialApp(
        home: DirectLinkPage(
            controller: c, openSession: (a, _) => opened = a, onLeave: () {})));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Fixture peer'));
    await tester.pumpAndSettle();
    expect(opened, 'directlink-device');
    await tapText(tester, '设置');
    await tester.tap(find.text('代理与加速'));
    await tester.pumpAndSettle();
    expect(find.text('控制器 · pipe'), findsOneWidget);
    await tester.tap(find.text('绑定出站网卡（bind_device）'));
    await tester.pumpAndSettle();
    expect(api.options['bind_device'], true);
    expect(api.options['stun_servers'], ['stun.invalid']);
    await tester.ensureVisible(find.text('校内 UPnP 加速'));
    await tester.pumpAndSettle();
    expect(find.textContaining('端口 41121'), findsNothing);
    await tester.tap(find.text('校内 UPnP 加速'));
    await tester.pumpAndSettle();
    expect(api.options['upnp'], isTrue);
    expect(find.textContaining('端口 41121'), findsOneWidget);
    expect(find.textContaining('地址交换 · 已核实'), findsOneWidget);
    await tapText(tester, '返回设置');
    await tapText(tester, '网络诊断');
    await tester.pumpAndSettle();
    await tester.tap(find.text('开始体检'));
    await tester.pumpAndSettle();
    expect(
        tester.widget<Text>(find.text('代理节点命中 · 1')).style?.color, isNotNull);
    expect(tester.widget<Text>(find.text('TUN DIRECT 直出 · 2')).style?.color,
        isNull);
    await tester.pumpWidget(const SizedBox());
    c.dispose();
  });
  testWidgets(
      'revoke keeps force-disconnect available and SSH remembers the selected peer',
      (tester) async {
    final api = FakeBackend()..paired = true;
    final c = DirectLinkController(api: api);
    await tester.pumpWidget(MaterialApp(
        home: DirectLinkPage(
            controller: c, openSession: (_, __) {}, onLeave: () {})));
    await tester.pumpAndSettle();
    expect(find.byType(Switch), findsNothing);
    await openAccess(tester);
    expect(tester.widget<Switch>(find.byType(Switch)).value, isFalse);
    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    expect(api.controlled, isTrue);
    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    expect(find.textContaining('仅拒绝新连接'), findsOneWidget);
    await tester.tap(find.text('撤销受控'));
    await tester.pumpAndSettle();
    expect(api.controlled, isFalse);
    await tester.tap(find.text('强制断开现有会话'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('重启隧道'));
    await tester.pumpAndSettle();
    expect(api.calls, contains('force'));
    await tapText(tester, '远程控制');
    await tester.tap(find.byTooltip('设备操作'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('编辑 SSH 用户名'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextFormField), 'fixture');
    await tester.tap(find.text('保存'));
    await tester.pumpAndSettle();
    expect(api.usernames, {'device': 'fixture'});
    await tester.tap(find.text('Fixture peer'), buttons: kSecondaryMouseButton);
    await tester.pumpAndSettle();
    await tester.tap(find.text('打开 SSH'));
    await tester.pumpAndSettle();
    expect(api.calls, contains('ssh-device'));
    await tester.pumpWidget(const SizedBox());
    c.dispose();
  });
  testWidgets(
      'passwordless access requires explicit consent and revokes offline pins',
      (tester) async {
    final api = FakeBackend()..paired = true;
    final c = DirectLinkController(api: api);
    await tester.pumpWidget(MaterialApp(
        home: DirectLinkPage(
            controller: c, openSession: (_, __) {}, onLeave: () {})));
    await tester.pumpAndSettle();
    await openAccess(tester);
    await tester.ensureVisible(find.text('同网设备信任'));
    await tester.tap(find.text('同网设备信任'));
    await tester.pumpAndSettle();
    final toggle = find.text('允许已信任设备免密控制');
    await tester.ensureVisible(toggle);
    await tester.tap(toggle);
    await tester.pumpAndSettle();
    expect(find.textContaining('包括锁屏时'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(api.trust, false);
    await tester.tap(toggle);
    await tester.pumpAndSettle();
    await tester.tap(find.text('开启免密'));
    await tester.pumpAndSettle();
    expect(api.trust, true);
    api.pins.add('offline-fixture');
    await c.refresh();
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('撤销信任'));
    await tester.tap(find.text('撤销信任'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('撤销信任').last);
    await tester.pumpAndSettle();
    expect(api.pins, isEmpty);
    await tester.ensureVisible(toggle);
    await tester.tap(toggle);
    await tester.pumpAndSettle();
    expect(api.trust, false);
    await tester.pumpWidget(const SizedBox());
    c.dispose();
  });
}
