import 'package:flutter/material.dart';
import 'package:provider/provider.dart';
import 'package:url_launcher/url_launcher.dart';

import 'acceleration_page.dart';
import 'controller.dart';
import 'devices_page.dart';
import 'diagnostics_page.dart';
import 'models.dart';
import 'pairing_page.dart';

class DirectLinkPage extends StatefulWidget {
  final DirectLinkController? controller;
  final Widget? idConnect;

  final void Function(String alias, String name) openSession;
  final VoidCallback onLeave;

  const DirectLinkPage(
      {super.key,
      this.controller,
      this.idConnect,
      required this.openSession,
      required this.onLeave});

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
    return AnimatedBuilder(
      animation: controller,
      builder: (context, _) {
        return Scaffold(
          backgroundColor: Theme.of(context).scaffoldBackgroundColor,
          body: Row(
            children: [
              _Navigation(controller: controller),
              const VerticalDivider(width: 1),
              Expanded(child: _content(context)),
            ],
          ),
        );
      },
    );
  }

  Widget _content(BuildContext context) {
    final page = switch (controller.section) {
      DirectLinkSection.devices => DevicesPage(
          controller: controller,
          openSession: widget.openSession,
          idConnect: widget.idConnect),
      DirectLinkSection.pairing =>
        PairingPage(controller: controller, onLeave: widget.onLeave),
      DirectLinkSection.acceleration =>
        AccelerationPage(controller: controller),
      DirectLinkSection.diagnostics => DiagnosticsPage(controller: controller),
    };
    return Column(
      children: [
        if (controller.error != null)
          MaterialBanner(
            content: Text(controller.error!),
            leading: const Icon(Icons.info_outline),
            actions: [
              TextButton(
                onPressed: controller.clearError,
                child: const Text('关闭'),
              ),
            ],
          ),
        Expanded(child: page),
      ],
    );
  }
}

class _Navigation extends StatelessWidget {
  final DirectLinkController controller;

  const _Navigation({required this.controller});

  @override
  Widget build(BuildContext context) {
    final selected = controller.section.index;
    return Container(
      width: 112,
      color: Theme.of(context).colorScheme.surface,
      child: Column(
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(8, 18, 6, 12),
            child: Row(
              children: [
                Icon(Icons.hub, color: Theme.of(context).colorScheme.primary),
                const SizedBox(width: 6),
                const Expanded(
                  child: FittedBox(
                    fit: BoxFit.scaleDown,
                    child: Text(
                      'DirectLink',
                      style: TextStyle(fontWeight: FontWeight.w700),
                    ),
                  ),
                ),
              ],
            ),
          ),
          Expanded(
            child: NavigationRail(
              selectedIndex: selected,
              onDestinationSelected: (index) => controller.select(
                DirectLinkSection.values[index],
              ),
              labelType: NavigationRailLabelType.all,
              backgroundColor: Colors.transparent,
              destinations: const [
                NavigationRailDestination(
                  icon: Icon(Icons.devices_outlined),
                  selectedIcon: Icon(Icons.devices),
                  label: Text('设备'),
                ),
                NavigationRailDestination(
                  icon: Icon(Icons.qr_code_2_outlined),
                  selectedIcon: Icon(Icons.qr_code_2),
                  label: Text('配对与网络'),
                ),
                NavigationRailDestination(
                  icon: Icon(Icons.speed_outlined),
                  selectedIcon: Icon(Icons.speed),
                  label: Text('代理与加速'),
                ),
                NavigationRailDestination(
                  icon: Icon(Icons.network_check_outlined),
                  selectedIcon: Icon(Icons.network_check),
                  label: Text('网络诊断'),
                ),
              ],
            ),
          ),
          TextButton(
            onPressed: () => launchUrl(Uri.https('github.com',
                '/John962-65/DirectDesk/tree/${const String.fromEnvironment('DIRECTDESK_REVISION', defaultValue: 'main')}')),
            child: const Text('项目源码'),
          ),
          Padding(
            padding: const EdgeInsets.all(12),
            child: Text(
              controller.status.label,
              style: Theme.of(context).textTheme.bodySmall,
            ),
          ),
        ],
      ),
    );
  }
}
