import 'dart:async';

import 'package:flutter/material.dart';
import 'backend.dart';
import 'lan_files.dart';
import 'models.dart';
import 'screen_chooser.dart';

/// The interactive Rust worker owns the connection across page changes.
class LanScreenPage extends StatefulWidget {
  const LanScreenPage({super.key, required this.api});
  final DirectLinkBackend api;

  @override
  State<LanScreenPage> createState() => _LanScreenPageState();
}

class _LanScreenPageState extends State<LanScreenPage> {
  Json _state = const {};
  Timer? _timer;
  bool _busy = false;
  bool _reading = false;
  int _revision = 0;
  String? _error;

  @override
  void initState() {
    super.initState();
    unawaited(_read());
    _timer = Timer.periodic(const Duration(milliseconds: 500), (_) => _read());
  }

  Future<void> _read() async {
    if (!mounted || _reading || _busy) return;
    _reading = true;
    final revision = _revision;
    try {
      final next = await widget.api.lanScreen('status');
      if (mounted && revision == _revision) {
        setState(() {
          _state = next;
        });
      }
    } catch (_) {
      if (mounted && revision == _revision) {
        setState(() {
          _state = const {};
          _error = '无法读取局域网跨屏状态，请检查是否已打开另一个 DirectDesk 窗口。';
        });
      }
    } finally {
      _reading = false;
    }
  }

