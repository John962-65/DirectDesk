import 'package:flutter/material.dart';

import 'controller.dart';
import 'models.dart';
import 'wake_panel.dart';

class DevicesPage extends StatelessWidget {
  final DirectLinkController controller;
  final Widget? idConnect, recent, notices;
  final bool hasContacts;
  final void Function(String alias, String name) openSession;

  const DevicesPage({
    super.key,
    required this.controller,
    required this.openSession,
    this.idConnect,
    this.recent,
    this.notices,
    this.hasContacts = false,
  });

  @override
  Widget build(BuildContext context) {
    final c = controller;
    final library = c.section == DirectLinkSection.library;
    final theme = Theme.of(context);
    final narrow = MediaQuery.sizeOf(context).width < 680;
    final visible = library ? c.devices : c.homeDevices;
    final wake = TextButton.icon(
      onPressed: () => c.select(DirectLinkSection.wake),
      icon: const Icon(Icons.power_settings_new, size: 17),
      label: const Text('远程开机'),
    );
    final pair = TextButton.icon(
      onPressed: () => c.select(DirectLinkSection.pairing),
      icon: const Icon(Icons.add_link, size: 18),
      label: const Text('前往配对'),
    );
    return ListView(
      padding: EdgeInsets.fromLTRB(narrow ? 14 : 24, 18, narrow ? 14 : 24, 24),
      children: [
        if (!library) ...[
          if (notices != null) notices!,
          if (idConnect != null) idConnect!,
          if (!c.status.paired)
            Wrap(alignment: WrapAlignment.end, spacing: 10, children: [
              if (c.status.phase == 'unpaired') pair,
              wake,
            ])
          else
            const SizedBox(height: 12),
        ],
        if (library || c.status.paired)
          Row(children: [
            Expanded(
              child: Text(library ? '我的设备' : '我的私网设备',
                  style: theme.textTheme.titleMedium
                      ?.copyWith(fontSize: 17, fontWeight: FontWeight.w600)),
            ),
            if (library && hasContacts)
              TextButton.icon(
                onPressed: () => c.select(DirectLinkSection.contacts),
                icon: const Icon(Icons.contacts_outlined, size: 17),
                label: const Text('通讯录'),
              ),
            if (library || !narrow) wake,
            if (c.status.paired && library)
              IconButton(
                tooltip: '配对与网络',
                onPressed: () => c.select(DirectLinkSection.pairing),
                icon: const Icon(Icons.add_link),
              ),
            if (c.status.paired)
              IconButton(
                tooltip: '刷新设备',
                onPressed: c.busy ? null : c.refresh,
                icon: const Icon(Icons.refresh_rounded, size: 20),
              ),
          ]),
        if (c.status.phase == 'loading' && c.error == null)
          const LinearProgressIndicator()
        else if ((library || c.status.paired) && c.devices.isEmpty)
          Card(
              child: ListTile(
            leading: const Icon(Icons.devices_other_outlined),
            title: Text(c.status.paired ? '还没有在线设备' : '尚未加入私有网络'),
            subtitle: c.status.paired ? null : const Text('配对后可在这里一键连接自己的电脑。'),
            trailing: pair,
          )),
        for (final device in visible)
          _DeviceCard(
              key: ValueKey(device.id),
              device: device,
              controller: c,
              openSession: openSession),
        if (!library && c.devices.length > visible.length)
          Align(
              alignment: Alignment.centerRight,
              child: TextButton(
                onPressed: () => c.select(DirectLinkSection.library),
                child: Text('查看全部 ${c.devices.length} 台设备'),
              )),
        if (!library && recent != null) recent!,
      ],
    );
  }
}

enum _Action { ssh, editUser, wakeVia }

class _DeviceCard extends StatelessWidget {
  final DirectLinkController controller;
  final DirectLinkDevice device;
  final void Function(String alias, String name) openSession;
  const _DeviceCard(
      {super.key,
      required this.controller,
      required this.device,
      required this.openSession});

  bool get ready => controller.status.online && !controller.busy;
  bool get reachable => ready && device.path.usable;

  Future<void> _editUser(BuildContext context) async {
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
    if (changed != null && context.mounted) {
      await controller.run(() => controller.api
          .setSshUsername(device.id, changed.isEmpty ? null : changed));
    }
  }

