import 'dart:convert';
import '../models/platform_model.dart';

/// Desktop API. Pairing codes must stay in the invite UI and out of telemetry.
class DirectLinkBackend {
  Future<dynamic> _call(String op,
      [Map<String, dynamic> fields = const {}]) async {
    final response =
        await bind.directlinkRequest(input: jsonEncode({'op': op, ...fields}));
    return jsonDecode(response);
  }

  Future<Map<String, dynamic>> lanScreen(String action,
      [Map<String, dynamic> fields = const {}]) async {
    final response = await bind.directlinkRequest(
        input: jsonEncode({
      'lan_screen': {'action': action, ...fields}
    }));
    return jsonDecode(response) as Map<String, dynamic>;
  }

  static Future<bool> launchedForLanScreen() async {
    try {
      return await bind.directlinkRequest(
              input: '{"lan_screen":{"action":"auto_launch"}}') ==
          'true';
    } catch (_) {
      return false;
    }
  }

  static Future<void> shutdown() async {
    try {
      await DirectLinkBackend()._call('shutdown');
    } catch (_) {
      // Startup failures and repeated close notifications also reach this hook.
    }
  }

  Future<void> start() async => await _call('start');
  Future<void> stop() async => await _call('stop');
  Future<Map<String, dynamic>> status() async => await _call('status');
  Stream<Map<String, dynamic>> get events => bind
      .directlinkEvents()
      .map((event) => jsonDecode(event) as Map<String, dynamic>);

  Future<String> pairCreate(String networkName, String mode,
          {List<String> seeds = const [], String? name}) async =>
      await _call('pair_create', {
        'network': {
          'network_name': networkName,
          'signaling': mode,
          'relay_urls': seeds
        },
        'name': name,
      });

  Future<void> copyPairCode() async => await _call('copy_pair_code');
  Future<String> pairCode() async => await _call('pair_code');
  Future<void> pairJoin(String code, {String? name}) async =>
      await _call('pair_join', {'code': code, 'name': name});
  Future<void> leaveNetwork() async => await _call('leave_network');
  Future<void> setSignaling(
          String mode, List<String> seeds, String transport) async =>
      await _call('set_signaling',
          {'mode': mode, 'relays': seeds, 'transport': transport});

  Future<List<Map<String, dynamic>>> listPeers() async =>
      (await _call('list_peers') as List).cast<Map<String, dynamic>>();
  Future<void> connectDirectlinkPeer(String peerId) async =>
      await _call('connect', {'peer': peerId});
  Future<String> sessionAlias(String peerId) async =>
      await _call('connect', {'peer': peerId, 'in_main_window': true});
  Future<void> releaseForward(String peerId, String service) async =>
      await _call('release', {'peer': peerId, 'service': service});
  Future<void> setControlled(bool enabled) async =>
      await _call('set_controlled', {'enabled': enabled});
  Future<Map<String, dynamic>> trustStatus() async =>
      await _call('trust_status');
  Future<void> wakeLocal(String mac) async =>
      await _call('wake_local', {'mac': mac});
  Future<void> allowWake(String peer, String key, String mac) async =>
      await _call('allow_wake', {'peer': peer, 'public_key': key, 'mac': mac});
  Future<void> revokeWake(String peer) async =>
      await _call('revoke_wake', {'peer': peer});
  Future<void> wakeVia(String peer) async {
    if (await _call('wake_via', {'peer': peer}) != true) {
      throw StateError('wake unavailable');
    }
  }

  Future<String> deviceKey() async => await _call('device_key');
  Future<void> setTrustMode(bool enabled) async =>
      await _call('set_trust_mode', {'enabled': enabled});
  Future<void> trustDevice(String peer, String key) async =>
      await _call('trust_device', {'peer': peer, 'public_key': key});
  Future<void> revokeTrust(String peer) async =>
      await _call('revoke_trust', {'peer': peer});
  Future<void> forceDisconnect() async => await _call('force_disconnect');

  Future<void> openSsh(String peerId) async =>
      await _call('ssh', {'peer': peerId});
  Future<String?> sshUsername(String peerId) async =>
      await _call('ssh_username', {'peer': peerId});
  Future<void> setSshUsername(String peerId, String? username) async =>
      await _call('set_ssh_username', {'peer': peerId, 'username': username});

  Future<Map<String, dynamic>> acceleration() async =>
      await _call('acceleration');
  Future<void> setAcceleration(Map<String, dynamic> options) async =>
      await _call('set_acceleration', {'options': options});
  Future<Map<String, dynamic>> diagnose() async => await _call('diagnose');
  Future<void> exportDiagnostics(String path) async =>
      await _call('export_diagnostics', {'path': path});
}
