import 'dart:async';

import 'package:flutter/foundation.dart';

import 'backend.dart';
import 'models.dart';

class DirectLinkController extends ChangeNotifier {
  final DirectLinkBackend api;
  DirectLinkController({DirectLinkBackend? api})
      : api = api ?? DirectLinkBackend();

  DirectLinkSection section = DirectLinkSection.devices;
  DirectLinkSection? parent;
  List<DirectLinkDevice> devices = [];

  // Keep the native ordering within each group. Never rank by latency, which
  // could move a card under the mouse between a press and a release.
  Iterable<DirectLinkDevice> get homeDevices => devices
      .where((device) => device.path.usable)
      .followedBy(devices.where((device) => !device.path.usable))
      .take(4);

  // The quality monitor shares the main window's single native event stream.
  final _sessionPeers = ValueNotifier<Map<String, DirectLinkPath>>(const {});
  ValueListenable<Map<String, DirectLinkPath>> get sessionPeers =>
      _sessionPeers;
  DirectLinkStatus status = const DirectLinkStatus('loading', false);
  DirectLinkAcceleration? acceleration;
  Json? diagnostics;
  String? pairingCode, error;
  bool busy = false, trustEnabled = false, trustLoaded = false;
  List<String> trustedDevices = [];
  List<String> wakeControllers = [];
  bool _loading = false, _disposed = false, _refreshPending = false;
  int _revision = 0, _eventCount = 0;
  static const _statusError = '暂时无法读取本地网络状态，可以刷新重试。';
  Timer? _poll, _hide;
  StreamSubscription<Json>? _events;

  void initialize() {
    if (_poll != null) return;
    _events = api.events.listen((value) {
      _eventCount++;
      final previous = _sessionPeers.value;
      _snapshot(value);
      if (!identical(previous, _sessionPeers.value) &&
          section.needsPeers &&
          _needDetails &&
          !_loading) {
        unawaited(refresh());
      }
    }, onError: (_) {/* Polling also reads status. */});
    // Names and OS are private metadata omitted from the status stream.
    // Re-read them on arrival, explicit refresh and occasionally for renames.
    _poll = Timer.periodic(const Duration(seconds: 4),
        (timer) => refresh(readNames: timer.tick % 8 == 0));
    unawaited(refresh());
  }

  bool get _needDetails =>
      _sessionPeers.value.length != devices.length ||
      devices.any((device) => !_sessionPeers.value.containsKey(device.alias));

  List<DirectLinkDevice> _liveDevices(Iterable<DirectLinkDevice> list) => [
        for (final device in list)
          if (_sessionPeers.value[device.alias] case final path?)
            DirectLinkDevice.withPath(device, path),
      ];

  void _snapshot(Json value) {
    if (_disposed) return;
    final next = DirectLinkStatus.fromJson(value);
    final changed = status.phase != next.phase ||
        status.controlled != next.controlled ||
        status.managed != next.managed;
    status = next;
    final peers = value['runtime']['peers'] as List?;
    final paths = <String, DirectLinkPath>{
      if (next.online && peers != null)
        for (final peer in peers.whereType<Json>())
          'directlink-${peer['device']}': DirectLinkPath.fromJson(peer),
    };
    final pathsChanged = !mapEquals(_sessionPeers.value, paths);
    if (pathsChanged) {
      _sessionPeers.value = paths;
      devices = _liveDevices(devices);
    }
    if (!next.online) {
      trustLoaded = false;
      devices = [];
    }
    if (next.phase == 'unpaired' && changed) {
      _clearNetwork();
    }
    if (changed || pathsChanged && section.needsPeers) {
      notifyListeners();
    }
  }

  void _clearNetwork() {
    _hide?.cancel();
    _sessionPeers.value = const {};
    pairingCode = null;
    acceleration = null;
    diagnostics = null;
    trustEnabled = false;
    trustLoaded = false;
    trustedDevices = [];
    wakeControllers = [];
    devices = [];
  }