  List<PopupMenuEntry<_Action>> _actions(BuildContext context) => [
        PopupMenuItem(
            value: _Action.ssh,
            enabled: reachable,
            child: const Text('打开 SSH')),
        PopupMenuItem(
            value: _Action.editUser,
            enabled: ready,
            child: const Text('编辑 SSH 用户名')),
        const PopupMenuDivider(),
        PopupMenuItem(
            value: _Action.wakeVia,
            enabled: reachable,
            child: const Text('通过此助手唤醒')),
      ];

  Future<void> _invoke(BuildContext context, _Action action) async {
    // A context menu can outlive the route or device it was opened on.
    if (!context.mounted || !ready) return;
    final available =
        controller.devices.any((d) => d.id == device.id && d.path.usable);
    if (action != _Action.editUser && !available) return;
    switch (action) {
      case _Action.ssh:
        await controller.run(() => controller.api.openSsh(device.id),
            failure: '无法启动 SSH，请检查本机客户端和对端服务。');
      case _Action.editUser:
        await _editUser(context);
      case _Action.wakeVia:
        await WakePanel.via(context, controller, device);
    }
  }

  Future<void> _rightClick(BuildContext context, Offset location) async {
    final overlay =
        Overlay.of(context).context.findRenderObject()! as RenderBox;
    final position = RelativeRect.fromRect(
        overlay.globalToLocal(location) & Size.zero,
        Offset.zero & overlay.size);
    final action = await showMenu<_Action>(
        context: context, position: position, items: _actions(context));
    if (action != null && context.mounted) await _invoke(context, action);
  }

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final path = device.path;
    final color = path.direct
        ? (colors.brightness == Brightness.dark
            ? const Color(0xff64dbba)
            : const Color(0xff087155))
        : path.usable
            ? colors.primary
            : colors.onSurfaceVariant;
    final compact = MediaQuery.sizeOf(context).width < 680;
    void connect() {
      controller.run(() async {
        final alias = await controller.api.sessionAlias(device.id);
        if (context.mounted) openSession(alias, device.name);
      }, failure: '设备暂不可达，请刷新后重试。');
    }

    return GestureDetector(
      onSecondaryTapDown:
          ready ? (event) => _rightClick(context, event.globalPosition) : null,
      child: Card(
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: reachable ? connect : null,
          child: Padding(
            padding: EdgeInsets.fromLTRB(compact ? 10 : 16, 13, 6, 13),
            child: Row(children: [
              if (!compact) ...[
                Tooltip(
                    message: device.os,
                    child: Container(
                      width: 42,
                      height: 42,
                      decoration: BoxDecoration(
                          color: colors.primary.withOpacity(0.08),
                          borderRadius: BorderRadius.circular(11)),
                      child: Icon(_osIcon(device.os),
                          color: colors.primary, size: 23),
                    )),
                const SizedBox(width: 14),
              ],
              Expanded(
                  child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                    Text(device.name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                            fontSize: 15,
                            color: colors.onSurface,
                            fontWeight: FontWeight.w600)),
                    const SizedBox(height: 5),
                    Wrap(
                        spacing: 8,
                        runSpacing: 4,
                        crossAxisAlignment: WrapCrossAlignment.center,
                        children: [
                          DecoratedBox(
                            decoration: BoxDecoration(
                                color: color.withOpacity(0.09),
                                borderRadius: BorderRadius.circular(5)),
                            child: Padding(
                                padding: const EdgeInsets.symmetric(
                                    horizontal: 6, vertical: 2),
                                child: Text(path.label,
                                    style: TextStyle(
                                        fontSize: 12,
                                        color: color,
                                        fontWeight: FontWeight.w500))),
                          ),
                          Text(
                              [
                                device.os,
                                if (path.summary.isNotEmpty) path.summary
                              ].join(' · '),
                              style: TextStyle(
                                  fontSize: 12,
                                  color: colors.onSurfaceVariant)),
                        ]),
                  ])),
              if (!compact)
                TextButton(
                    onPressed: reachable ? connect : null,
                    child: const Text('连接')),
              PopupMenuButton<_Action>(
                tooltip: '设备操作',
                enabled: ready,
                icon: const Icon(Icons.more_horiz),
                itemBuilder: _actions,
                onSelected: (action) => _invoke(context, action),
              ),
            ]),
          ),
        ),
      ),
    );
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
