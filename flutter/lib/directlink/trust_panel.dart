import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'controller.dart';

class TrustPanel extends StatelessWidget {
  final DirectLinkController controller;
  const TrustPanel({super.key, required this.controller});

  Future<bool> _confirm(BuildContext context, String title, String body,
          String action) async =>
      await showDialog<bool>(
          context: context,
          builder: (c) =>
              AlertDialog(title: Text(title), content: Text(body), actions: [
                TextButton(
                    onPressed: () => Navigator.pop(c, false),
                    child: const Text('取消')),
                FilledButton(
                    onPressed: () => Navigator.pop(c, true),
                    child: Text(action))
              ])) ??
      false;

  Future<void> _enroll(BuildContext context, String peer, String name) async {
    var key = '';
    final result = await showDialog<String>(
        context: context,
        builder: (c) => AlertDialog(
                title: Text('信任 $name？'),
                content: TextField(
                  autofocus: true,
                  maxLength: 43,
                  decoration: const InputDecoration(
                      labelText: '对方的设备公钥',
                      helperText: '请从对方设备的信任面板核对并复制完整公钥。'),
                  onChanged: (v) => key = v.trim(),
                ),
                actions: [
                  TextButton(
                      onPressed: () => Navigator.pop(c),
                      child: const Text('取消')),
                  FilledButton(
                      onPressed: () => Navigator.pop(c, key),
                      child: const Text('登记公钥'))
                ]));
    if (result != null) {
      await controller.run(() => controller.api.trustDevice(peer, result),
          failure: '登记失败，请核对设备和完整公钥。');
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = controller;
    final ready = c.status.online && !c.busy && c.trustLoaded;
    final names = {for (final d in c.devices) d.id: d.name};
    return Card(
        child: ExpansionTile(
            title: const Text('同网设备信任'),
            subtitle: Text(c.trustEnabled ? '已开启 · 仅已登记设备可免密' : '原生确认或密码'),
            children: [
          SwitchListTile(
              title: const Text('允许已信任设备免密控制'),
              value: c.trustEnabled,
              onChanged: !ready
                  ? null
                  : (enabled) async {
                      if (!enabled ||
                          await _confirm(
                              context,
                              '开启免密控制？',
                              '开启本机受控后，持有已登记私钥的设备可以直接进入桌面，包括锁屏时。关闭或撤销只影响新连接。',
                              '开启免密')) {
                        await c.run(() => c.api.setTrustMode(enabled));
                      }
                    }),
          ListTile(
              leading: const Icon(Icons.key),
              title: const Text('查看本机设备公钥'),
              onTap: !ready
                  ? null
                  : () async {
                      String? key;
                      if (!await c.run(() async {
                            key = await c.api.deviceKey();
                          }) ||
                          !context.mounted ||
                          key == null) {
                        return;
                      }
                      await showDialog<void>(
                          context: context,
                          builder: (dialog) => AlertDialog(
                                  title: const Text('本机设备公钥'),
                                  content: SelectableText(key!),
                                  actions: [
                                    TextButton(
                                        onPressed: () => Navigator.pop(dialog),
                                        child: const Text('关闭')),
                                    FilledButton(
                                        onPressed: () async {
                                          await Clipboard.setData(
                                              ClipboardData(text: key!));
                                          if (dialog.mounted) {
                                            Navigator.pop(dialog);
                                          }
                                        },
                                        child: const Text('复制公钥'))
                                  ]));
                    }),
          for (final id in c.trustedDevices)
            ListTile(
                leading: const Icon(Icons.verified_user_outlined),
                title: Text(names[id] ?? id),
                trailing: TextButton(
                    onPressed: !ready
                        ? null
                        : () async {
                            if (await _confirm(context, '撤销设备信任？',
                                '此设备的新连接将恢复原生认证。现有连接可用「强制断开现有会话」结束。', '撤销信任')) {
                              await c.run(() => c.api.revokeTrust(id));
                            }
                          },
                    child: const Text('撤销信任'))),
          if (c.trustEnabled)
            for (final d
                in c.devices.where((d) => !c.trustedDevices.contains(d.id)))
              ListTile(
                  title: Text(d.name),
                  trailing: TextButton(
                      onPressed:
                          ready ? () => _enroll(context, d.id, d.name) : null,
                      child: const Text('登记设备'))),
        ]));
  }
}
