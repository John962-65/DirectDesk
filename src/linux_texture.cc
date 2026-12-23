// DirectDesk's Linux implementation of the texture_rgba_renderer 0.0.16
// channel and pixel callback. See THIRD_PARTY_NOTICES.md.
#include "texture_rgba_renderer/texture_rgba_renderer_plugin.h"

#include <cstring>
#include <mutex>
#include <unordered_map>
#include <utility>

namespace {
// A slot is either a Rust-owned vector or an owned copy for legacy callers.
// The exchange callback swaps an input vector synchronously. Passing no
// input releases only this slot, using the allocator that created it.
using Exchange = const uint8_t* (*)(void*, void**);

struct Frame {
  void* storage;
  Exchange exchange;
  const uint8_t* pixels;
  uint32_t width;
  uint32_t height;
};

void clear_frame(Frame& frame) {
  if (frame.exchange) {
    frame.exchange(nullptr, &frame.storage);
  } else {
    g_free(frame.storage);
  }
  frame = {};
}

struct DesktopTexture {
  FlPixelBufferTexture parent;
  FlTextureRegistrar* registrar;
  GMutex mutex;
  Frame displayed;
  Frame pending;
  gboolean ready;
};

using DesktopTextureClass = FlPixelBufferTextureClass;
G_DEFINE_TYPE(DesktopTexture, desktop_texture, fl_pixel_buffer_texture_get_type())

// RustDesk allocates a process-wide increasing texture key. Pass it across
// FFI instead of a GObject address, so late calls after close are harmless.
std::mutex registry_mutex;
std::unordered_map<int64_t, DesktopTexture*> textures;

gboolean copy_pixels(FlPixelBufferTexture* texture, const uint8_t** pixels,
                     uint32_t* width, uint32_t* height, GError**) {
  auto* self = reinterpret_cast<DesktopTexture*>(texture);
  G_GNUC_UNUSED g_autoptr(GMutexLocker) guard = g_mutex_locker_new(&self->mutex);
  // Flutter consumes the displayed memory after this function returns.
  // It becomes writable only at the next render-thread callback.
  if (self->ready) {
    std::swap(self->displayed, self->pending);
    self->ready = FALSE;
  }
  // Flutter can request a texture before the first decoded frame arrives.
  if (!self->displayed.pixels) {
    static const uint8_t blank[] = {0, 0, 0, 0};
    *pixels = blank;
    *width = 1;
    *height = 1;
    return TRUE;
  }
  *pixels = self->displayed.pixels;
  *width = self->displayed.width;
  *height = self->displayed.height;
  return TRUE;
}

void finalize(GObject* object) {
  auto* self = reinterpret_cast<DesktopTexture*>(object);
  clear_frame(self->pending);
  clear_frame(self->displayed);
  g_mutex_clear(&self->mutex);
  G_OBJECT_CLASS(desktop_texture_parent_class)->finalize(object);
}

void desktop_texture_class_init(DesktopTextureClass* klass) {
  G_OBJECT_CLASS(klass)->finalize = finalize;
  klass->copy_pixels = copy_pixels;
}

void desktop_texture_init(DesktopTexture* self) {
  g_mutex_init(&self->mutex);
}

bool publish(int64_t key, uint32_t width, uint32_t height, void* source,
             Exchange exchange) {
  if (!source || !width || !height || width > 16384 || height > 16384) return false;
  std::lock_guard<std::mutex> guard(registry_mutex);
  const auto it = textures.find(key);
  if (it == textures.end()) return false;
  auto* self = it->second;
  {
    G_GNUC_UNUSED g_autoptr(GMutexLocker) lock = g_mutex_locker_new(&self->mutex);
    Frame& frame = self->pending;
    if (frame.exchange != exchange) clear_frame(frame);
    if (exchange) {
      frame.exchange = exchange;
      frame.pixels = exchange(source, &frame.storage);
    } else {
      const size_t len = static_cast<size_t>(width) * height * 4;
      auto* pixels = static_cast<uint8_t*>(g_try_realloc(frame.storage, len));
      if (!pixels) return false;
      std::memcpy(pixels, source, len);
      frame.storage = pixels;
      frame.pixels = pixels;
    }
    frame.width = width;
    frame.height = height;
    // A queued notification will fetch the latest pending pixels. Sending
    // another for every replacement can overwhelm the platform thread.
    if (self->ready) return true;
    self->ready = TRUE;
  }
  if (fl_texture_registrar_mark_texture_frame_available(self->registrar, FL_TEXTURE(self))) {
    return true;
  }
  G_GNUC_UNUSED g_autoptr(GMutexLocker) lock = g_mutex_locker_new(&self->mutex);
  self->ready = FALSE;
  return false;
}

int64_t create_texture(FlTextureRegistrar* registrar, int64_t key) {
  std::lock_guard<std::mutex> guard(registry_mutex);
  if (!key || textures.count(key)) return -1;
  auto* texture = static_cast<DesktopTexture*>(g_object_new(desktop_texture_get_type(), nullptr));
  texture->registrar = registrar;
  if (!fl_texture_registrar_register_texture(registrar, FL_TEXTURE(texture))) {
    g_object_unref(texture);
    return -1;
  }
  textures.emplace(key, texture);
  return fl_texture_get_id(FL_TEXTURE(texture));
}

void close_texture(FlTextureRegistrar* registrar, int64_t key) {
  std::lock_guard<std::mutex> guard(registry_mutex);
  const auto it = textures.find(key);
  if (it == textures.end() || it->second->registrar != registrar) return;
  auto* texture = it->second;
  textures.erase(it);
  fl_texture_registrar_unregister_texture(registrar, FL_TEXTURE(texture));
  g_object_unref(texture);
}

void detach(gpointer registrar) {
  // Engine shutdown may dispose the channel before Dart can close all tabs.
  std::lock_guard<std::mutex> guard(registry_mutex);
  for (auto it = textures.begin(); it != textures.end();) {
    if (it->second->registrar == registrar) {
      g_object_unref(it->second);
      it = textures.erase(it);
    } else {
      ++it;
    }
  }
}

void handle(FlMethodChannel*, FlMethodCall* call, gpointer data) {
  auto* registrar = FL_TEXTURE_REGISTRAR(data);
  const auto* method = fl_method_call_get_name(call);
  auto* args = fl_method_call_get_args(call);
  if (!args || fl_value_get_type(args) != FL_VALUE_TYPE_MAP) {
    fl_method_call_respond_error(call, "arguments", "Expected texture arguments", nullptr, nullptr);
    return;
  }
  auto* id = fl_value_lookup_string(args, "key");
  if (!id || fl_value_get_type(id) != FL_VALUE_TYPE_INT) {
    fl_method_call_respond_error(call, "key", "Missing texture key", nullptr, nullptr);
    return;
  }
  const auto key = fl_value_get_int(id);
  g_autoptr(FlValue) result = nullptr;
  if (std::strcmp(method, "createTexture") == 0) {
    result = fl_value_new_int(create_texture(registrar, key));
  } else if (std::strcmp(method, "closeTexture") == 0) {
    close_texture(registrar, key);
    result = fl_value_new_bool(TRUE);
  } else if (std::strcmp(method, "getTexturePtr") == 0) {
    std::lock_guard<std::mutex> guard(registry_mutex);
    const auto it = textures.find(key);
    result = fl_value_new_int(it != textures.end() && it->second->registrar == registrar ? key : 0);
  } else if (std::strcmp(method, "onRgba") == 0) {
    auto* bytes = fl_value_lookup_string(args, "data");
    const auto dimension = [args](const char* name) {
      auto* value = fl_value_lookup_string(args, name);
      return value && fl_value_get_type(value) == FL_VALUE_TYPE_INT ? fl_value_get_int(value) : 0;
    };
    const auto w = dimension("width");
    const auto h = dimension("height");
    const bool valid = bytes && w > 0 && w <= 16384 && h > 0 && h <= 16384 &&
        fl_value_get_type(bytes) == FL_VALUE_TYPE_UINT8_LIST &&
        fl_value_get_length(bytes) == static_cast<size_t>(w * h * 4);
    result = fl_value_new_bool(valid && publish(
        key, w, h, const_cast<uint8_t*>(fl_value_get_uint8_list(bytes)), nullptr));
  } else {
    fl_method_call_respond_not_implemented(call, nullptr);
    return;
  }
  fl_method_call_respond_success(call, result, nullptr);
}
}  // namespace

extern "C" FLUTTER_PLUGIN_EXPORT void DirectDeskSwapRgbaV1(
    uintptr_t key, uint32_t width, uint32_t height, void* source, Exchange exchange) {
  if (exchange) publish(static_cast<int64_t>(key), width, height, source, exchange);
}

void FlutterRgbaRendererPluginOnRgba(void* handle, const uint8_t* data, int len,
                                     int width, int height, int) {
  if (width <= 0 || width > 16384 || height <= 0 || height > 16384 || len != width * height * 4) return;
  publish(reinterpret_cast<intptr_t>(handle), width, height, const_cast<uint8_t*>(data), nullptr);
}

void texture_rgba_renderer_plugin_register_with_registrar(FlPluginRegistrar* registrar) {
  g_autoptr(FlStandardMethodCodec) codec = fl_standard_method_codec_new();
  g_autoptr(FlMethodChannel) channel = fl_method_channel_new(
      fl_plugin_registrar_get_messenger(registrar), "texture_rgba_renderer", FL_METHOD_CODEC(codec));
  fl_method_channel_set_method_call_handler(
      channel, handle, fl_plugin_registrar_get_texture_registrar(registrar), detach);
}
