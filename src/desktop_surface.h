#pragma once
// Only retain immutable FFmpeg frame references across the decoder/UI boundary.
// Graphics registrations belong to the UI thread and pin the CUDA device, not a
// decoder pool entry. No GPU pointer is ever exposed as a host byte slice.
#include <cstring>
#include <new>

#if defined(__APPLE__)
#include <TargetConditionals.h>
#endif

#if defined(__linux__) && !defined(__ANDROID__)
class DesktopTextures {
  AVBufferRef *device_ = nullptr;
  CUcontext context_ = nullptr;
  CUgraphicsResource planes_[2] = {};
  void *driver_ = nullptr;
  tcuCtxPushCurrent_v2 *push_ = nullptr;
  tcuCtxPopCurrent_v2 *pop_ = nullptr;
  tcuGraphicsGLRegisterImage *register_ = nullptr;
  tcuGraphicsUnregisterResource *unregister_ = nullptr;
  tcuGraphicsMapResources *map_ = nullptr;
  tcuGraphicsUnmapResources *unmap_ = nullptr;
  tcuGraphicsSubResourceGetMappedArray *array_ = nullptr;
  tcuMemcpy2D_v2 *copy_ = nullptr;

  template <typename T> bool load(T *&fn, const char *name) {
    fn = reinterpret_cast<T *>(dlsym(driver_, name));
    return fn != nullptr;
  }

  bool copy_planes(const AVFrame *frame) {
    for (int index = 0; index < 2; ++index) {
      CUDA_MEMCPY2D transfer = {};
      transfer.srcMemoryType = CU_MEMORYTYPE_DEVICE;
      transfer.srcDevice = reinterpret_cast<CUdeviceptr>(frame->data[index]);
      transfer.srcPitch = frame->linesize[index];
      transfer.dstMemoryType = CU_MEMORYTYPE_ARRAY;
      transfer.WidthInBytes = frame->width;
      transfer.Height = frame->height >> index;
      if (array_(&transfer.dstArray, planes_[index], 0, 0) != CUDA_SUCCESS ||
          copy_(&transfer) != CUDA_SUCCESS)
        return false;
    }
    return true;
  }

public:
  DesktopTextures() = default;
  DesktopTextures(const DesktopTextures &) = delete;
  DesktopTextures &operator=(const DesktopTextures &) = delete;

  static bool supported(const AVFrame *frame) {
    if (frame->format != AV_PIX_FMT_CUDA || !frame->hw_frames_ctx ||
        !frame->data[0] || !frame->data[1] ||
        frame->linesize[0] < frame->width || frame->linesize[1] < frame->width)
      return false;
    auto *pool = reinterpret_cast<AVHWFramesContext *>(frame->hw_frames_ctx->data);
    return pool && pool->device_ref && pool->device_ctx &&
           pool->device_ctx->type == AV_HWDEVICE_TYPE_CUDA && pool->device_ctx->hwctx &&
           pool->sw_format == AV_PIX_FMT_NV12 &&
           frame->width <= pool->width && frame->height <= pool->height;
  }

