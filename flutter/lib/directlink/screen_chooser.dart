import 'package:flutter/material.dart';

enum ScreenEdge {
  top('上方', Icons.arrow_upward),
  left('左侧', Icons.arrow_back),
  right('右侧', Icons.arrow_forward),
  bottom('下方', Icons.arrow_downward);

  const ScreenEdge(this.label, this.icon);
  final String label;
  final IconData icon;
}

enum ScreenAction { enable, disable, files }

class ScreenChooser extends StatefulWidget {
  const ScreenChooser({
    super.key,
    this.edge,
    required this.filesAllowed,
    this.unavailable,
    this.wayland = false,
    this.authorizing = false,
  });

  final ScreenEdge? edge;
  final bool filesAllowed;
  final String? unavailable;
  final bool wayland;
  final bool authorizing;

  @override
  State<ScreenChooser> createState() => _ScreenChooserState();
}

class _ScreenChooserState extends State<ScreenChooser> {
  late ScreenEdge selected = widget.edge ?? ScreenEdge.right;

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final enabled = widget.edge != null;
    final available = widget.unavailable == null;

    Widget side(ScreenEdge edge) {
      final active = selected == edge;
      return Semantics(
        selected: active,
        child: OutlinedButton.icon(
          onPressed: () => setState(() => selected = edge),
          style: OutlinedButton.styleFrom(
            foregroundColor: active ? colors.onPrimary : colors.onSurface,
            backgroundColor: active ? colors.primary : null,
            minimumSize: const Size(92, 40),
            side: BorderSide(
                color: active ? colors.primary : colors.outlineVariant),
            shape:
                RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
          ),
          icon: Icon(edge.icon, size: 17),
          label: Text(edge.label),
        ),
      );
    }

    void choose(ScreenAction action) =>
        Navigator.of(context).pop((action, selected));

    return AlertDialog(
      title: Row(children: [
        Icon(Icons.devices_outlined, color: colors.primary),
        const SizedBox(width: 10),
        const Text('鼠标跨屏'),
      ]),
      content: SizedBox(
        width: 396,
        child: SingleChildScrollView(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            if (available) ...[
              const Text('远端屏幕在本机的哪一侧？'),
              const SizedBox(height: 16),
              side(ScreenEdge.top),
              const SizedBox(height: 8),
              Row(mainAxisAlignment: MainAxisAlignment.center, children: [
                side(ScreenEdge.left),
                Container(
                  margin: const EdgeInsets.symmetric(horizontal: 8),
                  width: 98,
                  height: 68,
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(12),
                    color: colors.surfaceContainerHighest,
                  ),
                  child: const Column(
                      mainAxisAlignment: MainAxisAlignment.center,
                      children: [
                        Icon(Icons.desktop_windows_outlined),
                        SizedBox(height: 4),
                        Text('本机'),
                      ]),
                ),
                side(ScreenEdge.right),
              ]),
              const SizedBox(height: 8),
              side(ScreenEdge.bottom),
              const SizedBox(height: 16),
              if (widget.authorizing)
                const Text('正在等待系统授权使用鼠标…')
              else if (widget.wayland)
                Text(
                    'Wayland 需要系统授权。移到本机屏幕${selected.label}边缘稍停即可控制远端。沿原边返回，静止 30 秒后自动返回。')
              else
                Text(
                    '移到本机屏幕${selected.label}边缘稍停即可控制远端。沿原边移回或按 Esc 返回。最小化后依然可用。'),
              if (widget.filesAllowed) ...[
                const SizedBox(height: 8),
                Text(widget.wayland
                    ? '可把文件拖入远控画面，再选目录并确认。也可点「跨屏传文件」。'
                    : '把文件拖到该边缘稍停，松到投放区后选目录并确认。也可拖入远控画面，或按住 Shift 移到边缘打开文件窗口。'),
              ],
            ] else
              Text(widget.unavailable!),
          ]),
        ),
      ),
      actions: [
        if (widget.filesAllowed)
          TextButton.icon(
            onPressed: () => choose(ScreenAction.files),
            icon: const Icon(Icons.drive_file_move_outline, size: 19),
            label: const Text('跨屏传文件'),
          ),
        TextButton(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('取消')),
        if (enabled)
          TextButton(
              onPressed: () => choose(ScreenAction.disable),
              child: const Text('关闭跨屏')),
        if (available && selected != widget.edge)
          FilledButton(
            onPressed: () => choose(ScreenAction.enable),
            child: Text(enabled ? '更改方向' : '开启跨屏'),
          ),
      ],
    );
  }
}
