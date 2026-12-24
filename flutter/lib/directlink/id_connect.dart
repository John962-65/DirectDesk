import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../common/formatter/id_formatter.dart';

/// Only device IDs belong here. Addresses, server overrides and private
/// DirectLink aliases have their own entry points.
String? deviceId(String input) {
  final digits = trimID(input);
  if (RegExp(r'^[0-9]{1,16}$').hasMatch(digits)) return digits;
  final custom = input.trim();
  if (RegExp(r'^[a-zA-Z][a-zA-Z0-9_-]{5,15}$').hasMatch(custom) &&
      !custom.toLowerCase().startsWith('directlink-')) {
    return custom;
  }
  return null;
}

Iterable<String> recentDeviceIds(Iterable<String> raw, String? local) sync* {
  final seen = {deviceId(local ?? '')?.toLowerCase()};
  for (final value in raw) {
    final id = deviceId(value);
    if (id != null && seen.add(id.toLowerCase())) yield id;
  }
}

/// History names are display metadata only. Keep the verified target visible
/// even if a peer supplied a misleading hostname or uses a shared nickname.
String? recentDeviceName(String id, String alias, String hostname) {
  for (final raw in [alias, hostname]) {
    final name = raw.trim();
    if (name.isEmpty ||
        name == '...' ||
        name.toLowerCase().contains('directlink-') ||
        name.contains(
            RegExp(r'[\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069@:/\\]')) ||
        name.contains(RegExp(r'\b(?:\d{1,3}\.){3}\d{1,3}\b')) ||
        trimID(name).toLowerCase() == id.toLowerCase()) {
      continue;
    }
    return name;
  }
  return null;
}

enum ConnectionAction {
  files('传输文件'),
  camera('查看摄像头'),
  terminal('终端'),
  tunnel('TCP 隧道'),
  approve('请求对方确认', approval: true),
  approveFiles('请求确认后传输文件', approval: true),
  approveCamera('请求确认后查看摄像头', approval: true),
  approveTerminal('请求确认后打开终端', approval: true),
  approveTunnel('请求确认后打开 TCP 隧道', approval: true);

  final String label;
  final bool approval;
  const ConnectionAction(this.label, {this.approval = false});
}

class IdConnect extends StatefulWidget {
  final String? localId;
  final Iterable<String> recentIds;
  final bool ready;
  final bool mobile;
  final Widget? access;
  final Future<void> Function(String, ConnectionAction)? onAction;
  final Future<void> Function(String)? onConnect;

  const IdConnect({
    super.key,
    required this.localId,
    this.recentIds = const [],
    this.mobile = false,
    this.access,
    this.onAction,
    required this.ready,
    required this.onConnect,
  });

  @override
  State<IdConnect> createState() => _IdConnectState();
}

class _IdConnectState extends State<IdConnect> {
  final _remote = TextEditingController();
  bool _opening = false;
  String? _error;

  @override
  void dispose() {
    _remote.dispose();
    super.dispose();
  }

  Future<void> _submit([ConnectionAction? action]) async {
    final open = widget.onConnect;
    if (open == null || _opening) return;
    final id = deviceId(_remote.text);
    if (id == null) {
      setState(() => _error = '请输入有效的设备 ID');
      return;
    }
    if (id.toLowerCase() == deviceId(widget.localId ?? '')?.toLowerCase()) {
      setState(() => _error = '这是本机 ID，请输入对方的 ID');
      return;
    }
    setState(() {
      _opening = true;
      _error = null;
    });
    try {
      if (action == null) {
        await open(id);
      } else {
        await widget.onAction?.call(id, action);
      }
    } catch (_) {
      if (mounted) setState(() => _error = '无法打开远程桌面，请重试');
    } finally {
      if (mounted) setState(() => _opening = false);
    }
  }

  Future<void> _copy(String id) async {
    var message = '已复制本机 ID';
    try {
      await Clipboard.setData(ClipboardData(text: id));
    } catch (_) {
      message = '复制失败，请手动选择本机 ID';
    }
    if (!mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(
          content: Text(message), duration: const Duration(seconds: 2)));
  }

