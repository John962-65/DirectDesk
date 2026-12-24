import 'package:flutter/material.dart';
import 'package:url_launcher/url_launcher.dart';

import 'controller.dart';
import 'models.dart';
import 'trust_panel.dart';

class SettingsPage extends StatelessWidget {
  final DirectLinkController controller;
  final VoidCallback? openSettings;
  const SettingsPage({super.key, required this.controller, this.openSettings});

  @override
  Widget build(BuildContext context) {
    final c = controller;
    Widget item(
            IconData icon, String title, String summary, VoidCallback onTap) =>
        ListTile(
          leading: Icon(icon, color: Theme.of(context).colorScheme.primary),
          title: Text(title),
          subtitle: Text(summary),
          trailing: const Icon(Icons.chevron_right),
          onTap: onTap,
        );
    return ListView(padding: const EdgeInsets.all(22), children: [
      Text('连接设置', style: Theme.of(context).textTheme.titleLarge),
      const SizedBox(height: 12),
      Card(
          child: Column(children: [
        item(Icons.shield_outlined, '安全与访问', '访问密码、私网受控和设备信任',
            () => c.select(DirectLinkSection.access)),
        item(
            Icons.qr_code_rounded,
            '配对与网络',
            c.status.paired ? '查看配对码或切换网络' : '创建或加入私有网络',
            () => c.select(DirectLinkSection.pairing)),
        if (openSettings != null)
          item(Icons.tune, '常规与显示', '语言、主题、画面和服务设置', openSettings!),
      ])),
      const SizedBox(height: 18),
      Text('高级', style: Theme.of(context).textTheme.titleMedium),
      const SizedBox(height: 4),
      Card(
          child: Column(children: [
        item(Icons.speed_outlined, '代理与加速', '代理协同、信令、局域网发现和打洞',
            () => c.select(DirectLinkSection.acceleration)),
        item(Icons.network_check_outlined, '网络诊断', '检查链路和导出脱敏报告',
            () => c.select(DirectLinkSection.diagnostics)),
      ])),
      Align(
          alignment: Alignment.centerLeft,
          child: TextButton.icon(
            onPressed: () => launchUrl(Uri.https('github.com',
                '/John962-65/DirectDesk/tree/${const String.fromEnvironment('DIRECTDESK_REVISION', defaultValue: 'main')}')),
            icon: const Icon(Icons.code, size: 18),
            label: const Text('项目源码'),
          )),
    ]);
  }
}

class AccessPage extends StatelessWidget {
  final DirectLinkController controller;
  final Widget? permissions;
  final VoidCallback? openSecurity;
  final bool outgoingOnly;

  const AccessPage(
      {super.key,
      required this.controller,
      required this.outgoingOnly,
      this.openSecurity,
      this.permissions});

  Future<bool> _confirm(BuildContext context, String title, String message,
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

  @override
  Widget build(BuildContext context) {
    final c = controller;
    final ready = c.status.online && !c.busy;
    return ListView(
        padding: const EdgeInsets.fromLTRB(22, 4, 22, 24),
        children: [
          Text('安全与访问', style: Theme.of(context).textTheme.titleLarge),
          const SizedBox(height: 10),
          if (openSecurity != null)
            Card(
                child: ListTile(
              leading: const Icon(Icons.password),
              title: const Text('ID 访问与密码'),
              subtitle: const Text('设置密码、点击确认和远控权限'),
              onTap: openSecurity,
              trailing: const Icon(Icons.chevron_right),
            )),
          if (!c.status.paired)
            Card(
                child: ListTile(
              title: const Text('私网访问'),
              subtitle: const Text('配对后可单独管理同网设备的访问权限。'),
              trailing: TextButton(
                  onPressed: () => c.select(DirectLinkSection.pairing),
                  child: const Text('前往配对')),
            ))
          else if (!outgoingOnly) ...[
            Card(
                child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                  SwitchListTile(
                    title: const Text('允许被 DirectLink 同网控制'),
                    subtitle: const Text('仅影响私网请求。ID 访问由上方的安全设置管理。'),
                    value: c.status.controlled,
                    onChanged: ready
                        ? (enabled) async {
                            if (enabled ||
                                await _confirm(context, '撤销本机受控？',
                                    '仅拒绝新连接。现有会话会持续到断开。', '撤销受控')) {
                              await c.setControlled(enabled);
                            }
                          }
                        : null,
                  ),
                  Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 12),
                      child: TextButton(
                        onPressed: ready
                            ? () async {
                                if (await _confirm(context, '强制断开现有会话？',
                                    '重启隧道将断开本机所有 DirectLink 会话。', '重启隧道')) {
                                  await c.forceDisconnect();
                                }
                              }
                            : null,
                        child: const Text('强制断开现有会话'),
                      )),
                ])),
            if (c.status.online) TrustPanel(controller: c),
          ],
          if (permissions != null) permissions!,
        ]);
  }
}
