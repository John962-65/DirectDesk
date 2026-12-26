import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:get/get.dart' show Obx;
import 'package:path/path.dart' as path;

import '../common.dart';
import '../models/file_model.dart';
import '../models/platform_model.dart';
import '../utils/download_paths.dart';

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
            RegExp(r'^(con|prn|aux|nul|com[1-9]|lpt[1-9])(\.|$)',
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

Future<void> sendCrossScreenFiles(BuildContext context, FileModel model,
    {Iterable<String>? dropped}) async {
  final remote = model.remoteController;
  final destination = remote.directoryData();
  final path = destination.directory.path;
  if (path.isEmpty || (destination.options.isWindows && path == '/')) {
    showToast('请先打开远端的目标文件夹。');
    return;
  }
  try {
    final sources = dropped ??
        (jsonDecode(await bind.directlinkRequest(
          input: jsonEncode({
            'cross_screen': {
              'action': 'copied_files',
              'session': model.sessionId.toString(),
            }
          }),
        )) as List)
            .cast<String>();
    final selected =
        await localFiles(sources, windowsTarget: destination.options.isWindows);
    if (!context.mounted) return;
    if (selected.items.isEmpty) {
      showToast('请先在本机复制文件，或将文件拖到远端目录。');
      return;
    }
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
    if (remote.directory.value.path != path) {
      showToast('远端目录已变化，请重新确认。');
      return;
    }
    final verified = await localFiles(selected.items.map((file) => file.path),
        windowsTarget: destination.options.isWindows);
    if (!context.mounted || remote.directory.value.path != path) return;
    await model.localController.sendFiles(verified, destination);
  } catch (_) {
    if (context.mounted) showToast('无法发送，请检查文件和传输权限。一次最多选择 128 个普通文件。');
  }
}

class CrossScreenPaste extends StatelessWidget {
  const CrossScreenPaste(this.model, {super.key});
  final FileModel model;

  @override
  Widget build(BuildContext context) => Obx(() {
        final destination = model.remoteController.directoryData();
        final directory = destination.directory.path;
        final available = directory.isNotEmpty &&
            !(destination.options.isWindows && directory == '/');
        return OutlinedButton.icon(
          icon: const Icon(Icons.content_paste, size: 17),
          label: Text(available ? '粘贴文件' : '等待远端目录'),
          onPressed:
              available ? () => sendCrossScreenFiles(context, model) : null,
        );
      });
}
