import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import '../common.dart';
import '../models/model.dart';
import '../models/platform_model.dart';
import 'screen_chooser.dart';

/// Lives above the collapsible toolbar. The GUI owns one physical screen edge.
class CrossScreenHost extends StatefulWidget {
  const CrossScreenHost({
    super.key,
    required this.selected,
    required this.ffi,
    required this.id,
    required this.child,
  });

  final bool Function() selected;
  final FFI ffi;
  final String id;
  final Widget child;

  @override
  State<CrossScreenHost> createState() => _CrossScreenHostState();
}

class _CrossScreenHostState extends State<CrossScreenHost> {
  final _edge = ValueNotifier<ScreenEdge?>(null);
  Timer? _timer;
  bool _polling = false;
  bool _showing = false;
  FFI get ffi => widget.ffi;
  late final session = ffi.sessionId;

  bool get _filesAllowed =>
      ffi.ffiModel.permissions['file'] != false && !ffi.ffiModel.viewOnly;

  String? get _unavailable {
    if (!widget.selected()) return '请先切换到目标远程桌面。';
    if (!ffi.ffiModel.keyboard || ffi.ffiModel.viewOnly) {
      return '当前会话没有鼠标控制权限。';
    }
    if (ffi.inputModel.relativeMouseMode.value) {
      return '请先关闭相对鼠标模式。';
    }
    if (isLinux && bind.mainCurrentIsWayland()) {
      return '本机使用 Wayland。请登录 X11 桌面后开启屏幕边缘切换，文件传输仍然可用。';
    }
    if (ffi.ffiModel.pi.getCurDisplays().length != 1) {
      return '请先选择一块远端显示器。';
    }
    if (ffi.ffiModel.waitForFirstImage.value ||
        ffi.ffiModel.displaysRect() == null) {
      return '请等待远程桌面画面就绪。';
    }
    return null;
  }

  Future<String> _call(String action, [ScreenEdge? edge]) async {
    final rect = action == 'stop' ? null : ffi.ffiModel.displaysRect();
    final response = await bind.directlinkRequest(
        input: jsonEncode({
      'cross_screen': {
        'action': action,
        'session': session.toString(),
        if (edge != null) 'edge': edge.name,
        if (rect != null)
          'remote': {
            'x': rect.left.round(),
            'y': rect.top.round(),
            'width': rect.width.round(),
            'height': rect.height.round(),
          },
      }
    }));
    return jsonDecode(response) as String;
  }

  Future<void> _files() async {
    if (!_filesAllowed) return;
    final token = bind.sessionGetConnToken(sessionId: session);
    final loginMethod = bind.sessionGetCommonSync(
            sessionId: session, key: 'login_method', param: '') ??
        '';
    if (desktopType == DesktopType.main) {
      await connectMainDesktop(widget.id,
          isFileTransfer: true,
          isViewCamera: false,
          isTerminal: false,
          isTcpTunneling: false,
          isRDP: false,
          connToken: token,
          loginMethod: loginMethod);
    } else {
      await connect(context, widget.id,
          isFileTransfer: true, connToken: token, loginMethod: loginMethod);
    }
  }

  Future<void> _openFiles() async {
    _showing = true;
    try {
      await _files();
    } catch (_) {
      if (mounted) showToast('无法打开文件传输，请检查远端权限。');
    } finally {
      _showing = false;
    }
  }

  Future<void> _poll(Timer timer) async {
    if (_polling || !mounted) return;
    _polling = true;
    try {
      final state = await _call(_unavailable == null ? 'poll' : 'stop');
      if (!mounted || timer != _timer) return;
      if (state == 'off') {
        timer.cancel();
        _edge.value = null;
      } else if (state == 'files' && !_showing) {
        unawaited(_openFiles());
      }
    } catch (_) {
      if (mounted && timer == _timer) {
        await _stop();
        if (mounted) showToast('跨屏已停止，请检查当前会话与系统输入权限。');
      }
    } finally {
      _polling = false;
    }
  }

  Future<void> _stop() async {
    _timer?.cancel();
    _timer = null;
    if (mounted) _edge.value = null;
    try {
      await _call('stop');
    } catch (_) {
      // The native lease also expires if this Flutter engine disconnects.
    }
  }

  Future<void> _configure() async {
    if (_showing) return;
    _showing = true;
    try {
      final choice = await showDialog<(ScreenAction, ScreenEdge)>(
          context: context,
          builder: (_) => ScreenChooser(
                edge: _edge.value,
                filesAllowed: _filesAllowed,
                unavailable: _unavailable,
              ));
      if (!mounted || choice == null) return;
      switch (choice.$1) {
        case ScreenAction.files:
          await _openFiles();
        case ScreenAction.disable:
          await _stop();
        case ScreenAction.enable:
          if (_unavailable != null) return;
          await _call('start', choice.$2);
          if (!mounted) {
            await _stop();
            return;
          }
          _edge.value = choice.$2;
          _timer?.cancel();
          _timer = Timer.periodic(const Duration(milliseconds: 300), _poll);
          showToast('跨屏已开启 · ${choice.$2.label}边缘 · Esc 返回');
      }
    } catch (_) {
      await _stop();
      if (mounted) {
        showToast(
            isMacOS ? '请在系统设置中允许 DirectDesk 使用辅助功能。' : '请检查当前会话的控制权限和桌面状态。');
      }
    } finally {
      _showing = false;
    }
  }

  @override
  void dispose() {
    if (_timer != null) unawaited(_stop());
    _edge.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.child;
}

class CrossScreenButton extends StatelessWidget {
  const CrossScreenButton({super.key});

  @override
  Widget build(BuildContext context) {
    final host = context.findAncestorStateOfType<_CrossScreenHostState>();
    if (host == null) return const SizedBox.shrink();
    return ValueListenableBuilder<ScreenEdge?>(
      valueListenable: host._edge,
      builder: (context, edge, _) => IconButton(
        tooltip: edge == null ? '鼠标跨屏' : '鼠标跨屏已开启 · ${edge.label}',
        constraints: const BoxConstraints.tightFor(width: 32, height: 32),
        padding: EdgeInsets.zero,
        iconSize: 19,
        icon: Icon(edge?.icon ?? Icons.devices_outlined,
            semanticLabel: '鼠标跨屏',
            color: edge == null ? null : Theme.of(context).colorScheme.primary),
        onPressed: host._configure,
      ),
    );
  }
}
