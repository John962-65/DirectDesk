import 'dart:async';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:window_manager/window_manager.dart';

import '../common.dart' show showToast;
import 'backend.dart';
import 'cross_files.dart' show localFiles;
import 'models.dart';

/// Edge drops belong to the desktop login even when the LAN page is offstage.
class LanDropHost extends StatefulWidget {
  const LanDropHost({super.key, required this.child});
  final Widget child;
  @override
  State<LanDropHost> createState() => _LanDropHostState();
}

class _LanDropHostState extends State<LanDropHost> {
  static const _channel = MethodChannel('desktop_drop');
  final _api = DirectLinkBackend();
  Timer? _timer;
  String? _edge;
  (String, String)? _incoming;
  DialogRoute<String>? _receiveRoute;
  bool _dialog = false;
  bool _choosing = false;

  @override
  void initState() {
    super.initState();
    _poll();
  }

  Future<void> _poll() async {
    var interval = const Duration(seconds: 3);
    try {
      final view = await _api.lanScreen('status');
      if (!mounted) return;
      final files = view['files'] as Json?;
      final session = files?['session'] as String?;
      final transfer = files?['transfer'] as Json?;
      if (session != null) {
        interval = const Duration(milliseconds: 220);
      }
      if (_edge != null && (session != _edge || files?['edge_drop'] != true)) {
        await _close();
      }
      final offer = session != null && transfer?['stage'] == 'incoming'
          ? (session, transfer!['id'] as String)
          : null;
      if (offer != _incoming && _receiveRoute?.isCurrent == true) {
        _receiveRoute!.navigator?.pop('expired');
      }
      if (!mounted || session == null || _dialog) return;
      if (offer != null && offer != _incoming) {
        if (ModalRoute.of(context)?.isCurrent == false) return;
        _incoming = offer;
        _dialog = true;
        unawaited(_receive(view, transfer!));
      } else if (files?['edge_drop'] == true && _edge == null) {
        _edge = session;
        unawaited(_drop(view, session));
      } else if (files?['choose'] == true && !_choosing) {
        _choosing = true;
        _dialog = true;
        unawaited(_send(view, null));
      }
      if (files?['choose'] != true) _choosing = false;
    } catch (_) {
      if (mounted && _edge != null) await _close();
    } finally {
      if (mounted) _timer = Timer(interval, _poll);
    }
  }

  Future<void> _drop(Json view, String session) async {
    try {
      final paths = await _channel
          .invokeListMethod<String>('showEdgeDrop')
          .timeout(const Duration(seconds: 15));
      if (!mounted || _edge != session || paths == null || paths.isEmpty) {
        return;
      }
      _edge = null;
      _dialog = true;
      await _send(view, paths);
    } catch (_) {
      if (mounted && _edge == session) await _close();
    } finally {
      if (_edge == session) _edge = null;
    }
  }

  Future<void> _close() async {
    _edge = null;
    try {
      await _channel.invokeMethod<void>('closeEdgeDrop');
    } catch (_) {}
  }

  Future<void> _show() async {
    if (await windowManager.isMinimized()) await windowManager.restore();
    await windowManager.show();
  }

  Future<void> _send(Json view, List<String>? paths) async {
    try {
      await _show();
      if (mounted) await sendLanFiles(context, _api, view, paths: paths);
    } finally {
      _dialog = false;
    }
  }

  Future<void> _receive(Json view, Json transfer) async {
    try {
      await _show();
      if (!mounted) return;
      final session = view['files']['session'];
      final pending = await _api.lanScreen('status');
      if (!mounted ||
          pending['files']?['session'] != session ||
          pending['files']?['transfer']?['id'] != transfer['id'] ||
          pending['files']?['transfer']?['stage'] != 'incoming') {
        return;
      }
      final dialog = DialogRoute<String>(
          context: context,
          barrierDismissible: false,
          builder: (context) => _FileDialog(
              peer: view['peer'],
              items: (transfer['items'] as List).cast<Json>(),
              incoming: true));
      _receiveRoute = dialog;
      final choice =
          await Navigator.of(context, rootNavigator: true).push(dialog);
      if (!mounted || choice == 'expired') return;
      final fields = {'session': session, 'id': transfer['id']};
      if (choice == 'directory') {
        final directory = await FilePicker.platform.getDirectoryPath();
        if (directory == null) return;
        await _api
            .lanScreen('accept_files', {...fields, 'directory': directory});
      } else if (choice == 'download') {
        await _api.lanScreen('accept_files', fields);
      } else {
        await _api.lanScreen('cancel_files', fields);
      }
    } catch (_) {
      if (mounted) showToast('接收失败，请在局域网跨屏页选择其他目录或检查本次连接。');
    } finally {
      _receiveRoute = null;
      _dialog = false;
    }
  }

  @override
  Widget build(BuildContext context) => widget.child;

  @override
  void dispose() {
    _timer?.cancel();
    if (_edge != null) unawaited(_close());
    super.dispose();
  }
}

