#pragma once

#include <dlfcn.h>
#include <memory>
#include <new>
#include <ffnvcodec/dynlink_cuda.h>
extern "C" {
#include <libavutil/hwcontext_cuda.h>
}

// The encoder consumes the X server's completed shared-memory slot directly.
// Keep the driver optional, including on machines with VAAPI only.
namespace {
class CaptureCuda {
  using Register = CUresult CUDAAPI(void *, size_t, unsigned);
  using Unregister = CUresult CUDAAPI(void *);
  void *driver = nullptr;
  template <typename T> bool load(T *&fn, const char *name) {
    fn = reinterpret_cast<T *>(dlsym(driver, name));
    return fn != nullptr;
  }

public:
  tcuInit *init = nullptr;
  tcuDeviceGet *device = nullptr;
  tcuDevicePrimaryCtxRetain *retain = nullptr;
  tcuDevicePrimaryCtxRelease *release = nullptr;
  tcuCtxPushCurrent_v2 *push = nullptr;
  tcuCtxPopCurrent_v2 *pop = nullptr;
  tcuMemcpy2D_v2 *copy = nullptr;
  Register *pin = nullptr;
  Unregister *unpin = nullptr;
  bool ready = false;

  CaptureCuda() {
    driver = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
    ready = driver && load(init, "cuInit") && load(device, "cuDeviceGet") &&
            load(retain, "cuDevicePrimaryCtxRetain") &&
            load(release, "cuDevicePrimaryCtxRelease") &&
            load(push, "cuCtxPushCurrent_v2") && load(pop, "cuCtxPopCurrent_v2") &&
            load(copy, "cuMemcpy2D_v2") && load(pin, "cuMemHostRegister_v2") &&
            load(unpin, "cuMemHostUnregister");
  }
  ~CaptureCuda() {
    if (driver)
      dlclose(driver);
  }
};

CaptureCuda &capture_cuda() {
  static CaptureCuda api;
  return api;
}

// cuMemcpy2D completes the host read before returning. The next XCB request
// may overwrite this slot as soon as encode() releases its borrowed frame.
int upload_x11(AVFrame *dst, const uint8_t *data, int length,
               const uint32_t *region = nullptr) {
  auto &api = capture_cuda();
  if (!api.ready || !data || !dst || !dst->hw_frames_ctx || !dst->data[0] ||
      dst->format != AV_PIX_FMT_CUDA || dst->width <= 0 || dst->height <= 0 ||
      dst->width > 4096 || dst->height > 4096 ||
      dst->linesize[0] < dst->width * 4 || length != dst->width * dst->height * 4)
    return -1;
  auto *pool = reinterpret_cast<AVHWFramesContext *>(dst->hw_frames_ctx->data);
  if (!pool || pool->sw_format != AV_PIX_FMT_BGR0 || !pool->device_ctx ||
      pool->device_ctx->type != AV_HWDEVICE_TYPE_CUDA ||
      dst->width > pool->width || dst->height > pool->height)
    return -1;
  auto *cuda = static_cast<AVCUDADeviceContext *>(pool->device_ctx->hwctx);
  if (!cuda || api.push(cuda->cuda_ctx) != CUDA_SUCCESS)
    return -1;
  CUDA_MEMCPY2D copy = {};
  copy.srcMemoryType = CU_MEMORYTYPE_HOST;
  copy.srcHost = data;
  copy.dstMemoryType = CU_MEMORYTYPE_DEVICE;
  copy.dstDevice = reinterpret_cast<CUdeviceptr>(dst->data[0]);
  copy.srcPitch = copy.WidthInBytes = dst->width * 4;
  copy.dstPitch = dst->linesize[0];
  copy.Height = dst->height;
  // An invalid rectangle is a full refresh. Validate before arithmetic
  // so even a wrapped origin cannot address pixels outside either plane.
  const auto width = static_cast<uint32_t>(dst->width);
  const auto height = static_cast<uint32_t>(dst->height);
  if (region && region[0] < width && region[1] < height && region[2] &&
      region[3] && region[2] <= width - region[0] && region[3] <= height - region[1]) {
    copy.srcXInBytes = copy.dstXInBytes = region[0] * 4;
    copy.srcY = copy.dstY = region[1];
    copy.WidthInBytes = region[2] * 4;
    copy.Height = region[3];
  }
  CUcontext current;
  auto status = api.copy(&copy);
  return api.pop(&current) == CUDA_SUCCESS && status == CUDA_SUCCESS ? 0 : -1;
}
} // namespace

// The capturer owns two contiguous slots and releases their registration
// before shmdt. A portable registration also works on a second NVENC GPU.
struct PinnedX11 {
  CUdevice device;
  CUcontext context;
  void *address;
};

extern "C" PinnedX11 *dd_pin_x11(void *address, size_t bytes) {
  auto &api = capture_cuda();
  auto pin = std::unique_ptr<PinnedX11>(new (std::nothrow) PinnedX11());
  if (!pin || !address || !bytes || bytes > 2 * 4096 * 2160 * 4 ||
      !api.ready || api.init(0) != CUDA_SUCCESS ||
      api.device(&pin->device, 0) != CUDA_SUCCESS ||
      api.retain(&pin->context, pin->device) != CUDA_SUCCESS)
    return nullptr;
  if (api.push(pin->context) == CUDA_SUCCESS) {
    constexpr unsigned portable = 1;
    auto status = api.pin(address, bytes, portable);
    CUcontext current;
    api.pop(&current);
    if (status == CUDA_SUCCESS) {
      pin->address = address;
      return pin.release();
    }
  }
  api.release(pin->device);
  return nullptr;
}

extern "C" void dd_unpin_x11(PinnedX11 *pin) {
  auto &api = capture_cuda();
  if (api.push(pin->context) == CUDA_SUCCESS) {
    api.unpin(pin->address);
    CUcontext current;
    api.pop(&current);
  }
  api.release(pin->device);
  delete pin;
}
