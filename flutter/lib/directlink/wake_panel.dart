import 'package:flutter/material.dart';

import 'controller.dart';
import 'models.dart';

class WakePanel extends StatelessWidget {
  final DirectLinkController controller;
  final bool expanded;
  const WakePanel({super.key, required this.controller, this.expanded = false});

  static Future<void> via(BuildContext context, DirectLinkController controller,
      DirectLinkDevice device) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (dialog) => AlertDialog(
        title: Text('通过 ${device.name} 唤醒？'),
        content: const Text('助手将向预先登记的目标网卡发送唤醒包。'),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(dialog), child: const Text('取消')),
          FilledButton(
              onPressed: () => Navigator.pop(dialog, true),
              child: const Text('发送唤醒包')),
        ],
      ),
    );
    if (ok != true || !context.mounted) return;
    await _send(context, controller, () => controller.api.wakeVia(device.id));
  }

  Future<void> _configure(BuildContext context,
      [DirectLinkDevice? device]) async {
    final result = await showDialog<(String, String)>(
      context: context,
      builder: (_) => _TargetDialog(device),
    );
    if (result == null || !context.mounted) return;
    if (device != null) {
      await controller.run(
        () => controller.api.allowWake(device.id, result.$2, result.$1),
        failure: '登记失败，请检查公钥和目标网卡地址。',
      );
    } else {
      await _send(
          context, controller, () => controller.api.wakeLocal(result.$1));
    }
  }

  static Future<void> _send(BuildContext context,
      DirectLinkController controller, Future<void> Function() send) async {
    final ok = await controller.run(send, failure: '唤醒包发送失败，请检查局域网、授权或稍后重试。');
    if (!context.mounted || !ok) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(const SnackBar(content: Text('已发送唤醒包，请等待目标设备上线。')));
  }

  @override
  Widget build(BuildContext context) {
    final c = controller;
    final authorized = c.wakeControllers;
    final names = {for (final d in c.devices) d.id: d.name};
    return Card(
      child: ExpansionTile(
        initiallyExpanded: expanded,
        leading: const Icon(Icons.power_settings_new),
        title: const Text('远程开机'),
        childrenPadding: const EdgeInsets.fromLTRB(16, 0, 16, 12),
        expandedCrossAxisAlignment: CrossAxisAlignment.start,
        children: [
          const Text('目标电脑需接通电源，并在固件和有线网卡中开启 Wake-on-LAN。'),
          ListTile(
            contentPadding: EdgeInsets.zero,
            title: const Text('唤醒本地局域网电脑'),
            trailing: const Icon(Icons.chevron_right),
            onTap: c.busy ? null : () => _configure(context),
          ),
          if (c.status.paired && c.trustLoaded) ...[
            const Divider(),
            const Text(
                '跨网唤醒需要目标电脑所在局域网有一台在线助手。先在助手上登记发起设备的公钥和目标 MAC，再从发起设备选择助手发送。'),
            for (final device in c.devices)
              ListTile(
                contentPadding: EdgeInsets.zero,
                title: Text(device.name),
                subtitle: Wrap(spacing: 8, children: [
                  TextButton.icon(
                    onPressed: c.busy || !device.path.usable
                        ? null
                        : () => via(context, c, device),
                    icon: const Icon(Icons.bolt),
                    label: const Text('通过此助手唤醒'),
                  ),
                  if (!authorized.contains(device.id))
                    TextButton(
                      onPressed:
                          c.busy ? null : () => _configure(context, device),
                      child: const Text('允许它请求本机代发'),
                    ),
                ]),
              ),
            for (final id in authorized)
              ListTile(
                contentPadding: EdgeInsets.zero,
                title: Text(names[id] ?? '已授权的离线设备'),
                subtitle:
                    Text(id, maxLines: 1, overflow: TextOverflow.ellipsis),
                trailing: TextButton(
                  onPressed:
                      c.busy ? null : () => c.run(() => c.api.revokeWake(id)),
                  child: const Text('撤销代发'),
                ),
              ),
          ],
        ],
      ),
    );
  }
}

class _TargetDialog extends StatefulWidget {
  final DirectLinkDevice? device;
  const _TargetDialog(this.device);

  @override
  State<_TargetDialog> createState() => _TargetDialogState();
}

class _TargetDialogState extends State<_TargetDialog> {
  final _form = GlobalKey<FormState>();
  String _mac = '', _key = '';

  String? _validateMac(String? raw) {
    final mac = (raw ?? '').trim();
    final digits = mac.replaceAll(RegExp('[:-]'), '');
    final valid = RegExp(
        r'^(?:[a-fA-F0-9]{12}|[a-fA-F0-9]{2}([:-])[a-fA-F0-9]{2}(?:\1[a-fA-F0-9]{2}){4})$');
    if (!valid.hasMatch(mac) ||
        digits == '000000000000' ||
        int.parse(digits.substring(0, 2), radix: 16).isOdd) {
      return '请输入有效的单播 MAC 地址';
    }
    return null;
  }

  @override
  Widget build(BuildContext context) {
    final device = widget.device;
    return AlertDialog(
      title: Text(device == null ? '唤醒局域网电脑' : '允许 ${device.name} 请求唤醒'),
      content: SingleChildScrollView(
        child: Form(
          key: _form,
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            if (device != null) ...[
              const Text('请向发起设备核对公钥。该设备仅可请求唤醒此网卡，桌面登录仍按原有设置验证。'),
              const SizedBox(height: 16),
              TextFormField(
                decoration: const InputDecoration(labelText: '发起设备公钥'),
                autocorrect: false,
                enableSuggestions: false,
                validator: (v) =>
                    RegExp(r'^[A-Za-z0-9_-]{43}$').hasMatch(v?.trim() ?? '')
                        ? null
                        : '请核对设备公钥',
                onSaved: (v) => _key = v!.trim(),
              ),
            ],
            TextFormField(
              decoration: const InputDecoration(
                  labelText: '目标网卡 MAC 地址', hintText: 'XX:XX:XX:XX:XX:XX'),
              autocorrect: false,
              enableSuggestions: false,
              validator: _validateMac,
              onSaved: (v) => _mac = v!.trim(),
            ),
          ]),
        ),
      ),
      actions: [
        TextButton(
            onPressed: () => Navigator.pop(context), child: const Text('取消')),
        FilledButton(
          onPressed: () {
            if (!_form.currentState!.validate()) return;
            _form.currentState!.save();
            Navigator.pop(context, (_mac, _key));
          },
          child: Text(device == null ? '发送唤醒包' : '确认登记'),
        ),
      ],
    );
  }
}
