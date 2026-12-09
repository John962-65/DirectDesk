import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:path/path.dart' as path;
import 'package:path_provider/path_provider.dart';

import 'controller.dart';
import 'models.dart';

class DiagnosticsPage extends StatelessWidget {
  final DirectLinkController controller;
  const DiagnosticsPage({super.key, required this.controller});

  Future<void> export(BuildContext context, String ext) async {
    var saved = false;
    final ok = await controller.run(() async {
      final name =
          'DirectDesk-diagnostics-${DateTime.now().millisecondsSinceEpoch}.$ext';
      final dir = await getDownloadsDirectory();
      final target = dir != null && await dir.exists()
          ? path.join(dir.path, name)
          : await FilePicker.platform
              .saveFile(dialogTitle: '保存脱敏报告', fileName: name);
      if (target == null) return;
      await controller.api.exportDiagnostics(
          target.endsWith('.$ext') ? target : '$target.$ext');
      saved = true;
    }, failure: '导出失败，请检查目标目录是否可写。');
    if (context.mounted && ok && saved) {
      ScaffoldMessenger.of(context).showSnackBar(SnackBar(
          content: Text('已保存脱敏 ${ext == 'md' ? 'Markdown' : 'JSON'} 报告')));
    }
  }

  @override
  Widget build(BuildContext context) {
    final report = controller.diagnostics;
    return ListView(padding: const EdgeInsets.all(20), children: [
      Text('网络诊断', style: Theme.of(context).textTheme.headlineSmall),
      const SizedBox(height: 12),
      Wrap(spacing: 8, runSpacing: 6, children: [
        FilledButton.icon(
            onPressed: controller.busy ? null : controller.diagnose,
            icon: const Icon(Icons.monitor_heart_outlined),
            label: const Text('开始体检')),
        for (final ext in ['md', 'json'])
          OutlinedButton(
              onPressed: controller.busy || report == null
                  ? null
                  : () => export(context, ext),
              child: Text(ext == 'md' ? '导出脱敏 Markdown' : '导出脱敏 JSON')),
      ]),
      if (controller.busy) const LinearProgressIndicator(),
      if (report != null) ...reportCards(context, report),
    ]);
  }

  List<Widget> reportCards(BuildContext context, Json report) {
    final Json local = report['local'], proxy = report['proxy'];
    final Json? wifi = local['wifi'], outbound = proxy['outbounds'];
    final relays = (report['relays'] as List).cast<Json>();
    final tunnel = (report['tunnel'] as List?)?.cast<Json>();
    final colors = Theme.of(context).colorScheme;
    Widget warning(String text) => Text(text,
        style: TextStyle(color: colors.error, fontWeight: FontWeight.w600));
    Widget layer(String title, List<Widget> rows) => Card(
        child: Padding(
            padding: const EdgeInsets.all(14),
            child:
                Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Text(title, style: Theme.of(context).textTheme.titleMedium),
              const SizedBox(height: 6),
              ...rows
            ])));
    String unit(dynamic n, String suffix) => n == null ? '—' : '$n $suffix';
    String timing(Json? t) => t == null
        ? '未取得测量数据'
        : '应答 ${t['received']} / ${t['sent']} · 平均 ${unit(t['avg_ms'], 'ms')} · 抖动 ${unit(t['jitter_ms'], 'ms')}';
    const routes = {
      'mihomo_tun': 'Mihomo TUN',
      'tunnel_interface': '隧道接口',
      'default_interface': '默认网关',
      'other_interface': '其他网卡',
      'unavailable': '未知'
    };
    return [
      layer('第一跳与 Wi-Fi', [
        Text(local['gateway_found'] == true
            ? timing(local['gateway_ping'])
            : '未发现默认网关'),
        if (local['high_jitter'] == true) warning('第一跳抖动超过 50 ms'),
        if (wifi == null)
          const Text('当前出口无可用 Wi-Fi 指标')
        else ...[
          Text(
              '频段 ${wifi['band'] ?? '未知'} · RSSI ${unit(wifi['signal_dbm'], 'dBm')} · 信号 ${unit(wifi['signal_percent'], '%')}'),
          Text(
              '发送 ${unit(wifi['tx_mbps'], 'Mbps')} / 接收 ${unit(wifi['rx_mbps'], 'Mbps')}'),
          if (local['low_band'] == true) warning('当前使用 2.4 GHz Wi-Fi'),
          if (local['low_tx_rate'] == true) warning('发送协商速率低于 12 Mbps'),
        ],
      ]),
      layer('代理与路由出口', [
        Text(const {
              'checked': '已读取控制器快照',
              'unavailable': '未发现代理控制器',
              'denied': '控制器拒绝认证',
              'unsupported': '控制器响应不兼容'
            }[proxy['controller']] ??
            '控制器状态未知'),
        if (outbound != null) ...[
          if (outbound['proxied'] > 0)
            warning('代理节点命中 · ${outbound['proxied']}')
          else
            const Text('代理节点命中 · 0'),
          Text('TUN DIRECT 直出 · ${outbound['direct']}'),
          if (outbound['unknown'] > 0) Text('出口未确认 · ${outbound['unknown']}'),
        ],
        for (final r in proxy['routes'] as List)
          Text(
              '中继 ${r['relay']} · ${(r['egress'] as List).map((v) => routes[v] ?? '未知').join('、')}'),
      ]),
      layer('中继握手', [
        if (relays.isEmpty)
          Text(report['profile'] == 'unavailable' ? '网络配置不可用' : '未配置中继'),
        for (final r in relays)
          Text(
              '中继 ${r['relay']} · ${r['method'] == 'icmp' ? 'ICMP' : 'TCP'} · ${r['dns_resolved'] == true ? timing(r['timing']) : '地址解析失败'}'),
      ]),
      layer('EasyTier 节点链路', [
        if (tunnel == null)
          const Text('节点快照不可用')
        else if (tunnel.isEmpty)
          const Text('当前没有在线节点')
        else
          for (final n in tunnel)
            Text('节点 ${n['node']} · ${const {
                  'local': '本机',
                  'relay': '中继',
                  'p2p': 'P2P 直连'
                }[n['link']] ?? '链路未知'} · ${unit(n['latency_ms'], 'ms')} · 丢包 ${unit(n['loss_percent'], '%')}'),
      ]),
    ];
  }
}
