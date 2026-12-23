// Exercise Flutter's real pixel texture callbacks without a display server.
#include "linux_texture.cc"

#include <array>
#include <atomic>
#include <cassert>
#include <thread>
#include <vector>

struct TestRegistrar {
  GObject parent;
  FlTexture* current;
  int marks;
};
using TestRegistrarClass = GObjectClass;

static void registrar_interface(FlTextureRegistrarInterface* iface) {
  iface->register_texture = [](FlTextureRegistrar* registrar, FlTexture* texture) -> gboolean {
    reinterpret_cast<TestRegistrar*>(registrar)->current = texture;
    return TRUE;
  };
  iface->mark_texture_frame_available = [](FlTextureRegistrar* registrar, FlTexture* texture) -> gboolean {
    auto* stub = reinterpret_cast<TestRegistrar*>(registrar);
    assert(stub->current == texture);
    ++stub->marks;
    return TRUE;
  };
  iface->unregister_texture = [](FlTextureRegistrar* registrar, FlTexture* texture) -> gboolean {
    auto* stub = reinterpret_cast<TestRegistrar*>(registrar);
    assert(stub->current == texture);
    stub->current = nullptr;
    return TRUE;
  };
}

G_DEFINE_TYPE_WITH_CODE(TestRegistrar, test_registrar, G_TYPE_OBJECT,
                        G_IMPLEMENT_INTERFACE(fl_texture_registrar_get_type(), registrar_interface))
static void test_registrar_init(TestRegistrar*) {}
static void test_registrar_class_init(TestRegistrarClass*) {}

using Bytes = std::vector<uint8_t>;
static int slots = 0;

static const uint8_t* swap_buffer(void* input, void** storage) {
  auto* current = static_cast<Bytes*>(*storage);
  if (!input) {
    assert(current);
    --slots;
    delete current;
    *storage = nullptr;
    return nullptr;
  }
  if (!current) {
    ++slots;
    current = new Bytes();
    *storage = current;
  }
  current->swap(*static_cast<Bytes*>(input));
  return current->data();
}

int main() {
  auto* mock = static_cast<TestRegistrar*>(g_object_new(test_registrar_get_type(), nullptr));
  auto* registrar = FL_TEXTURE_REGISTRAR(mock);
  create_texture(registrar, 1);
  auto* texture = FL_PIXEL_BUFFER_TEXTURE(mock->current);
  auto read = [&](uint32_t size, uint8_t sample) {
    uint32_t width = 0, height = 0;
    const uint8_t* bytes = nullptr;
    assert(copy_pixels(texture, &bytes, &width, &height, nullptr));
    assert(width == size && height == size);
    assert(bytes && bytes[0] == sample && bytes[width * height * 4 - 1] == sample);
    return bytes;
  };
  read(1, 0);  // A render tick can arrive before the decoder.
  Bytes buf(16, 1);
  DirectDeskSwapRgbaV1(1, 2, 2, &buf, swap_buffer);
  const auto* first = read(2, 1);
  for (int n = 2; n < 100; ++n) {
    buf.assign(64, n);
    DirectDeskSwapRgbaV1(1, 4, 4, &buf, swap_buffer);
    assert(first[0] == 1 && first[15] == 1);  // No overwrite during a render.
  }
  assert(slots == 2 && mock->marks == 2);
  read(4, 99);
  read(4, 99);
  const std::array<uint8_t, 4> legacy = {{21, 21, 21, 21}};
  FlutterRgbaRendererPluginOnRgba(reinterpret_cast<void*>(1), legacy.data(), 3, 1, 1, 1);
  read(4, 99);
  FlutterRgbaRendererPluginOnRgba(reinterpret_cast<void*>(1), legacy.data(), 4, 1, 1, 1);
  read(1, 21);
  assert(slots == 1);

  // Closing a tab while its decoder is writing releases both allocations.
  std::atomic<bool> writing{false};
  std::thread producer([&] {
    for (int i = 0; i < 10000; ++i) {
      buf.assign(64, 8);
      DirectDeskSwapRgbaV1(1, 4, 4, &buf, swap_buffer);
      writing.store(true);
    }
  });
  while (!writing.load()) std::this_thread::yield();
  close_texture(registrar, 1);
  producer.join();
  assert(!mock->current && slots == 0);
  int count = mock->marks;
  buf.assign(16, 2);
  DirectDeskSwapRgbaV1(1, 2, 2, &buf, swap_buffer);
  assert(mock->marks == count && buf.size() == 16 && slots == 0);
  create_texture(registrar, 2);
  DirectDeskSwapRgbaV1(2, 2, 2, &buf, swap_buffer);
  detach(registrar);
  assert(slots == 0);
  g_object_unref(mock);
  return 0;
}
