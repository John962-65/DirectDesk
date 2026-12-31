#pragma once

#include <dlfcn.h>
#include <ffnvcodec/dynlink_cuda.h>
#include <memory>
#include <new>
extern "C" {
#include <libavutil/hwcontext_cuda.h>
}

// One page-locked staging surface per NVDEC stream. Keep the driver and
// FFmpeg's CUDA context alive until the last AVBufferRef releases its data.
class CudaReadback {
public:
  CudaReadback() = default;
  CudaReadback(const CudaReadback &) = delete;
  CudaReadback &operator=(const CudaReadback &) = delete;
  ~CudaReadback() { reset(); }

  void reset() {
    av_frame_free(&output_);
    pool_ = nullptr;
    disabled_ = false;
  }

  AVFrame *download(AVFrame *source) {
    if (disabled_ || source->format != AV_PIX_FMT_CUDA || !source->hw_frames_ctx)
      return nullptr;
    auto *pool = reinterpret_cast<AVHWFramesContext *>(source->hw_frames_ctx->data);
    if (pool_ != pool)
      reset();
    if (pool->sw_format != AV_PIX_FMT_NV12 || !pool->device_ctx ||
        pool->device_ctx->type != AV_HWDEVICE_TYPE_CUDA ||
        source->width < 1280 || source->width > pool->width ||
        source->height < 2 || source->height > pool->height ||
        pool->width > 8192 || pool->height > 8192 ||
        ((source->width | source->height | pool->width | pool->height) & 1))
      return nullptr;

    // FFmpeg transfers the full coded surface, including alignment rows.
    const int pitch = (pool->width + 63) & ~63;
    const int bytes = pitch * pool->height * 3 / 2;
    // Keep the pinned allocation bounded when the user opens multiple tabs.
    if (bytes > 16 * 1024 * 1024)
      return nullptr;
    if (!output_) {
      output_ = av_frame_alloc();
      if (!output_ || !(output_->buf[0] = allocate(source->hw_frames_ctx, bytes))) {
        reset();
        disabled_ = true;
        return nullptr;
      }
      pool_ = pool;
      output_->format = AV_PIX_FMT_NV12;
      output_->linesize[0] = output_->linesize[1] = pitch;
      output_->data[0] = output_->buf[0]->data;
      output_->data[1] = output_->data[0] + pitch * pool->height;
    }
    output_->width = source->width;
    output_->height = source->height;
    if (av_hwframe_transfer_data(output_, source, 0) < 0) {
      reset();
      disabled_ = true;
      return nullptr;
    }
    return output_;
  }

private:
  struct Allocation {
    using Allocate = CUresult CUDAAPI(void **, size_t);
    using Free = CUresult CUDAAPI(void *);
    AVBufferRef *pool = nullptr;
    void *driver = nullptr;
    tcuCtxPushCurrent_v2 *push = nullptr;
    tcuCtxPopCurrent_v2 *pop = nullptr;
    Free *free_host = nullptr;
    CUcontext context = nullptr;

    ~Allocation() {
      av_buffer_unref(&pool);
      if (driver)
        dlclose(driver);
    }

    static void release(void *opaque, uint8_t *data) {
      auto *owner = static_cast<Allocation *>(opaque);
      if (owner->push(owner->context) == CUDA_SUCCESS) {
        owner->free_host(data);
        CUcontext current;
        owner->pop(&current);
      }
      delete owner;
    }
  };

  static AVBufferRef *allocate(AVBufferRef *pool, int bytes) {
    std::unique_ptr<Allocation> owner(new (std::nothrow) Allocation);
    if (!owner || !(owner->pool = av_buffer_ref(pool)))
      return nullptr;
    auto *frames = reinterpret_cast<AVHWFramesContext *>(pool->data);
    auto *cuda = static_cast<AVCUDADeviceContext *>(frames->device_ctx->hwctx);
    if (!cuda || !cuda->cuda_ctx)
      return nullptr;
    owner->context = cuda->cuda_ctx;
    void *lib = owner->driver = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!lib)
      return nullptr;
    owner->push = reinterpret_cast<tcuCtxPushCurrent_v2 *>(dlsym(lib, "cuCtxPushCurrent_v2"));
    owner->pop = reinterpret_cast<tcuCtxPopCurrent_v2 *>(dlsym(lib, "cuCtxPopCurrent_v2"));
    owner->free_host = reinterpret_cast<Allocation::Free *>(dlsym(lib, "cuMemFreeHost"));
    auto alloc = reinterpret_cast<Allocation::Allocate *>(dlsym(lib, "cuMemAllocHost_v2"));
    if (!owner->push || !owner->pop || !owner->free_host || !alloc ||
        owner->push(owner->context) != CUDA_SUCCESS)
      return nullptr;
    void *data = nullptr;
    CUresult result = alloc(&data, bytes);
    CUcontext current;
    CUresult popped = owner->pop(&current);
    if (result != CUDA_SUCCESS)
      return nullptr;
    if (popped != CUDA_SUCCESS) {
      owner->free_host(data);
      return nullptr;
    }
    auto *ptr = static_cast<uint8_t *>(data);
    auto *allocation = owner.release();
    auto *buffer = av_buffer_create(ptr, bytes, Allocation::release, allocation, 0);
    if (!buffer)
      Allocation::release(allocation, ptr);
    return buffer;
  }

  AVFrame *output_ = nullptr;
  AVHWFramesContext *pool_ = nullptr;
  bool disabled_ = false;
};
