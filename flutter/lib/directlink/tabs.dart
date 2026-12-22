import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';

import '../common.dart' show connect, gFFI;
import '../common/shared_state.dart';
import '../common/widgets/dialog.dart';
import '../desktop/pages/remote_page.dart';
import '../desktop/widgets/remote_toolbar.dart';
import '../desktop/widgets/tabbar_widget.dart';
import '../models/model.dart';
import '../models/platform_model.dart';
import '../models/state_model.dart';
import 'controller.dart';
import 'id_connect.dart';
import 'page.dart';

Widget directLinkScope(Widget child) =>
    ChangeNotifierProvider(create: (_) => DirectLinkController(), child: child);

// Read the same native ID and registration state as Home. An ID session
// must never join a private network or reuse a trusted-device grant.
Widget _idConnect() {
  final model = gFFI.serverModel;
  return ListenableBuilder(
    listenable: model,
    builder: (context, _) {
      final stopped = Get.find<RxBool>(tag: 'stop-service');
      return Obx(() => IdConnect(
            localId: bind.isOutgoingOnly() ? null : model.serverId.text,
            ready: !stopped.value && model.connectStatus == 1,
            onConnect: bind.isIncomingOnly()
                ? null
                : (id) async {
                    await connect(context, id);
                  },
          ));
    },
  );
}

void installDirectLinkTab(DesktopTabController tabs) {
  const home = 'DirectLink';
  final previousSelection = tabs.onSelected;
  tabs.onSelected = (id) {
    previousSelection?.call(id);
    if (tabs.widget(id) is RemotePage && Get.isRegistered<FFI>(tag: id)) {
      bind.setCurSessionId(sessionId: Get.find<FFI>(tag: id).sessionId);
      UnreadChatCountState.find(id).value = 0;
    }
  };
  final previousRemoval = tabs.onRemoved;
  tabs.onRemoved = (index, id) {
    previousRemoval?.call(index, id);
    if (id.startsWith('directlink-')) {
      ConnectionTypeState.delete(id);
      stateGlobal.relativeMouseModeState.remove(id);
    }
  };
  tabs.add(TabInfo(
      key: home,
      label: home,
      selectedIcon: Icons.hub,
      unselectedIcon: Icons.hub_outlined,
      closable: false,
      page: DirectLinkPage(
          key: const ValueKey(home),
          idConnect: _idConnect(),
          openSession: (alias, name) {
            if (tabs.jumpToByKey(alias)) return;
            ConnectionTypeState.init(alias);
            tabs.add(TabInfo(
                key: alias,
                label: name,
                selectedIcon: Icons.desktop_windows,
                unselectedIcon: Icons.desktop_windows_outlined,
                onTabCloseButton: () async {
                  if (!await desktopTryShowTabAuditDialogCloseCancelled(
                      id: alias, tabController: tabs)) {
                    tabs.closeBy(alias);
                  }
                },
                page: RemotePage(
                    key: ValueKey(alias),
                    id: alias,
                    toolbarState: ToolbarState(),
                    tabController: tabs)));
          },
          onLeave: () {
            final sessions = tabs.state.value.tabs
                .where((tab) => tab.key.startsWith('directlink-'))
                .toList();
            for (final tab in sessions) {
              tabs.closeBy(tab.key);
            }
            tabs.jumpToByKey(home);
          })));
}
