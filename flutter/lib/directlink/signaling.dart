import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import 'models.dart';

const signalingLabels = {
  'lan': '仅局域网',
  'community': '社区公共打洞信令',
  'self-hosted': '自建 / 自营中继',
};

List<String> signalingSeeds(String mode, String input) {
  if (mode == 'lan') return const [];
  return input
      .split(RegExp(r'[\s,]+'))
      .where((s) => s.isNotEmpty)
      .toSet()
      .toList();
}

class SignalingFields extends StatelessWidget {
  const SignalingFields({
    super.key,
    required this.mode,
    required this.addresses,
    required this.onModeChanged,
    this.onEdited,
  });

  final String mode;
  final TextEditingController addresses;
  final ValueChanged<String> onModeChanged;
  final ValueChanged<String>? onEdited;

  @override
  Widget build(BuildContext context) {
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      DropdownButtonFormField<String>(
        value: mode,
        isExpanded: true,
        decoration: const InputDecoration(
          labelText: '信令模式',
          border: OutlineInputBorder(),
        ),
        items: [
          for (final entry in signalingLabels.entries)
            DropdownMenuItem(value: entry.key, child: Text(entry.value)),
        ],
        onChanged: (value) {
          if (value != null && value != mode) onModeChanged(value);
        },
      ),
      const SizedBox(height: 10),
      Text(switch (mode) {
        'community' => '公共节点负责撮合，数据端到端加密。只允许直连，打洞成功后可连接。',
        'self-hosted' => '优先直连。直连受阻时，允许同一私有网络的自建中继转发数据。',
        _ => '通过局域网发现设备，无需服务器。',
      }),
      if (mode != 'lan') ...[
        const SizedBox(height: 12),
        TextField(
          controller: addresses,
          onChanged: onEdited,
          autocorrect: false,
          enableSuggestions: false,
          minLines: 1,
          maxLines: 3,
          decoration: const InputDecoration(
            labelText: '信令节点地址',
            helperText: '多个地址可用空格或换行分隔',
            hintText: 'wss://relay.example.com:443',
            border: OutlineInputBorder(),
          ),
        ),
      ]
    ]);
  }
}

typedef SignalingChange = ({String mode, List<String> seeds});

class SignalingDialog extends StatefulWidget {
  final DirectLinkAcceleration settings;
  const SignalingDialog({super.key, required this.settings});

  @override
  State<SignalingDialog> createState() => _SignalingDialogState();
}

class _SignalingDialogState extends State<SignalingDialog> {
  late String mode = widget.settings.mode;
  late final addresses =
      TextEditingController(text: widget.settings.relays.join('\n'));
  final drafts = <String, String>{};

  @override
  void dispose() {
    addresses.dispose();
    super.dispose();
  }

  void changeMode(String value) {
    setState(() {
      // A public signaling endpoint must never become a private relay by default.
      drafts[mode] = addresses.text;
      mode = value;
      addresses.text = drafts[mode] ?? '';
    });
  }

  @override
  Widget build(BuildContext context) {
    final seeds = signalingSeeds(mode, addresses.text);
    final changed = mode != widget.settings.mode ||
        !listEquals(seeds, widget.settings.relays);
    final ready = changed && (mode == 'lan' || seeds.isNotEmpty);
    return AlertDialog(
      scrollable: true,
      title: const Text('更改本机信令'),
      content: SizedBox(
        width: 440,
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          const SizedBox(height: 6),
          SignalingFields(
            mode: mode,
            addresses: addresses,
            onModeChanged: changeMode,
            onEdited: (_) => setState(() {}),
          ),
          const SizedBox(height: 16),
          const Text('应用后会重启本机隧道并断开现有会话。设备配对和信任设置会保留，其他设备需分别设置。'),
        ]),
      ),
      actions: [
        TextButton(
            onPressed: () => Navigator.pop(context), child: const Text('取消')),
        FilledButton(
          onPressed: ready
              ? () => Navigator.pop(context, (mode: mode, seeds: seeds))
              : null,
          child: const Text('应用并重启隧道'),
        ),
      ],
    );
  }
}