  Future<void> refresh({bool readNames = true}) async {
    if (busy || _disposed) return;
    if (_loading) {
      if (readNames) _refreshPending = true;
      return;
    }
    _loading = true;
    final revision = _revision;
    bool current() => !_disposed && revision == _revision;
    try {
      final events = _eventCount;
      final snapshot = await api.status();
      if (!current()) return;
      if (_eventCount == events) _snapshot(snapshot);
      if (status.online && section.needsPeers) {
        if (readNames || _needDetails || snapshot['runtime']['peers'] == null) {
          final paths = _sessionPeers.value;
          final list = (await api.listPeers()).map(DirectLinkDevice.fromJson);
          if (!current() || !status.online) return;
          // A delayed response must not resurrect a departed device or an
          // obsolete P2P path after a newer native event revoked it.
          devices = identical(paths, _sessionPeers.value)
              ? list.toList()
              : _liveDevices(list);
        }
        if (section == DirectLinkSection.access ||
            section == DirectLinkSection.wake) {
          final policy = await api.trustStatus();
          if (current() && status.online) {
            trustEnabled = policy['enabled'] == true;
            trustedDevices = (policy['devices'] as List).cast<String>();
            wakeControllers = (policy['wake_controllers'] as List? ?? const [])
                .cast<String>();
            trustLoaded = true;
          }
        }
      } else if (status.online && section == DirectLinkSection.acceleration) {
        final result = await api.acceleration();
        if (current() && status.online) {
          acceleration = DirectLinkAcceleration.fromJson(result);
        }
      }
      if (current() && error == _statusError) error = null;
    } catch (_) {
      if (current()) {
        _sessionPeers.value = const {};
        devices = [];
        acceleration = null;
        trustLoaded = false;
        error = _statusError;
      }
    } finally {
      _loading = false;
      if (current()) notifyListeners();
      if (_refreshPending) {
        _refreshPending = false;
        unawaited(refresh());
      }
    }
  }

  Future<bool> run(Future<void> Function() action, {String? failure}) async {
    if (busy || _disposed) return false;
    busy = true;
    _revision++;
    error = null;
    notifyListeners();
    try {
      await action();
      return true;
    } catch (_) {
      error = failure ?? '操作未完成，请检查隧道状态后重试。';
      return false;
    } finally {
      busy = false;
      if (!_disposed) {
        notifyListeners();
        unawaited(refresh());
      }
    }
  }

  void _reveal(String code) {
    if (_disposed || section != DirectLinkSection.pairing) return;
    _hide?.cancel();
    pairingCode = code;
    _hide = Timer(const Duration(seconds: 60), hideInvite);
  }

  void hideInvite() {
    _hide?.cancel();
    if (pairingCode == null || _disposed) return;
    pairingCode = null;
    notifyListeners();
  }

  Future<bool> createNetwork(String name, String mode, List<String> seeds) =>
      run(() async => _reveal(await api.pairCreate(name, mode, seeds: seeds)),
          failure: '创建失败，请检查网络名、信令地址及系统凭据库。');
  Future<bool> loadPairingCode() =>
      run(() async => _reveal(await api.pairCode()));
  Future<bool> joinNetwork(String code) =>
      run(() => api.pairJoin(code), failure: '加入失败，请检查配对码及系统凭据库。');
  Future<bool> leaveNetwork() => run(() async {
        await api.leaveNetwork();
        if (_disposed) return;
        _clearNetwork();
        status = const DirectLinkStatus('unpaired', false);
      });

  Future<bool> setControlled(bool enabled) =>
      run(() => api.setControlled(enabled));
  Future<bool> forceDisconnect() => run(api.forceDisconnect);
  Future<bool> setSignaling(
          DirectLinkAcceleration previous, String mode, List<String> seeds) =>
      run(() async {
        final current =
            DirectLinkAcceleration.fromJson(await api.acceleration());
        if (current.mode != previous.mode ||
            !listEquals(current.relays, previous.relays)) {
          throw StateError('Signaling changed while editing');
        }
        await api.setSignaling(mode, seeds, current.transport);
        if (_disposed) return;
        hideInvite();
        diagnostics = null;
        acceleration = null;
        devices = [];
        _sessionPeers.value = const {};
      }, failure: '信令设置未应用，请检查节点地址和当前模式后重试。');

  Future<bool> setOption(String key, Object value) => run(() async {
        final current = await api.acceleration();
        await api.setAcceleration({...current['options'] as Json, key: value});
        acceleration =
            DirectLinkAcceleration.fromJson(await api.acceleration());
      }, failure: '加速设置未应用，请检查输入及隧道状态。');

  Future<bool> diagnose() => run(() async {
        diagnostics = await api.diagnose();
      });
  void clearError() {
    error = null;
    notifyListeners();
  }

  void select(DirectLinkSection value) {
    if (section == value) return;
    parent = switch (value) {
      DirectLinkSection.devices ||
      DirectLinkSection.library ||
      DirectLinkSection.lanScreen ||
      DirectLinkSection.settings =>
        null,
      DirectLinkSection.contacts => DirectLinkSection.library,
      DirectLinkSection.wake ||
      DirectLinkSection.pairing =>
        section == DirectLinkSection.devices ||
                section == DirectLinkSection.library
            ? section
            : DirectLinkSection.settings,
      _ => DirectLinkSection.settings,
    };
    section = value;
    _revision++;
    if (value == DirectLinkSection.access || value == DirectLinkSection.wake) {
      trustLoaded = false;
    }
    hideInvite();
    notifyListeners();
    unawaited(refresh());
  }

  @override
  void dispose() {
    _disposed = true;
    _events?.cancel();
    _poll?.cancel();
    _clearNetwork();
    _sessionPeers.dispose();
    super.dispose();
  }
}
