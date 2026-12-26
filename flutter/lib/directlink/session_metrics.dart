import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:provider/provider.dart';

import 'controller.dart';
import 'models.dart';

/// The native transport terminates on loopback. Use the tunnel peer for the
/// network path, independently of RustDesk's session delay and video metrics.
class SessionMetrics extends StatelessWidget {
  final String alias;
  final Widget Function(String, String) row;

  const SessionMetrics(this.alias, this.row, {super.key});

  @override
  Widget build(BuildContext context) {
    final controller = context.read<DirectLinkController?>();
    if (controller == null) return const SizedBox.shrink();
    return ValueListenableBuilder<Map<String, DirectLinkPath>>(
      valueListenable: controller.sessionPeers,
      builder: (context, peers, _) {
        final path = peers[alias];
        if (path == null) return row('DirectLink', '链路未知');
        return Column(mainAxisSize: MainAxisSize.min, children: [
          row('DirectLink', path.label),
          row(path.link == 'relay' ? '路由估算' : '隧道延迟', path.latencyText),
          row('隧道丢包', path.lossText),
        ]);
      },
    );
  }
}

/// A trial is measured in parallel with the live ID relay. Its RTT is never
/// displayed as the session's current network delay.
class RouteTrial {
  final String label;
  final String metric;
  final int? millis;

  const RouteTrial._(this.label, this.metric, this.millis);

  static RouteTrial? fromEvent(Map<String, dynamic>? event) {
    final status = event?['directdesk_trial'];
    final label = switch (status) {
      'ice' => '正在尝试 ID 直连',
      'ice_failed' => 'ID 打洞未成功，稍后重试',
      'ice_mapped' => '正在试测 IPv4 公网映射',
      'preview_timeout' => '直连试帧超时',
      'preview_interrupted' => '直连验证中断',
      'commit_declined' => '直连切换未确认',
      'ice_signal' => '直连协商未完成',
      'ice_local_mapping' => '本机未获得公网映射',
      'ice_peer_mapping' => '未收到对端公网映射',
      'ice_no_mapping' => '双方均无公网映射',
      'ice_unreachable' => '已有映射，直连未通',
      'ice_handshake' => '直连握手未完成',
      'ice_identity' => '直连身份验证未通过',
      'waiting' => '等待私网直连',
      'probing' => '测试直连速度',
      'verifying' => '验证直连画面',
      'slow' => '直连延迟较高',
      'slow_frame' => '画面传输较慢',
      'retry' => '稍后重试直连',
      _ => null,
    };
    if (label == null) return null;
    final ms = int.tryParse(event?['directdesk_rtt']?.toString() ?? '');
    final measured = (status == 'slow' || status == 'slow_frame') &&
        ms != null &&
        ms > 0 &&
        ms <= 5000;
    return RouteTrial._(
        label, status == 'slow' ? '直连试测' : '试帧往返', measured ? ms : null);
  }

  String get summary => millis == null ? label : '$label · $metric $millis ms';
}

class TrialMetrics extends StatelessWidget {
  final Map<String, dynamic> event;
  final Widget Function(String, String) row;

  const TrialMetrics(this.event, this.row, {super.key});

  @override
  Widget build(BuildContext context) {
    final trial = RouteTrial.fromEvent(event);
    if (trial == null) return const SizedBox.shrink();
    final checkUplink = !kIsWeb &&
        (defaultTargetPlatform == TargetPlatform.windows ||
            defaultTargetPlatform == TargetPlatform.linux) &&
        const {'ice_unreachable', 'ice_local_mapping', 'ice_no_mapping'}
            .contains(event['directdesk_trial']);
    return Column(mainAxisSize: MainAxisSize.min, children: [
      row('当前线路', '中继'),
      row('直连检测', trial.label),
      if (trial.millis != null) row(trial.metric, '${trial.millis} ms'),
      if (checkUplink)
        Tooltip(
          message: '多网卡或 VPN 可能让打洞和直连走不同出口。可在设置 → 常规 → WebRTC 检查出口网卡选项。'
              '启用该选项可能绕过系统 TUN。',
          child: row('多网卡排查', '常规 → WebRTC'),
        ),
    ]);
  }
}
