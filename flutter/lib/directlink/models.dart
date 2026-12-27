enum DirectLinkSection {
  devices,
  library,
  lanScreen,
  contacts,
  settings,
  access,
  pairing,
  acceleration,
  diagnostics,
  wake;

  bool get needsPeers => switch (this) {
        devices || library || access || wake => true,
        _ => false,
      };
}

typedef Json = Map<String, dynamic>;

class DirectLinkDevice {
  final String id, name, os;
  final DirectLinkPath path;

  DirectLinkDevice.fromJson(Json device)
      : id = device['id'] as String,
        name = device['name'] as String,
        os = device['os'] as String? ?? '未知系统',
        path = DirectLinkPath.fromJson(device);

  DirectLinkDevice.withPath(DirectLinkDevice device, this.path)
      : id = device.id,
        name = device.name,
        os = device.os;

  String get alias => 'directlink-$id';
}

class DirectLinkPath {
  final String link;
  final String? carrier;
  final double? latency, loss;

  DirectLinkPath.fromJson(Json data)
      : link = data['link'] as String? ?? 'unknown',
        carrier = const {
          'tcp': 'TCP',
          'udp': 'UDP',
          'ws': 'WS',
          'wss': 'WSS',
          'quic': 'QUIC',
        }[data['carrier']],
        latency = metric(data['estimated_latency_ms'] ??
            data['latency_ms'] ??
            data['latency']),
        loss = metric(data['loss_percent'] ?? data['loss']);

  @override
  bool operator ==(Object other) =>
      other is DirectLinkPath &&
      link == other.link &&
      carrier == other.carrier &&
      latency == other.latency &&
      loss == other.loss;

  @override
  int get hashCode => Object.hash(link, carrier, latency, loss);

  bool get direct => link == 'lan' || link == 'p2p';
  bool get usable => direct || link == 'relay';
  String get shortLabel => switch (link) {
        'lan' => '局域网',
        'p2p' => 'P2P',
        'relay' => '中继',
        _ => '待确认',
      };
  String get label {
    final text = const {
          'local': '本机',
          'lan': '局域网',
          'p2p': 'P2P 直连',
          'relay': '中继',
          'pending': '等待直连',
        }[link] ??
        '链路未知';
    return direct && carrier != null ? '$text · $carrier' : text;
  }

  String get latencyText {
    if (!usable || latency == null || latency == 0) return '—';
    return '$latency ms';
  }

  String get lossText =>
      direct && loss != null && loss! <= 100 ? '$loss%' : '—';

  String get summary => switch (link) {
        'pending' => '已发现设备，当前模式仅允许直连',
        'relay' => '路由估算 $latencyText · 丢包 $lossText',
        'lan' || 'p2p' => '$latencyText · 丢包 $lossText',
        _ => '',
      };

  static double? metric(Object? value) {
    final n = double.tryParse(
        value.toString().replaceFirst(RegExp(r'%$'), '').trim());
    return n != null && n.isFinite && n >= 0 ? n : null;
  }
}

class DirectLinkStatus {
  final String phase;
  final bool controlled, managed;
  bool get paired => phase != 'unpaired' && phase != 'loading';
  bool get online => phase == 'online';
  const DirectLinkStatus(this.phase, this.controlled, [this.managed = false]);
  factory DirectLinkStatus.fromJson(Json json) => DirectLinkStatus(
      json['runtime']['phase'] as String,
      json['controlled'] == true,
      json['managed'] == true);

  String get label =>
      const {
        'loading': '正在连接本地服务',
        'unpaired': '尚未配对',
        'online': '私有网在线',
        'starting': '隧道启动中',
        'stopped': '隧道已停止',
        'unavailable': '隧道暂不可用',
      }[phase] ??
      '状态未知';
}

class DirectLinkAcceleration {
  final Json options, status;
  final String mode, transport;
  final List<String> relays;
  DirectLinkAcceleration.fromJson(Json json)
      : options = json['options'] as Json,
        status = json['status'] as Json? ?? const {},
        mode = json['mode'] as String,
        transport = json['transport'] as String,
        relays = (json['relays'] as List).cast<String>();
}
