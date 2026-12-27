import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:get/get.dart' show Obx, RxInt, Worker, ever;
import 'package:path/path.dart' as path;

import '../common.dart';
import '../desktop/widgets/tabbar_widget.dart' show DesktopTabController;
import '../models/file_model.dart';
import '../models/platform_model.dart';
import '../utils/download_paths.dart';
import 'id_connect.dart' show deviceId, recentDeviceName;

/// Local file references only. The transfer session still owns remote directory
/// selection, permissions, progress, conflict prompts and cancellation.
Future<SelectedItems> localFiles(Iterable<String> paths,
    {required bool windowsTarget}) async {
  final items = SelectedItems(isLocal: true);
  final names = <String>{};
  for (final source in paths.toSet()) {
    if (items.items.length == 128 ||
        !path.isAbsolute(source) ||
        source.startsWith(r'\\') ||
        source.startsWith('//') ||
        path.normalize(source) != source) {
      throw const FormatException('Invalid local path');
    }
    final name = path.basename(source);
    if (!DownloadPaths.validName(name, windows: windowsTarget) ||
        (windowsTarget &&
            RegExp(r'^(con|prn|aux|nul|conin\$|conout\$|com[1-9¹²³]|lpt[1-9¹²³]) *(\.|$)',
                    caseSensitive: false)
                .hasMatch(name)) ||
        name.contains(RegExp(r'[\x00-\x1f\u202a-\u202e\u2066-\u2069]')) ||
        !names.add(windowsTarget ? name.toLowerCase() : name)) {
      throw const FormatException('Invalid file name');
    }
    final type = await FileSystemEntity.type(source, followLinks: false);
    if (type != FileSystemEntityType.file) {
      throw const FormatException('Select regular files');
    }
    items.add(Entry()
      ..name = name
      ..path = source
      ..size = await File(source).length());
  }
  return items;
}

// Native file drops also reach cached tabs and the page behind a dialog.
class CrossFileTarget {
  const CrossFileTarget(this.id, this.tabs);

  final String id;
  final DesktopTabController? tabs;

  bool get selected {
    final state = tabs?.state.value;
    if (state == null) return true;
    final index = state.selected;
    return index >= 0 &&
        index < state.tabs.length &&
        state.tabs[index].key == id;
  }

  String label(String hostname) {
    final publicId = deviceId(id);
    final name = recentDeviceName(publicId ?? '', '', hostname);
    final privateId = RegExp(r'^directlink-([a-fA-F0-9]{8})-').firstMatch(id);
    final identity =
        publicId ?? (privateId == null ? '远程设备' : '私网设备 ${privateId[1]}');
    return name == null ? identity : '$identity · $name';
  }

  bool acceptsDrop(BuildContext context) =>
      context.mounted && selected && ModalRoute.of(context)?.isCurrent != false;
}

