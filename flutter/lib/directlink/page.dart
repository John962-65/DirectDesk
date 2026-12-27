import 'package:flutter/material.dart';
import 'package:provider/provider.dart';

import 'acceleration_page.dart';
import 'controller.dart';
import 'devices_page.dart';
import 'diagnostics_page.dart';
import 'models.dart';
import 'lan_screen.dart';
import 'pairing_page.dart';
import 'settings_page.dart';
import 'wake_panel.dart';

class DirectLinkPage extends StatefulWidget {
  final DirectLinkController? controller;
  final Widget? idConnect, recent, contacts, notices, permissions;
  final VoidCallback? openSettings, openSecurity;
  final void Function(String alias, String name) openSession;
  final VoidCallback onLeave;
  final bool outgoingOnly;

  const DirectLinkPage({
    super.key,
    this.controller,
    this.idConnect,
    this.recent,
    this.contacts,
    this.notices,
    this.permissions,
    this.openSettings,
    this.openSecurity,
    this.outgoingOnly = false,
    required this.openSession,
    required this.onLeave,
  });

  @override
  State<DirectLinkPage> createState() => _DirectLinkPageState();
}

class _DirectLinkPageState extends State<DirectLinkPage>
    with AutomaticKeepAliveClientMixin {
  @override
  bool get wantKeepAlive => true;
  late final DirectLinkController controller;
  late final bool ownsController;

  @override
  void initState() {
    super.initState();
    final shared = widget.controller ?? context.read<DirectLinkController?>();
    controller = shared ?? DirectLinkController();
    ownsController = shared == null;
    controller.initialize();
  }

  @override
  void dispose() {
    if (ownsController) controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    super.build(context);
    final base = Theme.of(context);
    final dark = base.brightness == Brightness.dark;
    final colors = base.colorScheme.copyWith(
      primary: dark ? const Color(0xff86b3ff) : const Color(0xff205edb),
      onPrimary: dark ? const Color(0xff102348) : Colors.white,
      surface: dark ? const Color(0xff202632) : Colors.white,
      onSurface: dark ? const Color(0xffedf2fc) : const Color(0xff17243b),
      onSurfaceVariant:
          dark ? const Color(0xffafbdd3) : const Color(0xff546681),
      outlineVariant: dark ? const Color(0xff384357) : const Color(0xffdce4ef),
    );
    final theme = base.copyWith(
      colorScheme: colors,
      dividerColor: colors.outlineVariant,
      hoverColor: colors.primary.withOpacity(0.06),
      focusColor: colors.primary.withOpacity(0.08),
      scaffoldBackgroundColor:
          dark ? const Color(0xff161c27) : const Color(0xfff5f7fb),
      textTheme: base.textTheme
          .apply(bodyColor: colors.onSurface, displayColor: colors.onSurface),
      cardTheme: CardTheme(
        elevation: 0,
        color: colors.surface,
        surfaceTintColor: Colors.transparent,
        margin: const EdgeInsets.symmetric(vertical: 4),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(13),
          side: BorderSide(color: colors.outlineVariant),
        ),
      ),
      filledButtonTheme: FilledButtonThemeData(
          style: FilledButton.styleFrom(
        backgroundColor: colors.primary,
        foregroundColor: colors.onPrimary,
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(9)),
      )),
      textButtonTheme: TextButtonThemeData(
          style: TextButton.styleFrom(foregroundColor: colors.primary)),
      iconTheme: IconThemeData(color: colors.onSurfaceVariant, size: 20),
    );
    return Theme(
      data: theme,
      child: AnimatedBuilder(
        animation: controller,
        builder: (context, _) => Scaffold(
          body: Row(children: [
            _Navigation(controller: controller),
            const VerticalDivider(width: 1),
            Expanded(
                child: Align(
              alignment: Alignment.topCenter,
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 1000),
                child: _content(context),
              ),
            )),
          ]),
        ),
      ),
    );
  }

  Widget _content(BuildContext context) {
    final section = controller.section;
    final body = switch (section) {
      DirectLinkSection.devices || DirectLinkSection.library => DevicesPage(
          controller: controller,
          openSession: widget.openSession,
          idConnect: widget.idConnect,
          recent: widget.recent,
          notices: widget.notices,
          hasContacts: widget.contacts != null,
        ),
      DirectLinkSection.contacts => Padding(
          padding: const EdgeInsets.symmetric(horizontal: 14),
          child: widget.contacts,
        ),
      DirectLinkSection.lanScreen => LanScreenPage(api: controller.api),
      DirectLinkSection.settings =>
        SettingsPage(controller: controller, openSettings: widget.openSettings),
      DirectLinkSection.access => AccessPage(
          controller: controller,
          openSecurity: widget.openSecurity,
          outgoingOnly: widget.outgoingOnly,
          permissions: widget.permissions),
      DirectLinkSection.pairing =>
        PairingPage(controller: controller, onLeave: widget.onLeave),
      DirectLinkSection.acceleration =>
        AccelerationPage(controller: controller),
      DirectLinkSection.diagnostics => DiagnosticsPage(controller: controller),
      DirectLinkSection.wake => ListView(
          padding: const EdgeInsets.all(20),
          children: [WakePanel(controller: controller, expanded: true)]),
    };
    final parent = controller.parent;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (parent != null)
          Padding(
            padding: const EdgeInsets.fromLTRB(10, 8, 0, 0),
            child: TextButton.icon(
              onPressed: () => controller.select(parent),
              icon: const Icon(Icons.arrow_back, size: 18),
              label: Text(switch (parent) {
                DirectLinkSection.devices => '返回远程控制',
                DirectLinkSection.library => '返回我的设备',
                _ => '返回设置',
              }),
            ),
          ),
        if (controller.error != null && section != DirectLinkSection.lanScreen)
          MaterialBanner(
            content: Text(controller.error!),
            leading: const Icon(Icons.info_outline),
            actions: [
              TextButton(
                  onPressed: controller.refresh, child: const Text('刷新')),
              TextButton(
                  onPressed: controller.clearError, child: const Text('关闭')),
            ],
          ),
        Expanded(child: KeyedSubtree(key: ValueKey(section), child: body)),
      ],
    );
  }
}

