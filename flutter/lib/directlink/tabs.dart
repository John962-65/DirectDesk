import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';

import '../common.dart' show gFFI;
import '../common/shared_state.dart';
import '../common/widgets/dialog.dart';
import '../desktop/pages/remote_page.dart';
import '../desktop/widgets/remote_toolbar.dart';
import '../desktop/widgets/tabbar_widget.dart';
import '../models/model.dart';
import '../models/platform_model.dart';
import '../models/state_model.dart';
import 'backend.dart';
import 'controller.dart';
import 'id_connect.dart';
import 'models.dart';
import 'page.dart';
import 'session_metrics.dart';

Widget directLinkScope(Widget child) =>
    ChangeNotifierProvider(create: (_) => DirectLinkController(), child: child);

Widget _idConnect(void Function(String, String) open) {
  final model = gFFI.serverModel;
  return ListenableBuilder(
    listenable: Listenable.merge([model, gFFI.recentPeersModel]),
    builder: (context, _) {
      final stopped = Get.find<RxBool>(tag: 'stop-service');
      return Obx(() => IdConnect(
            localId: bind.isOutgoingOnly() ? null : model.serverId.text,
            recentIds: gFFI.recentPeersModel.peers
                .where((peer) => peer.sameServer != false)
                .map((peer) => peer.id),
            ready: !stopped.value && model.connectStatus == 1,
            onConnect: bind.isIncomingOnly()
                ? null
                : (id) async {
                    open(id, id);
                  },
          ));
    },
  );
}

// The main window can close without disposing its embedded RemotePages.
// Detach their native event streams while the Dart VM is still available.
Future<void> shutdownDirectLinkTabs() async {
  try {
    if (!Get.isRegistered<DesktopTabController>()) return;
    final tabs = Get.find<DesktopTabController>();
    if (tabs.tabType != DesktopTabType.main) return;
    await Future.wait([
      for (final tab in tabs.state.value.tabs)
        if (tab.page is RemotePage && Get.isRegistered<FFI>(tag: tab.key))
          bind.sessionClose(sessionId: Get.find<FFI>(tag: tab.key).sessionId),
    ]);
  } catch (_) {
    debugPrint('Unable to detach a desktop session during shutdown');
  } finally {
    await DirectLinkBackend.shutdown();
  }
}

void installDirectLinkTab(DesktopTabController tabs) {
  const home = 'DirectLink';
  final previousSelection = tabs.onSelected;
  tabs.onSelected = (id) {
    previousSelection?.call(id);
    if (id == home && !bind.isIncomingOnly()) {
      bind.mainLoadRecentPeers();
    }
    if (tabs.widget(id) is RemotePage && Get.isRegistered<FFI>(tag: id)) {
      bind.setCurSessionId(sessionId: Get.find<FFI>(tag: id).sessionId);
      UnreadChatCountState.find(id).value = 0;
    }
  };
  final previousRemoval = tabs.onRemoved;
  tabs.onRemoved = (index, id) {
    previousRemoval?.call(index, id);
    if (Get.isRegistered<ConnectionType>(tag: ConnectionTypeState.tag(id))) {
      ConnectionTypeState.delete(id);
      stateGlobal.relativeMouseModeState.remove(id);
    }
  };
  void openSession(String alias, String name) {
    for (final tab in tabs.state.value.tabs) {
      if (tab.page is RemotePage && _privateAlias(tab.key) == alias) {
        tabs.jumpToByKey(tab.key);
        return;
      }
    }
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
  }

  tabs.add(TabInfo(
      key: home,
      label: home,
      selectedIcon: Icons.hub,
      unselectedIcon: Icons.hub_outlined,
      closable: false,
      page: DirectLinkPage(
          key: const ValueKey(home),
          idConnect: _idConnect(openSession),
          openSession: openSession,
          onLeave: () {
            final sessions = tabs.state.value.tabs
                .where((tab) =>
                    tab.page is RemotePage && _privateAlias(tab.key) != null)
                .toList();
            for (final tab in sessions) {
              tabs.closeBy(tab.key);
            }
            tabs.jumpToByKey(home);
          })));
}

String? _privateAlias(String key) {
  if (key.startsWith('directlink-')) return key;
  if (!Get.isRegistered<FFI>(tag: key)) return null;
  return Get.find<FFI>(tag: key).ffiModel.directLinkAlias;
}

Widget directLinkTabLabel(
    String key, Widget icon, Widget label, TabThemeConf theme) {
  Widget title(Widget leading) => Row(
      mainAxisAlignment: MainAxisAlignment.center,
      children: [leading, Flexible(child: label)]);
  if (!Get.isRegistered<ConnectionType>(tag: ConnectionTypeState.tag(key))) {
    return title(icon);
  }
  Widget badge(String text, String detail) => Tooltip(
      message: detail,
      child: Padding(
          padding: const EdgeInsets.only(right: 5),
          child: Text(text,
              style:
                  const TextStyle(fontSize: 11, fontWeight: FontWeight.w600))));
  return Obx(() {
    final type = ConnectionTypeState.find(key);
    if (!type.isValid()) return title(icon);
    final alias = _privateAlias(key);
    final secure = type.secure.value == ConnectionType.strSecure;
    final transport = type.stream_type.value;
    final direct = type.direct.value == ConnectionType.strDirect;
    if (alias == null) {
      final path = direct ? '直连' : '中继';
      final detail = '原生 ID · $path · $transport · ${secure ? "已加密" : "未加密"}';
      if (direct || !Get.isRegistered<FFI>(tag: key)) {
        return title(badge(path, detail));
      }
      final session = Get.find<FFI>(tag: key);
      return ListenableBuilder(
        listenable: session.qualityMonitorModel,
        builder: (context, _) {
          final trial = RouteTrial.fromEvent(session.ffiModel.directLinkTrial);
          return title(badge(
              path,
              trial == null
                  ? detail
                  : '$detail\nDirectLink · ${trial.summary}'));
        },
      );
    }
    return Builder(
        builder: (context) =>
            ValueListenableBuilder<Map<String, DirectLinkPath>>(
                valueListenable:
                    context.read<DirectLinkController>().sessionPeers,
                builder: (context, peers, _) {
                  final path = peers[alias];
                  return title(badge(path?.shortLabel ?? '待确认',
                      'DirectLink · ${path?.label ?? "链路未知"} · ${path?.latencyText ?? "—"}'));
                }));
  });
}
