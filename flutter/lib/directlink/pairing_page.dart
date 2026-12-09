import 'package:flutter/material.dart';
import 'package:qr_flutter/qr_flutter.dart';

import 'controller.dart';

class PairingPage extends StatefulWidget {
  final DirectLinkController controller;

  final VoidCallback onLeave;
  const PairingPage(
      {super.key, required this.controller, required this.onLeave});

  @override
  State<PairingPage> createState() => _PairingPageState();
}

class _PairingPageState extends State<PairingPage> {
  final _networkName = TextEditingController();
  final _relayUrls = TextEditingController();
  final _joinCode = TextEditingController();
  String _mode = 'lan';

  DirectLinkController get controller => widget.controller;

  @override
  void dispose() {
    _networkName.dispose();
    _relayUrls.dispose();
    _joinCode.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final paired = controller.status.paired;
    return ListView(
      padding: const EdgeInsets.fromLTRB(28, 24, 28, 32),
      children: [
        const Text(
          '配对与网络切换',
          style: TextStyle(fontSize: 24, fontWeight: FontWeight.w700),
        ),
        const SizedBox(height: 16),
        if (paired)
          _PairedCard(controller: controller, onLeave: widget.onLeave)
        else ...[
          _CreateCard(
            networkName: _networkName,
            relayUrls: _relayUrls,
            mode: _mode,
            onModeChanged: (value) => setState(() => _mode = value),
            onCreate: _create,
            busy: controller.busy,
          ),
          const SizedBox(height: 16),
          _JoinCard(
            code: _joinCode,
            onJoin: _join,
            busy: controller.busy,
          ),
        ],
        if (controller.pairingCode != null) ...[
          const SizedBox(height: 16),
          _InviteCard(
            code: controller.pairingCode!,
            onCopy: _copyCode,
          ),
        ],
      ],
    );
  }

  Future<void> _create() async {
    final name = _networkName.text.trim();

    final relays = _relayUrls.text
        .split(RegExp(r'[\s,]+'))
        .map((value) => value.trim())
        .where((value) => value.isNotEmpty)
        .toList(growable: false);
    await controller.createNetwork(name, _mode, _mode == 'lan' ? [] : relays);
  }

  Future<void> _join() async {
    final code = _joinCode.text.trim();
    if (code.isEmpty) return;
    if (await controller.joinNetwork(code) && mounted) _joinCode.clear();
  }

  Future<void> _copyCode() async {
    if (!await controller.run(controller.api.copyPairCode) || !mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      const SnackBar(content: Text('配对码已复制，30 秒后自动清理')),
    );
  }
}

class _CreateCard extends StatelessWidget {
  final TextEditingController networkName;
  final TextEditingController relayUrls;
  final String mode;
  final ValueChanged<String> onModeChanged;
  final VoidCallback onCreate;
  final bool busy;

  const _CreateCard({
    required this.networkName,
    required this.relayUrls,
    required this.mode,
    required this.onModeChanged,
    required this.onCreate,
    required this.busy,
  });

