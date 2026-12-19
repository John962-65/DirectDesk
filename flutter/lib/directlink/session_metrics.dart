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
    return ValueListenableBuilder<Map<String, Json>>(
      valueListenable: controller.sessionPeers,
      builder: (context, peers, _) {
        final peer = peers[alias];
        if (peer == null) return row('DirectLink', '链路未知');
        final latency = DirectLinkDevice.metric(peer['latency_ms']);
        final loss = DirectLinkDevice.metric(peer['loss_percent']);
        return Column(mainAxisSize: MainAxisSize.min, children: [
          row('DirectLink',
              DirectLinkDevice.linkLabel(peer['link'] as String?)),
          row('隧道延迟', latency == null ? '—' : '$latency ms'),
          row('隧道丢包', loss == null ? '—' : '$loss%'),
        ]);
      },
    );
  }
}
