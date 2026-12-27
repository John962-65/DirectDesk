import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';

import '../common.dart' show gFFI, connect, start_service, translate;
import '../common/formatter/id_formatter.dart';
import '../common/widgets/peer_tab_page.dart';
import '../consts.dart' show kTabLabelHomePage;
import '../desktop/pages/desktop_setting_page.dart';
import '../models/server_model.dart' show kUsePermanentPassword;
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
import 'lan_files.dart';
import 'models.dart';
import 'page.dart';
import 'session_metrics.dart';

Widget directLinkScope(Widget child) => ChangeNotifierProvider(
    create: (_) => DirectLinkController(), child: LanDropHost(child: child));

Widget _idConnect(void Function(String, String, {String loginMethod}) open,
    VoidCallback? openSecurity) {
  final model = gFFI.serverModel;
  final tabs = Get.find<DesktopTabController>();
  return ListenableBuilder(
    listenable: Listenable.merge([model, model.serverId]),
    builder: (context, _) {
      final stopped = Get.find<RxBool>(tag: 'stop-service');
      return Obx(() {
        final ready = !stopped.value && model.connectStatus == 1;
        final reason = model.approveMode == 'click'
            ? '仅点击确认'
            : model.verificationMethod == kUsePermanentPassword
                ? '使用固定密码'
                : null;
        // PageView keeps Home mounted when a session or Settings is selected.
        // Remove the displayed secret as soon as the selected tab changes.
        final state = tabs.state.value;
        final home = state.tabs.elementAtOrNull(state.selected)?.key ==
            kTabLabelHomePage;
        final password = model.serverPasswd.text;
        return IdConnect(
          localId: bind.isOutgoingOnly() ? null : model.serverId.text,
          ready: ready,
          access: stopped.value
              ? Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                  const Text('服务已停止'),
                  TextButton.icon(
                    onPressed: () => start_service(true),
                    icon: const Icon(Icons.play_arrow_outlined),
                    label: const Text('启动服务'),
                  ),
                ])
              : TemporaryAccess(
                  password: home &&
                          password != '-' &&
                          password != translate('Generating ...')
                      ? password
                      : null,
                  reason: reason,
                  onRefresh: () => bind.mainUpdateTemporaryPassword(),
                  onSettings: openSecurity,
                ),
          onConnect: (id) async => open(id, id),
          onAction: (id, action) async {
            if (action == ConnectionAction.approve) {
              open(id, id, loginMethod: 'request-approval');
              return;
            }
            await connect(
              context,
              id,
              loginMethod: action.approval ? 'request-approval' : '',
              isFileTransfer: action == ConnectionAction.files ||
                  action == ConnectionAction.approveFiles,
              isViewCamera: action == ConnectionAction.camera ||
                  action == ConnectionAction.approveCamera,
              isTerminal: action == ConnectionAction.terminal ||
                  action == ConnectionAction.approveTerminal,
              isTcpTunneling: action == ConnectionAction.tunnel ||
                  action == ConnectionAction.approveTunnel,
            );
          },
        );
      });
    },
  );
}

class _Recent extends StatelessWidget {
  final void Function(String, String) open;
  const _Recent(this.open);

  @override
  Widget build(BuildContext context) {
    final recent = gFFI.recentPeersModel;
    final server = gFFI.serverModel;
    return ListenableBuilder(
      listenable: Listenable.merge([recent, server.serverId]),
      builder: (context, _) {
        final controller = context.watch<DirectLinkController>();
        // Only a signed ID-to-private handoff can correlate an ID with a card.
        // Duplicate hostnames are common and must never determine the target.
        final visible = controller.homeDevices
            .where((device) => device.path.usable)
            .map((device) => device.alias)
            .toSet();
        final choices = <String, String?>{};
        final seen = {deviceId(server.serverId.text)?.toLowerCase()};
        for (final peer in recent.peers) {
          final id = deviceId(peer.id);
          if (peer.sameServer == false ||
              id == null ||
              !seen.add(id.toLowerCase()) ||
              visible.contains(_privateAlias(id))) {
            continue;
          }
          choices[id] = recentDeviceName(id, peer.alias, peer.hostname);
          if (choices.length == 5) break;
        }
        if (choices.isEmpty) return const SizedBox.shrink();
        final colors = Theme.of(context).colorScheme;
        return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          const SizedBox(height: 14),
          const Text('最近连接',
              style: TextStyle(fontWeight: FontWeight.w600, fontSize: 17)),
          const SizedBox(height: 8),
          Card(
              child: Column(children: [
            for (final entry in choices.entries)
              ListTile(
                leading: Icon(Icons.history, color: colors.onSurfaceVariant),
                title: Text(entry.value ?? formatID(entry.key),
                    overflow: TextOverflow.ellipsis,
                    maxLines: 1,
                    style: const TextStyle(fontWeight: FontWeight.w500)),
                subtitle:
                    entry.value == null ? null : Text(formatID(entry.key)),
                trailing: const Icon(Icons.arrow_forward_rounded),
                onTap: () => open(entry.key, entry.key),
              ),
          ])),
        ]);
      },
    );
  }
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

void installDirectDeskTabs(DesktopTabController tabs) {
  const home = kTabLabelHomePage;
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
  if (!bind.isIncomingOnly()) bind.mainLoadRecentPeers();
}

Widget directDeskHome({required Widget notices, required Widget permissions}) {
  final tabs = Get.find<DesktopTabController>();
  final openSecurity =
      DesktopSettingPage.tabKeys.contains(SettingsTabKey.safety)
          ? () => DesktopSettingPage.switch2page(SettingsTabKey.safety)
          : null;
  void openSession(String alias, String name, {String loginMethod = ''}) {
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
            loginMethod: loginMethod,
            toolbarState: ToolbarState(),
            tabController: tabs)));
  }

  return DirectLinkPage(
    key: const ValueKey(kTabLabelHomePage),
    idConnect: _idConnect(openSession, openSecurity),
    recent: _Recent(openSession),
    contacts: const PeerTabPage(),
    notices: notices,
    permissions: permissions,
    outgoingOnly: bind.isOutgoingOnly(),
    openSettings: bind.isDisableSettings()
        ? null
        : () =>
            DesktopSettingPage.switch2page(DesktopSettingPage.tabKeys.first),
    openSecurity: openSecurity,
    openSession: openSession,
    onLeave: () {
      final sessions = tabs.state.value.tabs
          .where(
              (tab) => tab.page is RemotePage && _privateAlias(tab.key) != null)
          .toList();
      for (final tab in sessions) {
        tabs.closeBy(tab.key);
      }
      tabs.jumpToByKey(kTabLabelHomePage);
    },
  );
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