Future<void> sendCrossScreenFiles(
    BuildContext context, FileModel model, CrossFileTarget target,
    {Iterable<String>? dropped, bool claimDrop = false}) async {
  if (!target.acceptsDrop(context)) return;
  final session = model.sessionId;
  final remote = model.remoteController;
  Future<String> request(String action, {String? sharing}) =>
      bind.directlinkRequest(
          input: jsonEncode({
        'cross_screen': {
          'action': action,
          'session': session.toString(),
          if (sharing != null) 'sharing': sharing,
        }
      }));
  Future<int> connectionRound({String? sharing}) async {
    final state = jsonDecode(await request('check_files', sharing: sharing));
    return state['round'] as int;
  }

  final destination = remote.directoryData();
  final path = destination.directory.path;
  if (path.isEmpty || (destination.options.isWindows && path == '/')) {
    showToast('请先打开远端的目标文件夹。');
    return;
  }
  bool currentTarget() =>
      context.mounted &&
      target.selected &&
      model.sessionId == session &&
      remote.directory.value.path == path;

  try {
    final round = await connectionRound();
    if (!currentTarget()) return;
    String? sharing;
    Iterable<String> sources;
    if (dropped != null) {
      sources = dropped;
    } else if (claimDrop) {
      final offer = jsonDecode(await request('dropped_files'));
      if (offer == null) {
        if (context.mounted) showToast('文件已过期，请重新拖入。');
        return;
      }
      sharing = offer['sharing'] as String;
      sources = (offer['paths'] as List).cast<String>();
    } else {
      sources =
          (jsonDecode(await request('copied_files')) as List).cast<String>();
    }
    final selected =
        await localFiles(sources, windowsTarget: destination.options.isWindows);
    if (!context.mounted || !currentTarget() || !target.acceptsDrop(context)) {
      return;
    }
    if (selected.items.isEmpty) {
      showToast('请先在本机复制文件，或将文件拖到远端目录。');
      return;
    }
    final receiver =
        target.label(model.parent.target?.ffiModel.pi.hostname ?? '');
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text('发送 ${selected.items.length} 个文件到远端？'),
        content: SizedBox(
          width: 422,
          child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text('接收设备  $receiver'),
                Text('目标文件夹  $path'),
                const Divider(),
                Flexible(
                  child: ListView(shrinkWrap: true, children: [
                    for (final entry in selected.items)
                      ListTile(
                        contentPadding: EdgeInsets.zero,
                        title: Text(entry.name),
                        subtitle: Text(entry.path),
                      ),
                  ]),
                ),
              ]),
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx, false),
              child: const Text('取消')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, true),
              child: const Text('确认发送')),
        ],
      ),
    );
    if (confirmed != true || !context.mounted) return;
    if (!currentTarget()) {
      showToast('目标设备或目录已变化，请重新确认。');
      return;
    }
    final verified = await localFiles(selected.items.map((file) => file.path),
        windowsTarget: destination.options.isWindows);
    final currentRound = await connectionRound(sharing: sharing);
    if (!currentTarget() || currentRound != round) {
      if (context.mounted) showToast('传输会话已变化，请重新确认。');
      return;
    }
    await model.localController.sendFiles(verified, destination);
  } catch (_) {
    if (context.mounted) showToast('无法发送，请检查文件和传输权限。一次最多选择 128 个普通文件。');
  }
}

class CrossScreenPaste extends StatefulWidget {
  const CrossScreenPaste(this.model, this.target, {super.key});
  final FileModel model;
  final CrossFileTarget target;

  // The application can reuse an existing file window for a second drop.
  static final incoming = RxInt(0);

  @override
  State<CrossScreenPaste> createState() => _CrossScreenPasteState();
}

class _CrossScreenPasteState extends State<CrossScreenPaste> {
  late final Worker _incoming;
  late final Worker _directory;
  int _count = 0;
  int _check = 0;

  FileModel get model => widget.model;

  @override
  void initState() {
    super.initState();
    _incoming = ever(CrossScreenPaste.incoming, (_) => _update());
    _directory = ever(model.remoteController.directory, (_) => _update());
    _update();
  }

  Future<void> _update() async {
    final revision = ++_check;
    if (model.remoteController.directory.value.path.isEmpty) return;
    int count;
    try {
      final status = jsonDecode(await bind.directlinkRequest(
          input: jsonEncode({
        'cross_screen': {
          'action': 'check_files',
          'session': model.sessionId.toString(),
        }
      })));
      count = status['count'] as int;
    } catch (_) {
      count = 0;
    }
    if (mounted && revision == _check && _count != count) {
      setState(() => _count = count);
    }
  }

  @override
  void dispose() {
    _incoming.dispose();
    _directory.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => Obx(() {
        final destination = model.remoteController.directoryData();
        final directory = destination.directory.path;
        final available = directory.isNotEmpty &&
            !(destination.options.isWindows && directory == '/');
        return Column(mainAxisSize: MainAxisSize.min, children: [
          if (_count > 0)
            FilledButton.icon(
              icon: const Icon(Icons.upload_file, size: 17),
              label: Text('发送拖入的 $_count 个文件'),
              onPressed: !available
                  ? null
                  : () async {
                      setState(() => _count = 0);
                      await sendCrossScreenFiles(context, model, widget.target,
                          claimDrop: true);
                      if (mounted) await _update();
                    },
            ),
          OutlinedButton.icon(
            icon: const Icon(Icons.content_paste, size: 17),
            label: Text(available ? '粘贴文件' : '等待远端目录'),
            onPressed: available
                ? () => sendCrossScreenFiles(context, model, widget.target)
                : null,
          ),
        ]);
      });
}
