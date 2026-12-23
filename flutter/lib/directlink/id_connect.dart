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

class IdConnect extends StatefulWidget {
  final String? localId;
  final Iterable<String> recentIds;
  final bool ready;
  final bool mobile;
  final Future<void> Function(String)? onConnect;

  const IdConnect({
    super.key,
    required this.localId,
    this.recentIds = const [],
    this.mobile = false,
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

  Future<void> _submit() async {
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
      await open(id);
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
    final choices = <String, String>{};
    for (final raw in widget.recentIds) {
      final id = deviceId(raw);
      if (id == null || id.toLowerCase() == local?.toLowerCase()) continue;
      choices.putIfAbsent(id.toLowerCase(), () => id);
      if (choices.length == 8) break;
    }
    if (choices.isEmpty) return null;
    return PopupMenuButton<String>(
      tooltip: '最近连接',
      enabled: !_opening,
      icon: const Icon(Icons.history, semanticLabel: '最近连接'),
      itemBuilder: (context) => [
        for (final id in choices.values)
          PopupMenuItem(value: id, child: Text(formatID(id))),
      ],
      onSelected: (id) {
        if (!mounted || _opening || widget.onConnect == null) return;
        _fill(id);
        _submit();
      },
    );
  }

  @override
  Widget build(BuildContext context) {
    final id = deviceId(widget.localId ?? '');
    final theme = Theme.of(context);
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          if (widget.localId != null)
            Wrap(
                crossAxisAlignment: WrapCrossAlignment.center,
                spacing: 10,
                children: [
                  const Text('本机 ID'),
                  SelectableText(id == null ? '正在获取…' : formatID(id),
                      style: theme.textTheme.titleLarge
                          ?.copyWith(fontWeight: FontWeight.w600)),
                  IconButton(
                    tooltip: '复制本机 ID',
                    onPressed: id == null ? null : () => _copy(id),
                    icon: const Icon(Icons.copy_outlined,
                        size: 18, semanticLabel: '复制本机 ID'),
                  ),
                  if (!widget.ready)
                    Text('本机 ID 服务未就绪', style: theme.textTheme.bodySmall),
                ]),
          if (widget.onConnect != null) ...[
            if (widget.localId != null) const SizedBox(height: 8),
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
                  border: const OutlineInputBorder(),
                  errorText: _error,
                  errorMaxLines: 2,
                ),
                onChanged: (_) {
                  if (_error != null) setState(() => _error = null);
                },
                onSubmitted: (_) => _submit(),
              );
              final action = FilledButton(
                style: FilledButton.styleFrom(
                    minimumSize: Size(narrow ? double.infinity : 88, 46)),
                onPressed: _opening ? null : _submit,
                child: Text(_opening ? '连接中…' : '连接'),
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
                    : '已配对设备优先私网直连。访客可直接用 ID 连接，按提示等待确认或输入密码。',
                style: theme.textTheme.bodySmall),
          ],
        ]),
      ),
    );
  }
}