  Future<void> _act(String action, [Json fields = const {}]) async {
    if (_busy || !mounted) return;
    _revision++;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final next = await widget.api.lanScreen(action, fields);
      if (mounted) setState(() => _state = next);
    } catch (_) {
      if (mounted) {
        setState(() => _error = switch (action) {
              'forget' => '请解锁系统凭据库并重试解除配对。',
              'accept_files' => '请检查目录权限和同名文件，或重新选择接收位置。',
              'login' => '登录启动项保存失败，请检查系统权限。',
              'pair' || 'confirm' => '请求已失效，请重新搜索并核对两台设备。',
              _ => '更改未生效，请检查系统权限后重试。',
            });
      }
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _choose(String name,
      {String? device, ScreenEdge? current}) async {
    final edge = await showDialog<ScreenEdge>(
      context: context,
      builder: (_) => _LayoutDialog(name: name, current: current),
    );
    if (!mounted || edge == null) return;
    if (device != null) {
      await _act('pair', {'device': device, 'edge': edge.name});
    } else if (_state['peer'] == name && current != edge) {
      await _act('direction', {'edge': edge.name});
    }
  }

  Future<void> _forget(String name) async {
    final yes = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
              title: const Text('解除跨屏配对？'),
              content: Text('将立即断开与 $name 的鼠标连接，删除本机的跨屏身份并取消登录启动。下次需要两端重新确认。'),
              actions: [
                TextButton(
                    onPressed: () => Navigator.pop(context),
                    child: const Text('取消')),
                FilledButton(
                    onPressed: () => Navigator.pop(context, true),
                    child: const Text('确认解除')),
              ],
            ));
    if (yes == true && _state['peer'] == name) await _act('forget');
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final enabled = _state['enabled'] == true;
    final peer = _state['peer'] as String?;
    final edge = _edge(_state['edge']);
    final name = _state['local'] as String?;
    final pending = _state['pending'] as Json?;
    final phase = _state['phase'];
    final online = phase == 'online';
    final message = _error ?? _issue(_state['issue']);
    final nearby = (_state['nearby'] as List? ?? const []).cast<Json>();
    return ListView(
        padding: const EdgeInsets.fromLTRB(22, 22, 22, 32),
        children: [
          Text('局域网跨屏',
              style: theme.textTheme.headlineSmall
                  ?.copyWith(fontWeight: FontWeight.w600)),
          const SizedBox(height: 6),
          Text('用一只鼠标操作身边的两台电脑，无需打开远程桌面。',
              style: theme.textTheme.bodyMedium
                  ?.copyWith(color: theme.colorScheme.onSurfaceVariant)),
          const SizedBox(height: 14),
          Card(
              child: SwitchListTile(
            title: const Text('启用局域网跨屏'),
            subtitle:
                Text(name == null ? '两台电脑接入同一局域网后，分别打开此开关。' : '本机  $name'),
            value: enabled,
            onChanged: _busy || _state.isEmpty
                ? null
                : (on) => _act('enable', {'enabled': on}),
          )),
          if (message != null)
            Card(
                child: ListTile(
              leading: Icon(Icons.info_outline, color: theme.colorScheme.error),
              title: Text(message),
              trailing: TextButton(
                  onPressed: _busy
                      ? null
                      : () {
                          if (enabled) {
                            _act('retry');
                          } else {
                            setState(() => _error = null);
                            _read();
                          }
                        },
                  child: const Text('重试')),
            )),
          if (pending != null)
            _Approval(
              key: ValueKey(pending['ticket']),
              pending: pending,
              busy: _busy,
              decide: (approve, login) => _act('confirm', {
                'ticket': pending['ticket'],
                'accept': approve,
                'login': login
              }),
            )
          else if (peer != null) ...[
            Card(
                child: Padding(
                    padding: const EdgeInsets.all(16),
                    child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Row(children: [
                            const Icon(Icons.desktop_windows_outlined),
                            const SizedBox(width: 10),
                            Expanded(
                                child: Text(peer,
                                    style: theme.textTheme.titleMedium)),
                            Icon(Icons.circle,
                                size: 9,
                                color: online
                                    ? const Color(0xff16a278)
                                    : theme.colorScheme.outline),
                            const SizedBox(width: 6),
                            Text(online
                                ? (_state['active'] == true ? '正在跨屏' : '已连接')
                                : enabled
                                    ? '待连接'
                                    : '已暂停'),
                          ]),
                          const SizedBox(height: 12),
                          Text(edge == null
                              ? '本机接收对方的鼠标操作。'
                              : '鼠标从本机${edge.label}边缘跨到对方屏幕。'),
                          const SizedBox(height: 6),
                          Text(
                              online
                                  ? (edge == null
                                      ? '可随时关闭跨屏或解除配对。'
                                      : '停留约 180 毫秒跨屏，沿相邻边移回。窗口最小化后仍可使用。')
                                  : _phase(phase),
                              style: theme.textTheme.bodyMedium?.copyWith(
                                  color: theme.colorScheme.onSurfaceVariant)),
                          const Divider(height: 26),
                          Wrap(spacing: 10, children: [
                            if (edge != null)
                              OutlinedButton.icon(
                                  onPressed: _busy
                                      ? null
                                      : () => _choose(peer, current: edge),
                                  icon: Icon(edge.icon, size: 18),
                                  label: const Text('更改屏幕位置')),
                            TextButton(
                                onPressed: _busy ? null : () => _forget(peer),
                                style: TextButton.styleFrom(
                                    foregroundColor: theme.colorScheme.error),
                                child: const Text('解除配对')),
                          ]),
                        ]))),
            if (online) LanFiles(api: widget.api, view: _state, act: _act),
            Card(
                child: SwitchListTile(
              title: const Text('登录系统后自动连接'),
              subtitle: const Text('登录桌面时最小化启动 DirectDesk。两端都开启后，重启电脑也能自动恢复。'),
              value: _state['login'] == true,
              onChanged: !enabled || _busy
                  ? null
                  : (on) => _act('login', {'enabled': on}),
            )),
          ] else if (enabled) ...[
            const SizedBox(height: 12),
            Row(children: [
              Expanded(
                  child: Text('附近的电脑', style: theme.textTheme.titleMedium)),
              if (_state['discovery'] != null)
                Text('可发现 ${_state['discovery']} 秒'),
              TextButton.icon(
                onPressed: _busy || phase == 'connecting'
                    ? null
                    : () => _act('discover'),
                icon: const Icon(Icons.refresh, size: 18),
                label: const Text('重新搜索'),
              ),
            ]),
            if (nearby.isEmpty || phase != 'discovering')
              Card(
                  child: ListTile(
                      leading: const Icon(Icons.radar_outlined),
                      title: Text(_phase(phase))))
            else ...[
              const Text('在接有鼠标的这台电脑上，选择另一台电脑。'),
              for (final device in nearby)
                Card(
                    key: ValueKey(device['id']),
                    child: ListTile(
                      leading: const Icon(Icons.computer),
                      title: Text(device['name']),
                      trailing: FilledButton(
                          onPressed: _busy
                              ? null
                              : () =>
                                  _choose(device['name'], device: device['id']),
                          child: const Text('连接此电脑')),
                    )),
            ],
            const SizedBox(height: 10),
            const Text('两台电脑都需开启跨屏并允许本地网络访问。访客 Wi-Fi 或路由器的设备隔离可能阻止发现。'),
          ] else if (name != null && _state['issue'] == 'storage')
            TextButton(
                onPressed: _busy ? null : () => _act('forget'),
                child: const Text('重试解除配对')),
        ]);
  }
}

ScreenEdge? _edge(Object? raw) =>
    ScreenEdge.values.where((edge) => edge.name == raw).firstOrNull;

String _phase(Object? phase) => switch (phase) {
      'starting' => '正在读取本机跨屏身份…',
      'idle' => '发现时间已结束。请在两端点「重新搜索」。',
      'connecting' => '正在验证对方身份…',
      'network' => '请连接可互相访问的局域网，支持 Wi-Fi 和有线网络。',
      'port' => '局域网端口暂不可用，请检查本机防火墙及端口占用。',
      'discovering' => '正在搜索，请在另一台电脑上启用局域网跨屏。',
      'authorizing' => '正在等待桌面开放鼠标权限，请查看系统提示。',
      'policy' => '当前访问权限已禁用鼠标操作，请检查安全设置。',
      'locked' => '桌面已锁定，解锁后自动恢复。',
      'off' => '打开上方开关即可重新连接。',
      'paused' => '请检查鼠标权限后重试。',
      _ => '等待对方上线，同一局域网内将自动重连。',
    };

