enum DirectLinkSection { devices, pairing, acceleration, diagnostics }

typedef Json = Map<String, dynamic>;

class DirectLinkDevice {
  final String id, name, os, link;
  final double? latency, loss;

  DirectLinkDevice.fromJson(Json device)
      : id = device['id'] as String,
        name = device['name'] as String,
        os = device['os'] as String? ?? '未知系统',
        link = device['link'] as String,
        latency = metric(device['latency']),
        loss = metric(device['loss']);

  static String linkLabel(String? link) =>
      const {
        'lan': '局域网',
        'p2p': 'P2P 直连',
        'relay': '中继',
      }[link] ??
      '链路未知';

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
  final String mode;
  DirectLinkAcceleration.fromJson(Json json)
      : options = json['options'] as Json,
        status = json['status'] as Json? ?? const {},
        mode = json['mode'] as String;
}