  void _fill(String id) {
    final text = formatID(id);
    _remote.value = TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: text.length),
    );
    setState(() => _error = null);
  }

  Future<void> _paste() async {
    // Clear the previous target before requesting clipboard access. A denied
    // paste must never leave a different device ready to connect.
    _remote.clear();
    String? id;
    try {
      final data = await Clipboard.getData(Clipboard.kTextPlain);
      id = deviceId(data?.text ?? '');
    } catch (_) {
      // Clipboard access can be denied by the operating system.
    }
    if (!mounted || _opening || _remote.text.isNotEmpty) return;
    if (id == null) {
      setState(() => _error = '剪贴板中没有有效的设备 ID');
      return;
    }
    _fill(id);
  }

  Widget? _history(String? local) {
    // Read the existing local history. A private alias, address, or custom
    // server target must never be reinterpreted as an ID by this shortcut.
    final choices = recentDeviceIds(widget.recentIds, local).take(8);
    if (choices.isEmpty) return null;
    return PopupMenuButton<String>(
      tooltip: '最近连接',
      enabled: !_opening,
      icon: const Icon(Icons.history, semanticLabel: '最近连接'),
      itemBuilder: (context) => [
        for (final id in choices)
          PopupMenuItem(value: id, child: Text(formatID(id))),
      ],
      onSelected: (id) {
        if (!mounted || _opening || widget.onConnect == null) return;
        _fill(id);
        _submit();
      },
    );
  }

  Widget _identity(BuildContext context, String? id) {
    final colors = Theme.of(context).colorScheme;
    final identity = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Wrap(
            spacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Text('本机 ID',
                  style:
                      TextStyle(fontSize: 13, color: colors.onSurfaceVariant)),
              if (widget.ready)
                const Tooltip(
                    message: 'ID 服务已就绪',
                    child:
                        Icon(Icons.circle, size: 7, color: Color(0xff16a278)))
              else
                Text('服务未就绪', style: Theme.of(context).textTheme.bodySmall),
            ]),
        Row(children: [
          Flexible(
              child: SelectableText(id == null ? '正在获取…' : formatID(id),
                  style: TextStyle(
                      fontSize: 21,
                      fontWeight: FontWeight.w600,
                      color: colors.onSurface,
                      fontFeatures: const [FontFeature.tabularFigures()]))),
          IconButton(
              tooltip: '复制本机 ID',
              onPressed: id == null ? null : () => _copy(id),
              icon: const Icon(Icons.copy_outlined,
                  size: 17, semanticLabel: '复制本机 ID')),
        ]),
      ],
    );
    if (widget.access == null) return identity;
    return LayoutBuilder(builder: (context, size) {
      if (size.maxWidth < 470) {
        return Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [identity, const SizedBox(height: 8), widget.access!]);
      }
      return Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Expanded(child: identity),
        Container(
            width: 1,
            height: 55,
            color: colors.outlineVariant,
            margin: const EdgeInsets.symmetric(horizontal: 18)),
        Expanded(child: widget.access!),
      ]);
    });
  }

  @override
  Widget build(BuildContext context) {
    final id = deviceId(widget.localId ?? '');
    final theme = Theme.of(context);
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          if (widget.localId != null) _identity(context, id),
          if (widget.onConnect != null) ...[
            if (widget.localId != null) const SizedBox(height: 16),
            LayoutBuilder(builder: (context, size) {
              final history = _history(id);
              final narrow = size.maxWidth < 440;
              final field = TextField(
                controller: _remote,
                readOnly: _opening,
                autofocus: !widget.mobile,
                autocorrect: false,
                enableSuggestions: false,
                textInputAction: TextInputAction.go,
                keyboardType: TextInputType.visiblePassword,
                decoration: InputDecoration(
                  labelText: '输入对方 ID',
                  suffixIcon: Row(mainAxisSize: MainAxisSize.min, children: [
                    if (history != null) history,
                    IconButton(
                      tooltip: '粘贴设备 ID',
                      icon: const Icon(Icons.content_paste_outlined),
                      onPressed: _opening ? null : _paste,
                    ),
                  ]),
                  border: OutlineInputBorder(
                      borderRadius: BorderRadius.circular(9)),
                  enabledBorder: OutlineInputBorder(
                      borderRadius: BorderRadius.circular(9),
                      borderSide:
                          BorderSide(color: theme.colorScheme.outlineVariant)),
                  contentPadding:
                      const EdgeInsets.symmetric(horizontal: 14, vertical: 15),
                  errorText: _error,
                  errorMaxLines: 2,
                ),
                onChanged: (_) {
                  if (_error != null) setState(() => _error = null);
                },
                onSubmitted: (_) => _submit(),
              );
              final button = FilledButton(
                style: FilledButton.styleFrom(minimumSize: const Size(96, 46)),
                onPressed: _opening ? null : () => _submit(),
                child: Text(_opening ? '连接中…' : '连接'),
              );
              final action = Row(
                mainAxisSize: narrow ? MainAxisSize.max : MainAxisSize.min,
                children: [
                  if (narrow) Expanded(child: button) else button,
                  if (widget.onAction != null)
                    PopupMenuButton<ConnectionAction>(
                      tooltip: '更多连接方式',
                      enabled: !_opening,
                      icon: const Icon(Icons.keyboard_arrow_down),
                      onSelected: _submit,
                      itemBuilder: (ctx) => [
                        for (final action in ConnectionAction.values) ...[
                          if (action == ConnectionAction.approve)
                            const PopupMenuDivider(),
                          PopupMenuItem(
                              value: action, child: Text(action.label)),
                        ],
                      ],
                    ),
                ],
              );
              if (narrow) {
                return Column(
                    children: [field, const SizedBox(height: 12), action]);
              }
              return Row(children: [
                Expanded(child: field),
                const SizedBox(width: 12),
                action
              ]);
            }),
            const SizedBox(height: 8),
            Text(
                widget.mobile
                    ? '输入电脑的设备 ID，等待对方确认或输入密码。'
                    : 'ID 连接无需配对。双方使用同一 ID 服务，由对方确认或输入访问密码。',
                style: theme.textTheme.bodySmall),
          ],
        ]),
      ),
    );
  }
}