  bool attach(const AVFrame *frame, unsigned y, unsigned uv) {
    auto *pool = reinterpret_cast<AVHWFramesContext *>(frame->hw_frames_ctx->data);
    auto *cuda = static_cast<AVCUDADeviceContext *>(pool->device_ctx->hwctx);
    driver_ = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!driver_ || !cuda->cuda_ctx ||
        !load(push_, "cuCtxPushCurrent_v2") || !load(pop_, "cuCtxPopCurrent_v2") ||
        !load(register_, "cuGraphicsGLRegisterImage") ||
        !load(unregister_, "cuGraphicsUnregisterResource") ||
        !load(map_, "cuGraphicsMapResources") ||
        !load(unmap_, "cuGraphicsUnmapResources") ||
        !load(array_, "cuGraphicsSubResourceGetMappedArray") ||
        !load(copy_, "cuMemcpy2D_v2"))
      return false;
    device_ = av_buffer_ref(pool->device_ref);
    if (!device_ || push_(cuda->cuda_ctx) != CUDA_SUCCESS)
      return false;
    context_ = cuda->cuda_ctx;
    constexpr unsigned texture2d = 0x0de1;
    const unsigned flags = CU_GRAPHICS_REGISTER_FLAGS_WRITE_DISCARD;
    bool ok = register_(&planes_[0], y, texture2d, flags) == CUDA_SUCCESS &&
              register_(&planes_[1], uv, texture2d, flags) == CUDA_SUCCESS;
    CUcontext previous;
    return pop_(&previous) == CUDA_SUCCESS && ok;
  }

  bool matches(const AVFrame *frame) const {
    auto *pool = reinterpret_cast<AVHWFramesContext *>(frame->hw_frames_ctx->data);
    return device_ && device_->data == pool->device_ref->data;
  }

  bool upload(const AVFrame *frame) {
    if (push_(context_) != CUDA_SUCCESS)
      return false;
    bool ok = map_(2, planes_, nullptr) == CUDA_SUCCESS;
    if (ok) {
      ok = copy_planes(frame);
      ok = unmap_(2, planes_, nullptr) == CUDA_SUCCESS && ok;
    }
    CUcontext previous;
    return pop_(&previous) == CUDA_SUCCESS && ok;
  }

  ~DesktopTextures() {
    if (context_ && push_(context_) == CUDA_SUCCESS) {
      for (auto plane : planes_)
        if (plane)
          unregister_(plane);
      CUcontext previous;
      pop_(&previous);
    }
    av_buffer_unref(&device_);
    if (driver_)
      dlclose(driver_);
  }
};
#elif defined(_WIN32)
#include "d3d11_surface.h"
#elif defined(__APPLE__) && TARGET_OS_OSX
#include "iosurface_desktop.h"
#else
class DesktopTextures {
public:
  static bool supported(const AVFrame *) { return false; }
  bool attach(const AVFrame *, unsigned, unsigned) { return false; }
  bool matches(const AVFrame *) const { return false; }
  bool upload(const AVFrame *) { return false; }
};
#endif

static AVFrame *retain_desktop_frame(const AVFrame *frame) {
  if (frame->width < 2 || frame->height < 2 ||
      frame->width > 8192 || frame->height > 8192 ||
      (frame->width | frame->height) & 1 || !DesktopTextures::supported(frame))
    return nullptr;
  return av_frame_clone(frame);
}

extern "C" void dd_surface_drop(AVFrame *frame) { av_frame_free(&frame); }
extern "C" void dd_textures_drop(DesktopTextures *textures) { delete textures; }

extern "C" int dd_surface_upload(AVFrame *frame, DesktopTextures **slot,
                                  unsigned y, unsigned uv) {
  if (*slot && !(*slot)->matches(frame)) {
    delete *slot;
    *slot = nullptr;
  }
  if (!*slot) {
    std::unique_ptr<DesktopTextures> owner(new (std::nothrow) DesktopTextures);
    if (!owner || !owner->attach(frame, y, uv))
      return 0;
    *slot = owner.release();
  }
  return (*slot)->upload(frame);
}

// A failed registration (multi-GPU, sandbox, driver reset) must still let the
// very first frame reach the viewer, even when the desktop is completely idle.
extern "C" int dd_surface_download(AVFrame *frame, uint8_t *dst, size_t size) {
  const int width = frame->width;
  const int height = frame->height;
  if (size != size_t(width) * height * 3 / 2)
    return 0;
  AVFrame *cpu = av_frame_alloc();
  if (!cpu)
    return 0;
  bool ok = av_hwframe_transfer_data(cpu, frame, 0) >= 0 &&
            cpu->format == AV_PIX_FMT_NV12 && cpu->width >= width &&
            cpu->height >= height && cpu->linesize[0] >= width &&
            cpu->linesize[1] >= width && cpu->data[0] && cpu->data[1];
  if (ok) {
    for (int plane = 0; plane < 2; ++plane)
      for (int row = 0; row < (height >> plane); ++row) {
        std::memcpy(dst, cpu->data[plane] + row * cpu->linesize[plane], width);
        dst += width;
      }
  }
  av_frame_free(&cpu);
  return ok;
}