class _Navigation extends StatelessWidget {
  final DirectLinkController controller;
  const _Navigation({required this.controller});

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    final compact = MediaQuery.sizeOf(context).width < 680;
    final active = controller.parent ?? controller.section;
    Widget nav(DirectLinkSection section, String text, IconData icon) {
      final selected = active == section;
      final color = selected ? colors.primary : colors.onSurfaceVariant;
      return Padding(
        padding: const EdgeInsets.only(bottom: 5),
        child: Semantics(
          selected: selected,
          button: true,
          child: Material(
            borderRadius: BorderRadius.circular(9),
            color:
                selected ? colors.primary.withOpacity(0.1) : Colors.transparent,
            child: InkWell(
              borderRadius: BorderRadius.circular(9),
              onTap: () => controller.select(section),
              child: Padding(
                padding: EdgeInsets.symmetric(
                    vertical: 13, horizontal: compact ? 2 : 14),
                child: Flex(
                  direction: compact ? Axis.vertical : Axis.horizontal,
                  children: [
                    Icon(icon, size: 20, color: color),
                    SizedBox(width: compact ? 0 : 10, height: compact ? 5 : 0),
                    Flexible(
                        flex: compact ? 0 : 1,
                        child: Text(text,
                            style: TextStyle(
                                color: color,
                                fontSize: compact ? 12 : 14,
                                fontWeight: selected
                                    ? FontWeight.w600
                                    : FontWeight.w500))),
                  ],
                ),
              ),
            ),
          ),
        ),
      );
    }

    return Container(
      width: compact ? 82 : 148,
      color: colors.surface,
      padding: EdgeInsets.symmetric(horizontal: compact ? 6 : 10),
      child: Column(children: [
        Expanded(
            child: ListView(padding: const EdgeInsets.only(top: 22), children: [
          Row(mainAxisAlignment: MainAxisAlignment.center, children: [
            Icon(Icons.desktop_windows_rounded,
                size: 22, color: colors.primary),
            if (!compact) ...[
              const SizedBox(width: 7),
              const Flexible(
                  child: FittedBox(
                      child: Text('DirectDesk',
                          style: TextStyle(
                              fontSize: 17, fontWeight: FontWeight.w700)))),
            ],
          ]),
          const SizedBox(height: 28),
          nav(DirectLinkSection.devices, '远程控制', Icons.connected_tv_rounded),
          nav(DirectLinkSection.library, '我的设备', Icons.devices_outlined),
          nav(DirectLinkSection.lanScreen, '局域网跨屏', Icons.mouse_outlined),
          nav(DirectLinkSection.settings, '设置', Icons.settings_outlined),
        ])),
        if (controller.status.paired || controller.status.managed)
          Tooltip(
            message:
                controller.status.managed ? '后台服务托管' : controller.status.label,
            child: Padding(
              padding: const EdgeInsets.only(bottom: 18),
              child: Wrap(
                  alignment: WrapAlignment.center,
                  spacing: 6,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Icon(Icons.circle,
                        size: 7,
                        color: controller.status.online
                            ? const Color(0xff16a278)
                            : colors.onSurfaceVariant),
                    Text(
                        controller.status.paired
                            ? controller.status.label
                            : '后台服务托管',
                        style: TextStyle(
                            fontSize: compact ? 11 : 12,
                            color: colors.onSurfaceVariant)),
                  ]),
            ),
          ),
      ]),
    );
  }
}
