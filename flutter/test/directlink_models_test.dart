import 'package:flutter/material.dart';
import 'package:flutter_hbb/directlink/backend.dart';
import 'package:flutter_hbb/directlink/controller.dart';
import 'package:flutter_hbb/directlink/models.dart';
import 'package:flutter_hbb/directlink/page.dart';
import 'package:flutter_hbb/directlink/session_metrics.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';
import 'package:qr_flutter/qr_flutter.dart';

class FakeBackend extends DirectLinkBackend {
  bool paired = false, controlled = false;
  List<Json> peers = [];
  bool trust = false;
  final pins = <String>{};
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
          'link': 'lan',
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
        'mode': 'lan',
        'options': options,
        'status': {
          'proxy': {
            'state': 'verified',
            'controller': 'pipe',
            'tun_enabled': true,
            'exclusions': ['192.0.2.0/24']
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

void main() {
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
      {'device': 'b', 'link': 'p2p', 'latency_ms': 13.5, 'loss_percent': 0.2},
    ];
    await controller.refresh();
    await tester.pump();
    expect(find.text('P2P 直连'), findsOneWidget);
    expect(find.text('13.5 ms'), findsOneWidget);
    expect(find.text('0.2%'), findsOneWidget);
    api.peers = [
      {'device': 'b', 'link': 'relay'}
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

  test('device metrics handle unavailable and percentage wire values', () {
    expect(DirectLinkDevice.metric('23%'), 23);
    for (final value in [null, 'N/A', 'NaN', -1]) {
      expect(DirectLinkDevice.metric(value), isNull);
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
    await tester.tap(find.text('代理与加速'));
    await tester.pumpAndSettle();
    expect(find.text('控制器 · pipe'), findsOneWidget);
    await tester.tap(find.text('绑定出站网卡（bind_device）'));
    await tester.pumpAndSettle();
    expect(api.options['bind_device'], true);
    expect(api.options['stun_servers'], ['stun.invalid']);
    await tester.tap(find.text('网络诊断').first);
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
    await tester.tap(find.byTooltip('编辑 SSH 用户名'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextFormField), 'fixture');
    await tester.tap(find.text('保存'));
    await tester.pumpAndSettle();
    expect(api.usernames, {'device': 'fixture'});
    await tester.tap(find.byTooltip('打开 SSH'));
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
