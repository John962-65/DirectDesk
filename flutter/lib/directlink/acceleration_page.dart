import 'package:flutter/material.dart';

import 'controller.dart';
import 'models.dart';
import 'signaling.dart';

const _states = {
  'waiting': '等待检测',
  'disabled': '已关闭',
  'unavailable': '不可用',
  'waiting_stun': '等待 STUN',
  'verified': '已核实',
  'denied': '控制器拒绝认证',
  'unsupported': '控制器不兼容',
  'unverified': '待核实',
  'stable': '当前 NAT 无需探测',
  'probing': '正在探测',
  'recommended': '已找到候选端口块',
  'applied': '已应用',
  'manual': '可手动设置',
  'inconclusive': '探测证据不足',
  'timeout': '应答超时',
  'all_symmetric': '四个区块均为对称映射',
  'cone': 'Cone 映射',
  'symmetric': 'Symmetric 映射',
  'listening': '正在监听',
  'retrying': '正在重试',
  'mapped': 'TCP / UDP 已映射',
  'waiting_peer': '等待在线设备',
  'connecting': '正在连接',
  'waiting_reply': '等待应答',
  'forward': '正在建立转发',
};
String _label(dynamic state) => _states[state] ?? state?.toString() ?? '待检测';

class AccelerationPage extends StatelessWidget {
  final DirectLinkController controller;
  const AccelerationPage({super.key, required this.controller});

  Future<void> editSignaling(
      BuildContext context, DirectLinkAcceleration settings) async {
    final next = await showDialog<SignalingChange>(
      context: context,
      builder: (_) => SignalingDialog(settings: settings),
    );
    if (next != null && context.mounted) {
      await controller.setSignaling(settings, next.mode, next.seeds);
    }
  }

  Future<void> editCidrs(BuildContext context, List cidrs) async {
    var input = cidrs.join('\n');
    final changed = await showDialog<String>(
        context: context,
        builder: (ctx) => AlertDialog(
                title: const Text('自定义直连 CIDR'),
                content: TextFormField(
                    initialValue: input,
                    autofocus: true,
                    minLines: 3,
                    maxLines: 6,
                    decoration: const InputDecoration(labelText: '每行一个网段'),
                    onChanged: (v) => input = v),
                actions: [
                  TextButton(
                      onPressed: () => Navigator.pop(ctx),
                      child: const Text('取消')),
                  FilledButton(
                      onPressed: () => Navigator.pop(ctx, input),
                      child: const Text('应用')),
                ]));
    if (changed != null) {
      await controller.setOption('direct_cidrs',
          changed.split(RegExp(r'\s+')).where((s) => s.isNotEmpty).toList());
    }
  }

  @override
  Widget build(BuildContext context) {
    final data = controller.acceleration;
    if (!controller.status.online || data == null) {
      return Center(
          child:
              Text(controller.status.online ? '正在读取加速状态…' : '隧道上线后可以配置代理与加速。'));
    }
    final Json proxy = data.status['proxy'] ?? {};
    final Json pba = data.status['pba'] ?? {};
    final Json discovery = data.status['discovery'] ?? {};
    final mappedPort = discovery['mapped_port'];
    final cidrs = data.options['direct_cidrs'] as List;
    final blocks = (pba['blocks'] as List? ?? []).cast<Json>();
    Widget toggle(String key, String title, {String? hint}) => SwitchListTile(
        dense: true,
        title: Text(title),
        subtitle: hint == null ? null : Text(hint),
        value: data.options[key] == true,
        onChanged:
            controller.busy ? null : (v) => controller.setOption(key, v));
    return ListView(padding: const EdgeInsets.all(20), children: [
      Text('代理协同与直连加速', style: Theme.of(context).textTheme.headlineSmall),
      Card(
          child: ListTile(
        leading: const Icon(Icons.hub_outlined),
        title: const Text('本机信令模式'),
        subtitle: Text(signalingLabels[data.mode] ?? '未知模式'),
        trailing: const Icon(Icons.edit_outlined),
        onTap: controller.busy ? null : () => editSignaling(context, data),
      )),
      Card(
          child: Column(children: [
        toggle('proxy_guard', 'Clash Verge / Mihomo 代理协同',
            hint: '为私网、ID 服务器和默认 STUN 节点添加直连排除规则'),
        ListTile(
            title: Text('控制器 · ${proxy['controller'] ?? '未发现'}'),
            subtitle: Text('${_label(proxy['state'])} · TUN ${{
                  true: '已开启',
                  false: '已关闭'
                }[proxy['tun_enabled']] ?? '未知'}')),
        ExpansionTile(
            title:
                Text('当前排除列表（${(proxy['exclusions'] as List? ?? []).length}）'),
            children: [
              for (final address in proxy['exclusions'] ?? [])
                ListTile(dense: true, title: SelectableText(address))
            ]),
        ListTile(
            title: const Text('自定义直连 CIDR'),
            subtitle: Text(cidrs.isEmpty ? '尚未设置' : cidrs.join('、')),
            trailing: const Icon(Icons.edit_outlined),
            onTap: controller.busy ? null : () => editCidrs(context, cidrs)),
        toggle('bind_device', '绑定出站网卡（bind_device）',
            hint: '关闭后由系统选择出口，适用于 Tailscale 和副网卡。'),
      ])),
      Card(
          child: Column(children: [
        toggle('lan', '局域网广播发现'),
        toggle('upnp', '校内 UPnP 加速',
            hint: '两端开启后，自动申请独立 TCP / UDP 短租约。仅映射加密隧道入口。'),
        ListTile(
            title: Text('局域网 · ${_label(discovery['lan'])}'),
            subtitle: Text(
                '路由器 · ${_label(discovery['gateway'])}'
                '${mappedPort == null ? '' : ' · 端口 $mappedPort'}'
                '\n已管理连接 · ${discovery['owned_connectors'] ?? '—'}'
                '${mappedPort == null ? '' : '  /  地址交换 · ${_label(discovery['metadata'])}'}')),
      ])),
      Card(
          child: Column(children: [
        toggle('pba', 'CGNAT PBA 端口块探测'),
        ListTile(title: Text(_label(pba['state']))),
        for (final block in blocks)
          ListTile(
              dense: true,
              title: Text(
                  'Block ${block['block']} · ${block['first']}–${block['last']}'),
              trailing: Text(_label(block['mapping']))),
        if (pba['command'] != null)
          ListTile(
              title: const Text('建议命令'),
              subtitle: SelectableText(pba['command'])),
      ])),
    ]);
  }
}