Future<void> sendLanFiles(
    BuildContext context, DirectLinkBackend api, Json view,
    {List<String>? paths}) async {
  final session = view['files']?['session'];
  if (session == null) return;
  String? ticket;
  try {
    final selection =
        await api.lanScreen('begin_selection', {'session': session});
    ticket = selection['files']?['selection'] as String?;
    if (ticket == null || !context.mounted) return;
    final selected = paths ??
        (await FilePicker.platform.pickFiles(allowMultiple: true))
            ?.paths
            .whereType<String>()
            .toList();
    if (selected == null || selected.isEmpty) return;
    final files = await localFiles(selected, windowsTarget: true);
    final latest = await api.lanScreen('status');
    if (!context.mounted) return;
    if (latest['files']?['session'] != session ||
        latest['files']?['selection'] != ticket ||
        latest['files']?['allowed'] != true) {
      throw StateError('connection changed');
    }
    final choice = await showDialog<String>(
        context: context,
        builder: (context) => _FileDialog(
              peer: view['peer'],
              items: [
                for (final file in files.items)
                  {'name': file.name, 'size': file.size}
              ],
              incoming: false,
            ));
    if (choice != 'send' || !context.mounted) return;
    await api.lanScreen('send_files', {
      'session': session,
      'ticket': ticket,
      'selected': [
        for (final file in files.items) {'path': file.path, 'size': file.size}
      ]
    });
    ticket = null;
    if (context.mounted) showToast('等待接收方确认，可在局域网跨屏页查看进度。');
  } catch (_) {
    if (context.mounted) showToast('请检查跨屏连接、文件名及传输权限，每次最多 128 个普通文件。');
  } finally {
    if (ticket != null) {
      try {
        await api
            .lanScreen('end_selection', {'session': session, 'ticket': ticket});
      } catch (_) {
        // A closed connection already dropped the local selection.
      }
    }
  }
}

String _size(int bytes) {
  if (bytes < 1024) return '$bytes B';
  if (bytes < 1024 * 1024) return '${(bytes / 1024).toStringAsFixed(1)} KB';
  return '${(bytes / (1024 * 1024)).toStringAsFixed(1)} MB';
}

class _FileDialog extends StatelessWidget {
  const _FileDialog(
      {required this.peer, required this.items, required this.incoming});
  final String peer;
  final List<Json> items;
  final bool incoming;
  @override
  Widget build(BuildContext context) => AlertDialog(
        title: Text(incoming ? '接收来自 $peer 的文件？' : '发送文件到 $peer？'),
        content: SizedBox(
            width: 380,
            child: SingleChildScrollView(
                child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                    incoming ? '接收前请核对文件名，已有同名文件时请另选目录。' : '对方确认并选择保存位置后开始传输。'),
                const SizedBox(height: 12),
                for (final item in items)
                  Padding(
                      padding: const EdgeInsets.symmetric(vertical: 4),
                      child:
                          Text("${item['name']}  ·  ${_size(item['size'])}")),
              ],
            ))),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(context, 'cancel'),
              child: Text(incoming ? '拒绝接收' : '取消')),
          if (incoming) ...[
            OutlinedButton(
                onPressed: () => Navigator.pop(context, 'directory'),
                child: const Text('选择目录接收')),
            FilledButton(
                onPressed: () => Navigator.pop(context, 'download'),
                child: const Text('保存到下载目录')),
          ] else
            FilledButton(
                onPressed: () => Navigator.pop(context, 'send'),
                child: const Text('确认发送')),
        ],
      );
}

class LanFiles extends StatelessWidget {
  const LanFiles(
      {super.key, required this.api, required this.view, required this.act});
  final DirectLinkBackend api;
  final Json view;
  final Future<void> Function(String, Json) act;

  @override
  Widget build(BuildContext context) {
    final files = view['files'] as Json?;
    final transfer = files?['transfer'] as Json?;
    if (files == null || files['session'] == null) {
      return const SizedBox.shrink();
    }
    final incoming = transfer?['stage'] == 'incoming';
    final message = switch (files['notice']) {
      'received' => '已接收文件',
      'sent' => '文件发送完成',
      'cancelled' => '已取消本次传输',
      'denied' => '文件传输权限已关闭',
      'expired' => '对方未及时确认，传输已取消',
      'failed' => '传输失败，请检查可用空间和同名文件。',
      _ => files['allowed'] == true ? '每次发送和接收均需确认。' : '请检查两端的文件传输权限。',
    };
    if (transfer == null) {
      return Card(
          child: ListTile(
        title: const Text('跨屏传文件'),
        subtitle: Text(message),
        trailing: OutlinedButton.icon(
            icon: const Icon(Icons.upload_file, size: 18),
            onPressed: files['allowed'] == true && files['selection'] == null
                ? () => sendLanFiles(context, api, view)
                : null,
            label: const Text('选择文件')),
      ));
    }
    final items = (transfer['items'] as List).cast<Json>();
    final total = transfer['total'] as int;
    final done = transfer['done'] as int;
    final fields = {'session': files['session'], 'id': transfer['id']};
    return Card(
        child: Padding(
            padding: const EdgeInsets.all(14),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(switch (transfer['stage']) {
                  'incoming' => '对方想发送 ${items.length} 个文件',
                  'offered' => '等待对方确认接收',
                  _ => '${_size(done)} / ${_size(total)}',
                }),
                if (incoming) ...[
                  for (final item in items)
                    Text("${item['name']}  ·  ${_size(item['size'])}"),
                  OutlinedButton(
                      onPressed: () async {
                        final directory =
                            await FilePicker.platform.getDirectoryPath();
                        if (context.mounted && directory != null) {
                          await act('accept_files',
                              {...fields, 'directory': directory});
                        }
                      },
                      child: const Text('选择目录接收')),
                ] else
                  LinearProgressIndicator(
                      value: total > 0 ? done / total : null),
                TextButton(
                    onPressed: () => act('cancel_files', fields),
                    child: const Text('取消传输')),
              ],
            )));
  }
}
