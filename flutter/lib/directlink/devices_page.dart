import 'package:flutter/material.dart';

import 'controller.dart';
import 'models.dart';
import 'trust_panel.dart';
import 'wake_panel.dart';

class DevicesPage extends StatelessWidget {
  final DirectLinkController controller;
  final Widget? idConnect;
  final void Function(String alias, String name) openSession;
  const DevicesPage(
      {super.key,
      required this.controller,
      required this.openSession,
      this.idConnect});

  Future<bool> confirm(BuildContext context, String title, String message,
          String action) async =>
      await showDialog<bool>(
          context: context,
          builder: (ctx) =>
              AlertDialog(title: Text(title), content: Text(message), actions: [
                TextButton(
                    onPressed: () => Navigator.pop(ctx, false),
                    child: const Text('取消')),
                FilledButton(
                    onPressed: () => Navigator.pop(ctx, true),
                    child: Text(action)),
              ])) ??
      false;

  Future<void> editUser(BuildContext context, DirectLinkDevice device) async {
    String? username;
    final loaded = await controller.run(() async {
      username = await controller.api.sshUsername(device.id);
    });
    if (!context.mounted || !loaded) return;
    final changed = await showDialog<String>(
        context: context,
        builder: (ctx) => AlertDialog(
                title: Text('SSH 用户名 · ${device.name}'),
                content: TextFormField(
                    autofocus: true,
                    initialValue: username ?? '',
                    decoration: const InputDecoration(labelText: '登录用户名（可留空）'),
                    onChanged: (value) => username = value),
                actions: [
                  TextButton(
                      onPressed: () => Navigator.pop(ctx),
                      child: const Text('取消')),
                  FilledButton(
                      onPressed: () =>
                          Navigator.pop(ctx, username?.trim() ?? ''),
                      child: const Text('保存')),
                ]));
    if (changed != null) {
      await controller.run(() => controller.api
          .setSshUsername(device.id, changed.isEmpty ? null : changed));
    }
  }

  @override
  Widget build(BuildContext context) {
    final ready = controller.status.online && !controller.busy;
    return ListView(padding: const EdgeInsets.all(20), children: [
      if (idConnect != null) ...[idConnect!, const SizedBox(height: 12)],
      WakePanel(controller: controller),
      Row(children: [
        Expanded(
            child: Text('私有网设备',
                style: Theme.of(context).textTheme.headlineSmall)),
        IconButton(
            tooltip: '刷新设备',
            onPressed: controller.busy ? null : controller.refresh,
            icon: const Icon(Icons.refresh)),
      ]),
      if (controller.status.paired)
        Card(
            child:
                Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          SwitchListTile(
              title: const Text('允许被 DirectLink 同网控制'),
              subtitle: Text(controller.status.managed
                  ? '后台服务托管 · 关闭窗口后仍可接受连接。'
                  : '开启后，同网设备可请求 RustDesk 连接。'),
              value: controller.status.controlled,
              onChanged: ready
                  ? (enabled) async {
                      if (enabled ||
                          await confirm(context, '撤销本机受控？',
                              '仅拒绝新连接。现有会话会持续到断开。', '撤销受控')) {
                        await controller.setControlled(enabled);
                      }
                    }
                  : null),
          Padding(
              padding: const EdgeInsets.symmetric(horizontal: 12),
              child: TextButton(
                  onPressed: ready
                      ? () async {
                          if (await confirm(context, '强制断开现有会话？',
                              '重启隧道将断开本机所有 DirectLink 会话。', '重启隧道')) {
                            await controller.forceDisconnect();
                          }
                        }
                      : null,
                  child: const Text('强制断开现有会话'))),
        ])),
      const SizedBox(height: 12),
      if (controller.status.phase == 'loading' && controller.error == null)
        const LinearProgressIndicator()
      else if (controller.devices.isEmpty)
        ListTile(
            leading: const Icon(Icons.devices_other),
            title: Text(controller.status.paired ? '还没有在线设备' : '尚未加入私有网络'),
            subtitle: controller.status.managed && !controller.status.paired
                ? const Text('后台服务托管')
                : null,
            trailing: TextButton(
                onPressed: () => controller.select(DirectLinkSection.pairing),
                child: const Text('前往配对'))),
      for (final device in controller.devices)
        Card(
            child: ListTile(
                key: ValueKey(device.id),
                onTap: ready && device.path.usable
                    ? () => controller.run(() async {
                          final alias =
                              await controller.api.sessionAlias(device.id);
                          if (context.mounted) openSession(alias, device.name);
                        }, failure: '设备暂不可达，请刷新后重试。')
                    : null,
                leading: Tooltip(
                    message: device.os, child: Icon(_osIcon(device.os))),
                title: Text(device.name,
                    maxLines: 1, overflow: TextOverflow.ellipsis),
                subtitle: Wrap(
                    spacing: 8,
                    runSpacing: 4,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      DecoratedBox(
                          decoration: BoxDecoration(
                              color: Theme.of(context)
                                  .colorScheme
                                  .secondaryContainer,
                              borderRadius: BorderRadius.circular(6)),
                          child: Padding(
                              padding: const EdgeInsets.symmetric(
                                  horizontal: 6, vertical: 1),
                              child: Text(device.path.label))),
                      Text([
                        device.os,
                        if (device.path.summary.isNotEmpty) device.path.summary
                      ].join(' · ')),
                    ]),
                trailing: Row(mainAxisSize: MainAxisSize.min, children: [
                  IconButton(
                      tooltip: '打开 SSH',
                      onPressed: ready && device.path.usable
                          ? () => controller.run(
                              () => controller.api.openSsh(device.id),
                              failure: '无法启动 SSH，请检查本机客户端和对端服务。')
                          : null,
                      icon: const Icon(Icons.terminal)),
                  IconButton(
                      tooltip: '编辑 SSH 用户名',
                      onPressed: ready ? () => editUser(context, device) : null,
                      icon: const Icon(Icons.manage_accounts_outlined)),
                ]))),
      if (controller.status.online) TrustPanel(controller: controller),
    ]);
  }
}

IconData _osIcon(String os) {
  final value = os.toLowerCase();
  if (value.contains('windows')) return Icons.window;
  if (value.contains('mac') || value.contains('darwin')) {
    return Icons.laptop_mac;
  }
  if (value.contains('linux')) return Icons.computer;
  return Icons.devices_other;
}