String? _issue(Object? value) => switch (value) {
      'keyring' => '请解锁系统凭据库，跨屏将自动重试。',
      'storage' => '保存失败，请检查本机配置目录和系统凭据库。',
      'login' => '配对已完成，请在本机重新打开登录启动开关。',
      'expired' => '核对码已过期，请重新连接。',
      'declined' => '已取消本次配对。',
      'connect' => '未能完成连接，请检查对方是否仍在搜索或已取消。',
      'busy' => '鼠标正在使用中，请先关闭远控工具栏中的跨屏。',
      'input' => '请检查鼠标权限。macOS 需允许辅助功能，Wayland 需系统授权。',
      _ => null,
    };

class _Approval extends StatefulWidget {
  const _Approval(
      {super.key,
      required this.pending,
      required this.busy,
      required this.decide});
  final Json pending;
  final bool busy;
  final void Function(bool, bool) decide;
  @override
  State<_Approval> createState() => _ApprovalState();
}

class _ApprovalState extends State<_Approval> {
  bool _login = true;
  @override
  Widget build(BuildContext context) {
    final info = widget.pending;
    final approved = info['approved'] == true;
    final edge = _edge(info['edge']);
    final theme = Theme.of(context);
    return Card(
        child: Padding(
            padding: const EdgeInsets.all(18),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text('与 ${info['name']} 核对配对码',
                    style: theme.textTheme.titleMedium),
                const SizedBox(height: 10),
                Text(edge == null
                    ? '确认后，对方的鼠标可以在本机移动、点击和拖动。仅授权身边可信的电脑。'
                    : '本机鼠标将控制${edge.label}的电脑。请核对两块屏幕上的数字。'),
                Padding(
                    padding: const EdgeInsets.symmetric(vertical: 14),
                    child: FittedBox(
                        child: Text(info['code'],
                            style: theme.textTheme.headlineMedium?.copyWith(
                                letterSpacing: 3,
                                fontWeight: FontWeight.w600)))),
                Text('两端确认后记住此次授权 · 剩余 ${info['seconds']} 秒'),
                CheckboxListTile(
                    value: _login,
                    onChanged: approved || widget.busy
                        ? null
                        : (v) => setState(() => _login = v == true),
                    contentPadding: EdgeInsets.zero,
                    controlAffinity: ListTileControlAffinity.leading,
                    title: const Text('登录系统后自动连接')),
                Wrap(
                    spacing: 12,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      if (approved)
                        const Text('等待对方确认…')
                      else
                        FilledButton(
                            onPressed: widget.busy
                                ? null
                                : () => widget.decide(true, _login),
                            child:
                                Text(edge == null ? '数字一致，允许控制' : '数字一致，确认配对')),
                      TextButton(
                          onPressed: widget.busy
                              ? null
                              : () => widget.decide(false, false),
                          child: const Text('取消配对')),
                    ])
              ],
            )));
  }
}

class _LayoutDialog extends StatefulWidget {
  const _LayoutDialog({required this.name, this.current});
  final String name;
  final ScreenEdge? current;
  @override
  State<_LayoutDialog> createState() => _LayoutDialogState();
}

class _LayoutDialogState extends State<_LayoutDialog> {
  late ScreenEdge _edge = widget.current ?? ScreenEdge.right;
  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    Widget pick(ScreenEdge edge) {
      final active = _edge == edge;
      return Semantics(
          selected: active,
          child: OutlinedButton.icon(
            style: OutlinedButton.styleFrom(
              foregroundColor: active ? colors.onPrimary : colors.onSurface,
              backgroundColor: active ? colors.primary : null,
              minimumSize: const Size(94, 42),
            ),
            icon: Icon(edge.icon, size: 17),
            label: Text(edge.label),
            onPressed: () => setState(() => _edge = edge),
          ));
    }

    return AlertDialog(
        title: const Text('另一台电脑放在哪里？'),
        content: SingleChildScrollView(
            child: Column(mainAxisSize: MainAxisSize.min, children: [
          Text(widget.name),
          const SizedBox(height: 18),
          pick(ScreenEdge.top),
          const SizedBox(height: 10),
          FittedBox(
              child: Row(mainAxisSize: MainAxisSize.min, children: [
            pick(ScreenEdge.left),
            const SizedBox(
                width: 96,
                child: Column(children: [
                  Icon(Icons.desktop_windows_outlined, size: 40),
                  Text('本机')
                ])),
            pick(ScreenEdge.right),
          ])),
          const SizedBox(height: 10),
          pick(ScreenEdge.bottom),
        ])),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(context), child: const Text('取消')),
          FilledButton(
              onPressed: () => Navigator.pop(context, _edge),
              child: Text(widget.current == null ? '请求配对' : '保存位置')),
        ]);
  }
}
