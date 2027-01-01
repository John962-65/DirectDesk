import 'package:flutter/material.dart';

/// An in-session touchpad. Its hit region sits outside the canvas recognizers.
class ControlDeck extends StatefulWidget {
  final ValueChanged<Offset> move;
  final ValueChanged<int> scroll;
  final void Function(bool left, bool down) button;
  final ValueChanged<String> keyPress;
  final ValueChanged<String> shortcut;
  final bool macHost;
  final VoidCallback keyboard;

  const ControlDeck({
    super.key,
    required this.move,
    required this.scroll,
    required this.button,
    required this.keyPress,
    required this.shortcut,
    required this.macHost,
    required this.keyboard,
  });

  @override
  State<ControlDeck> createState() => _ControlDeckState();
}

class _ControlDeckState extends State<ControlDeck> with WidgetsBindingObserver {
  bool _expanded = false;
  final Map<int, Offset> _contacts = {};
  final Map<int, bool> _buttons = {};
  int? _tap;
  Offset _start = Offset.zero;
  double _wheel = 0;
  bool _scrolling = false;
  Duration _downAt = Duration.zero;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _reset();
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state != AppLifecycleState.resumed) setState(_reset);
  }

  void _reset() {
    for (final left in _buttons.values.toSet()) {
      widget.button(left, false);
    }
    _buttons.clear();
    _contacts.clear();
    _tap = null;
    _scrolling = false;
    _wheel = 0;
  }

  void _down(PointerDownEvent event) {
    _contacts[event.pointer] = event.position;
    if (_contacts.length == 1) {
      _start = event.position;
      _downAt = event.timeStamp;
      _tap = _buttons.isEmpty ? event.pointer : null;
    } else {
      _tap = null;
      _scrolling = true;
    }
  }

  void _move(PointerMoveEvent event) {
    final previous = _contacts[event.pointer];
    if (previous == null) return;
    final delta = event.position - previous;
    _contacts[event.pointer] = event.position;
    if ((event.position - _start).distance > 5) _tap = null;
    if (_scrolling) {
      if (_contacts.length < 2) return;
      _wheel += delta.dy / _contacts.length;
      final steps = (_wheel / 18).truncate();
      if (steps != 0) {
        _wheel -= steps * 18;
        widget.scroll(steps.clamp(-4, 4));
      }
    } else if (_tap == null) {
      widget.move(delta * (delta.distance > 6 ? 1.7 : 1.0));
    }
  }

  void _end(PointerEvent event) {
    if (_contacts.remove(event.pointer) == null) return;
    if (_tap == event.pointer &&
        event is PointerUpEvent &&
        (event.position - _start).distance <= 5 &&
        event.timeStamp - _downAt < const Duration(milliseconds: 300)) {
      widget.button(true, true);
      widget.button(true, false);
    }
    if (_contacts.isEmpty) {
      _scrolling = false;
      _wheel = 0;
      _tap = null;
    }
  }

  void _release(PointerEvent event) {
    final left = _buttons.remove(event.pointer);
    if (left != null && !_buttons.containsValue(left)) {
      widget.button(left, false);
    }
    if (mounted) setState(() {});
  }

  Widget _button(bool left) {
    final pressed = _buttons.containsValue(left);
    return Expanded(
      child: Semantics(
        container: true,
        button: true,
        onTap: () {
          if (!_buttons.containsValue(left)) {
            widget.button(left, true);
            widget.button(left, false);
          }
        },
        child: Listener(
          behavior: HitTestBehavior.opaque,
          onPointerDown: (event) {
            _tap = null;
            if (!_buttons.containsValue(left)) widget.button(left, true);
            setState(() => _buttons[event.pointer] = left);
          },
          onPointerUp: _release,
          onPointerCancel: _release,
          child: Container(
            alignment: Alignment.center,
            height: 42,
            decoration: BoxDecoration(
              color:
                  pressed ? const Color(0xffbdddfd) : const Color(0xffedf6ff),
              borderRadius: BorderRadius.circular(10),
            ),
            child: Text(left ? '左键' : '右键'),
          ),
        ),
      ),
    );
  }

  Widget _pad() => Column(
        children: [
          Expanded(
            child: Listener(
              key: const ValueKey('directdesk-pad'),
              behavior: HitTestBehavior.opaque,
              onPointerDown: _down,
              onPointerMove: _move,
              onPointerUp: _end,
              onPointerCancel: _end,
              child: Semantics(
                container: true,
                child: const Center(child: Text('单指移动 · 双指滚动')),
              ),
            ),
          ),
          Row(children: [
            _button(true),
            const SizedBox(width: 6),
            _button(false)
          ]),
        ],
      );

  Widget _keys(bool wide) => SingleChildScrollView(
        scrollDirection: wide ? Axis.vertical : Axis.horizontal,
        child: Wrap(
          children: [
            IconButton(
              tooltip: '软键盘',
              icon: const Icon(Icons.keyboard_outlined),
              onPressed: widget.keyboard,
            ),
            for (final key in const {
              'Esc': 'ESCAPE',
              'Tab': 'TAB',
              'Enter': 'ENTER',
              '←': 'LEFT',
              '↑': 'UP',
              '↓': 'DOWN',
              '→': 'RIGHT',
              'Del': 'DELETE',
              'PgUp': 'PRIOR',
              'PgDn': 'NEXT',
            }.entries)
              TextButton(
                onPressed: () => widget.keyPress('VK_${key.value}'),
                child: Text(key.key),
              ),
            for (final key in const ['C', 'V', 'A', 'Z', 'S'])
              TextButton(
                onPressed: () => widget.shortcut('VK_$key'),
                child: Text(widget.macHost ? 'Cmd+$key' : 'Ctrl+$key'),
              ),
          ],
        ),
      );

  @override
  Widget build(BuildContext context) => LayoutBuilder(builder: (context, box) {
        final wide = box.maxWidth >= 640 && box.maxHeight >= 240;
        return Align(
          alignment: Alignment.bottomRight,
          child: Padding(
            padding: const EdgeInsets.all(8),
            child: Material(
              elevation: 3,
              borderRadius: BorderRadius.circular(18),
              color: const Color(0xfff9fcff),
              textStyle:
                  const TextStyle(color: Color(0xff194466), fontSize: 14),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (_expanded && box.maxHeight >= 150)
                    SizedBox(
                      height: (box.maxHeight - 20).clamp(130, 210),
                      width: (box.maxWidth - 72).clamp(0, wide ? 580 : 360),
                      child: Padding(
                        padding: const EdgeInsets.all(6),
                        child: wide
                            ? Row(children: [
                                Expanded(child: _pad()),
                                SizedBox(width: 210, child: _keys(true)),
                              ])
                            : Column(children: [
                                Expanded(child: _pad()),
                                _keys(false),
                              ]),
                      ),
                    ),
                  Semantics(
                    container: true,
                    child: IconButton(
                      tooltip: _expanded ? '收起触控板' : '触控板与快捷键',
                      color: const Color(0xff1465b0),
                      icon: Icon(
                        _expanded ? Icons.close : Icons.touch_app_outlined,
                        semanticLabel: _expanded ? '收起触控板' : '触控板与快捷键',
                      ),
                      onPressed: () {
                        _reset();
                        setState(() => _expanded = !_expanded);
                      },
                    ),
                  ),
                ],
              ),
            ),
          ),
        );
      });
}
