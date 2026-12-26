import 'dart:async';
import 'dart:convert';

import 'package:desktop_drop/desktop_drop.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import '../common.dart';
import '../models/model.dart';
import '../models/platform_model.dart';
import 'cross_files.dart';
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
  bool _authorizing = false;
  bool _dragging = false;
  bool _dropZone = false;
  static const _dropChannel = MethodChannel('desktop_drop');
  bool get _wayland => isLinux && bind.mainCurrentIsWayland();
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

  bool get _acceptsDrop =>
      mounted &&
      !_showing &&
      _edge.value != null &&
      !_authorizing &&
      widget.selected() &&
      _filesAllowed &&
      _unavailable == null;

  Future<void> _showDropZone() async {
    if (!_acceptsDrop || _dropZone) return;
    _dropZone = true;
    final owner = _timer;
    try {
      final paths = await _dropChannel
          .invokeListMethod<String>('showEdgeDrop')
          .timeout(const Duration(seconds: 15));
      if (mounted && owner == _timer && paths != null) await _offer(paths);
    } catch (_) {
      if (mounted && owner == _timer) await _closeDropZone();
    }
  }

  Future<void> _closeDropZone() async {
    if (!_dropZone) return;
    _dropZone = false;
    try {
      await _dropChannel.invokeMethod<void>('closeEdgeDrop');
    } catch (_) {
      // Window destruction also releases the native destination.
    }
  }

  Future<void> _offer(Iterable<String> paths) async {
    if (_dragging) setState(() => _dragging = false);
    if (!_acceptsDrop || paths.isEmpty) return;
    try {
      final files =
          await localFiles(paths, windowsTarget: ffi.ffiModel.isPeerWindows);
      if (!_acceptsDrop) return;
      await bind.directlinkRequest(
          input: jsonEncode({
        'cross_screen': {
          'action': 'offer_files',
          'session': session.toString(),
          'paths': files.items.map((file) => file.path).toList(),
        }
      }));
      if (_acceptsDrop) await _openFiles();
    } catch (_) {
      if (mounted) showToast('无法接收拖入的文件，请检查权限并选择最多 128 个普通文件。');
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
      if (state == 'drop_zone' && _filesAllowed) {
        unawaited(_showDropZone());
      } else if (_dropZone) {
        unawaited(_closeDropZone());
      }
      if (state == 'off') {
        timer.cancel();
        _timer = null;
        _edge.value = null;
        _authorizing = false;
      } else if (_authorizing && state != 'authorizing') {
        _authorizing = false;
        showToast('跨屏已开启 · ${_edge.value?.label}边缘 · 沿原边返回');
      } else if (state == 'files' && !_showing) {
        unawaited(_openFiles());
      }
    } catch (_) {
      if (mounted && timer == _timer) {
        await _stop();
        if (mounted) {
          showToast(_wayland
              ? 'Wayland 跨屏已停止。请检查系统的输入捕获授权，或切换到 X11 桌面。'
              : '跨屏已停止，请检查当前会话与系统输入权限。');
        }
      }
    } finally {
      _polling = false;
    }
  }

  Future<void> _stop() async {
    _timer?.cancel();
    _timer = null;
    _authorizing = false;
    if (mounted) _edge.value = null;
    await _closeDropZone();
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
                wayland: _wayland,
                authorizing: _authorizing,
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
          _timer?.cancel();
          _timer = null;
          final status = await _call('start', choice.$2);
          if (!mounted) {
            await _stop();
            return;
          }
          _authorizing = status == 'authorizing';
          _edge.value = choice.$2;
          _timer = Timer.periodic(const Duration(milliseconds: 300), _poll);
          showToast(_authorizing
              ? '等待系统授权使用鼠标。'
              : '跨屏已开启 · ${choice.$2.label}边缘 · Esc 返回');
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
  Widget build(BuildContext context) {
    if (!isDesktop || isWeb) return widget.child;
    return ValueListenableBuilder<ScreenEdge?>(
      valueListenable: _edge,
      child: widget.child,
      builder: (context, edge, child) {
        final colors = Theme.of(context).colorScheme;
        return DropTarget(
          enable: edge != null,
          onDragEntered: (_) {
            if (_acceptsDrop) setState(() => _dragging = true);
          },
          onDragExited: (_) {
            if (_dragging) setState(() => _dragging = false);
          },
          onDragDone: (details) => _offer(details.files.map((x) => x.path)),
          child: Stack(fit: StackFit.expand, children: [
            child!,
            if (_dragging && edge != null)
              IgnorePointer(
                  child: Container(
                margin: const EdgeInsets.all(12),
                decoration: BoxDecoration(
                    color: colors.primary.withOpacity(.12),
                    border: Border.all(width: 2, color: colors.primary),
                    borderRadius: BorderRadius.circular(12)),
                alignment: Alignment.center,
                child: const Card(
                    child: Padding(
                  padding: EdgeInsets.all(20),
                  child: Row(mainAxisSize: MainAxisSize.min, children: [
                    Icon(Icons.drive_file_move_outline),
                    SizedBox(width: 10),
                    Text('松开后选择远端目录并确认发送'),
                  ]),
                )),
              )),
          ]),
        );
      },
    );
  }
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
        tooltip: edge == null ? '鼠标跨屏' : '鼠标跨屏 · ${edge.label}',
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