/// The secret is supplied by the native service. Do not populate a read-only
/// text controller or an accessibility label with a hidden password.
class TemporaryAccess extends StatefulWidget {
  final String? password;
  final String? reason;
  final VoidCallback onRefresh;
  final VoidCallback? onSettings;
  const TemporaryAccess(
      {super.key,
      required this.password,
      required this.onRefresh,
      this.onSettings,
      this.reason});

  @override
  State<TemporaryAccess> createState() => _TemporaryAccessState();
}

class _TemporaryAccessState extends State<TemporaryAccess>
    with WidgetsBindingObserver {
  Timer? _timer;
  bool get _visible => _timer != null;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void dispose() {
    _timer?.cancel();
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  void didUpdateWidget(TemporaryAccess oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.password != widget.password ||
        oldWidget.reason != widget.reason) {
      _reset();
    }
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (!TickerMode.of(context)) _reset();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state != AppLifecycleState.resumed && _visible) setState(_reset);
  }

  void _reset() {
    _timer?.cancel();
    _timer = null;
  }

  void _toggle() {
    setState(() {
      if (_visible) {
        _reset();
      } else {
        _timer = Timer(const Duration(seconds: 15), () => setState(_reset));
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final password = widget.password;
    final revealLabel = _visible ? '隐藏一次性密码' : '显示一次性密码';
    final enabled =
        password != null && password.isNotEmpty && widget.reason == null;
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Text(widget.reason == null ? '一次性密码' : '访问方式',
          style: TextStyle(color: colors.onSurfaceVariant, fontSize: 13)),
      Row(children: [
        Flexible(
            child: Text(
                !enabled
                    ? widget.reason ?? '正在获取…'
                    : _visible
                        ? password
                        : '••••••',
                style: TextStyle(
                    fontWeight: FontWeight.w600,
                    fontSize: enabled ? 20 : 14,
                    letterSpacing: enabled && !_visible ? 2 : 0),
                maxLines: 1,
                overflow: TextOverflow.ellipsis)),
        if (enabled) ...[
          IconButton(
              tooltip: revealLabel,
              onPressed: _toggle,
              icon: Icon(
                  _visible
                      ? Icons.visibility_off_outlined
                      : Icons.visibility_outlined,
                  semanticLabel: revealLabel,
                  size: 18)),
          IconButton(
              tooltip: '刷新一次性密码',
              onPressed: () {
                setState(_reset);
                widget.onRefresh();
              },
              icon: const Icon(Icons.refresh_rounded, size: 19)),
        ] else
          const SizedBox(height: 40),
        if (widget.onSettings != null)
          IconButton(
              tooltip: 'ID 访问与密码',
              onPressed: widget.onSettings,
              icon: const Icon(Icons.edit_outlined,
                  semanticLabel: 'ID 访问与密码', size: 17)),
      ]),
    ]);
  }
}