  @override
  Widget build(BuildContext context) {
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(18),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text('创建私有网络', style: TextStyle(fontWeight: FontWeight.w600)),
            const SizedBox(height: 14),
            TextField(
              controller: networkName,
              decoration: const InputDecoration(
                labelText: '网络名称',
                helperText: '使用字母、数字、连字符、点或下划线，最长 64 个字符',
                border: OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 14),
            DropdownButtonFormField<String>(
              value: mode,
              decoration: const InputDecoration(
                labelText: '信令模式',
                border: OutlineInputBorder(),
              ),
              items: const [
                DropdownMenuItem(value: 'lan', child: Text('仅局域网')),
                DropdownMenuItem(
                  value: 'community',
                  child: Text('社区公共打洞信令'),
                ),
                DropdownMenuItem(
                  value: 'self-hosted',
                  child: Text('自建 / 自营中继'),
                ),
              ],
              onChanged: (value) {
                if (value != null) onModeChanged(value);
              },
            ),
            const SizedBox(height: 10),
            Text(_modeDescription(mode)),
            if (mode != 'lan') ...[
              const SizedBox(height: 12),
              TextField(
                controller: relayUrls,
                decoration: const InputDecoration(
                  labelText: '信令节点地址（多个地址用空格分隔）',
                  border: OutlineInputBorder(),
                ),
              ),
            ],
            const SizedBox(height: 14),
            Align(
              alignment: Alignment.centerRight,
              child: FilledButton.icon(
                onPressed: busy ? null : onCreate,
                icon: const Icon(Icons.add_link),
                label: const Text('创建并生成配对码'),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _JoinCard extends StatelessWidget {
  final TextEditingController code;
  final VoidCallback onJoin;
  final bool busy;

  const _JoinCard(
      {required this.code, required this.onJoin, required this.busy});

  @override
  Widget build(BuildContext context) {
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(18),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text('加入已有私有网络',
                style: TextStyle(fontWeight: FontWeight.w600)),
            const SizedBox(height: 12),
            TextField(
                controller: code,
                obscureText: true,
                autocorrect: false,
                enableSuggestions: false,
                decoration: const InputDecoration(
                    labelText: '粘贴配对码', border: OutlineInputBorder())),
            const SizedBox(height: 12),
            Align(
                alignment: Alignment.centerRight,
                child: FilledButton(
                    onPressed: busy ? null : onJoin,
                    child: const Text('加入网络'))),
          ],
        ),
      ),
    );
  }
}

class _InviteCard extends StatelessWidget {
  final String code;
  final VoidCallback onCopy;

  const _InviteCard({required this.code, required this.onCopy});

  @override
  Widget build(BuildContext context) {
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(18),
        child: Row(
          children: [
            QrImageView(
                data: code,
                size: 172,
                backgroundColor: Colors.white,
                semanticsLabel: '网络配对二维码'),
            const SizedBox(width: 22),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  const Text('配对码已生成',
                      style: TextStyle(fontWeight: FontWeight.w600)),
                  const SizedBox(height: 8),
                  const SizedBox(height: 10),
                  FilledButton.icon(
                    onPressed: onCopy,
                    icon: const Icon(Icons.copy),
                    label: const Text('复制配对码'),
                  ),
                  const SizedBox(height: 6),
                  Text(
                    '二维码将在 60 秒后隐藏，复制内容将在 30 秒后自动清理。',
                    style: Theme.of(context).textTheme.bodySmall,
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _PairedCard extends StatelessWidget {
  final DirectLinkController controller;

  final VoidCallback onLeave;
  const _PairedCard({required this.controller, required this.onLeave});

  @override
  Widget build(BuildContext context) {
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(18),
        child: Row(
          children: [
            const Icon(Icons.cloud_done_outlined),
            const SizedBox(width: 12),
            const Expanded(child: Text('已加入私有网络')),
            TextButton(
                onPressed: controller.busy ? null : controller.loadPairingCode,
                child: const Text('显示配对码')),
            OutlinedButton(
              onPressed: controller.busy ? null : () => _leave(context),
              child: const Text('退出并切换网络'),
            ),
          ],
        ),
      ),
    );
  }

  Future<void> _leave(BuildContext context) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('退出当前私有网络？'),
        content: const Text('这会停止隧道、清理转发与本机凭据，之后可以加入其他网络。'),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('取消'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('退出并切换'),
          ),
        ],
      ),
    );
    if (confirmed == true && await controller.leaveNetwork()) onLeave();
  }
}

String _modeDescription(String mode) {
  switch (mode) {
    case 'community':
      return '端到端加密仅使用公共信令撮合，客户端保持 private_mode=true、p2p_only=true。';
    case 'self-hosted':
      return '自建或自营中继支持弱网兜底，客户端使用 private_mode=true、p2p_only=false。';
    default:
      return '仅在局域网内发现设备，不使用中继服务器。';
  }
}
