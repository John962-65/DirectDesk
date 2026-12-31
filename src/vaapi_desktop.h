#pragma once

// Used by the pinned Linux FFmpeg build with dynamically loaded libva.
extern "C" {
#include <libavutil/hwcontext_vaapi.h>
#include <va/va_vpp.h>
}

#include <cstdlib>
#include <cstring>
#include <new>

// iHD can use page-aligned, CPU-owned NV12 input directly. FFmpeg otherwise
// maps and unmaps a tiled VA surface for every screen update. Tie the mapping
// to the AVBufferRef so a delayed encoder can retain it beyond this call.
struct DesktopSurface {
  AVBufferRef *device;
  VASurfaceID id;

  static void release(void *opaque, uint8_t *pixels) {
    auto *surface = static_cast<DesktopSurface *>(opaque);
    auto *hw = reinterpret_cast<AVHWDeviceContext *>(surface->device->data);
    auto *va = static_cast<AVVAAPIDeviceContext *>(hw->hwctx);
    va->funcs->vaDestroySurfaces(va->display, &surface->id, 1);
    av_buffer_unref(&surface->device);
    free(pixels);
    delete surface;
  }

  static AVFrame *create(AVBufferRef *device, AVBufferRef *frames,
                         int width, int height) {
    auto *hw = reinterpret_cast<AVHWDeviceContext *>(device->data);
    auto *va = static_cast<AVVAAPIDeviceContext *>(hw->hwctx);
    const char *vendor = va->funcs->vaQueryVendorString(va->display);
    if (!vendor || !strstr(vendor, "Intel iHD") ||
        width <= 0 || width > 8192 || height <= 0 || height > 8192 ||
        width % 64 || height % 16)
      return nullptr;
    const int bytes = width * height * 3 / 2;
    VASurfaceAttribExternalBuffers desc = {};
    desc.pixel_format = VA_FOURCC_NV12;
    desc.width = width;
    desc.height = height;
    desc.data_size = (static_cast<uint32_t>(bytes) + 4095u) & ~4095u;
    desc.num_planes = 2;
    desc.pitches[0] = desc.pitches[1] = desc.width;
    desc.offsets[1] = desc.width * desc.height;
    void *storage = nullptr;
    if (posix_memalign(&storage, 4096, desc.data_size) != 0)
      return nullptr;
    memset(storage, 0, desc.data_size);
    uintptr_t addr = reinterpret_cast<uintptr_t>(storage);
    desc.buffers = &addr;
    desc.num_buffers = 1;
    VASurfaceAttrib attrs[2] = {};
    attrs[0].type = VASurfaceAttribMemoryType;
    attrs[0].flags = VA_SURFACE_ATTRIB_SETTABLE;
    attrs[0].value.type = VAGenericValueTypeInteger;
    attrs[0].value.value.i = VA_SURFACE_ATTRIB_MEM_TYPE_USER_PTR;
    attrs[1].type = VASurfaceAttribExternalBufferDescriptor;
    attrs[1].flags = VA_SURFACE_ATTRIB_SETTABLE;
    attrs[1].value.type = VAGenericValueTypePointer;
    attrs[1].value.value.p = &desc;
    auto *surface = new (std::nothrow) DesktopSurface{};
    if (!surface || !(surface->device = av_buffer_ref(device)) ||
        va->funcs->vaCreateSurfaces(va->display, VA_RT_FORMAT_YUV420,
                                    desc.width, desc.height, &surface->id, 1,
                                    attrs, 2) != VA_STATUS_SUCCESS) {
      if (surface)
        av_buffer_unref(&surface->device);
      delete surface;
      free(storage);
      return nullptr;
    }
    auto *pixels = static_cast<uint8_t *>(storage);
    AVFrame *frame = av_frame_alloc();
    if (!frame || !(frame->buf[0] = av_buffer_create(pixels, bytes, release, surface, 0))) {
      av_frame_free(&frame);
      release(surface, pixels);
      return nullptr;
    }
    frame->hw_frames_ctx = av_buffer_ref(frames);
    if (!frame->hw_frames_ctx) {
      av_frame_free(&frame);
      return nullptr;
    }
    frame->format = AV_PIX_FMT_VAAPI;
    frame->width = width;
    frame->height = height;
    frame->data[3] = reinterpret_cast<uint8_t *>(static_cast<uintptr_t>(surface->id));
    return frame;
  }
};

// One linear NV12 destination per decoder. The callback borrows its planes
// only after VA has completed the copy. The decoder's reference surfaces
// remain tiled and resident on the GPU.
class DesktopReadback {
public:
  DesktopReadback() = default;
  DesktopReadback(const DesktopReadback &) = delete;
  DesktopReadback &operator=(const DesktopReadback &) = delete;
  ~DesktopReadback() { reset(); }

  void reset() {
    if (context_ != VA_INVALID_ID)
      va_->funcs->vaDestroyContext(va_->display, context_);
    context_ = VA_INVALID_ID;
    if (config_ != VA_INVALID_ID)
      va_->funcs->vaDestroyConfig(va_->display, config_);
    config_ = VA_INVALID_ID;
    av_frame_free(&surface_);
    va_ = nullptr;
  }

  bool download(AVFrame *frame, AVFrame *planes) {
    if (disabled_ || frame->format != AV_PIX_FMT_VAAPI || !frame->hw_frames_ctx ||
        frame->width < 1280 || frame->width > 8192 || frame->width % 64 ||
        frame->height < 2 || frame->height > 8192 || frame->height % 2 ||
        frame->crop_top || frame->crop_bottom || frame->crop_left || frame->crop_right)
      return false;
    auto *frames = reinterpret_cast<AVHWFramesContext *>(frame->hw_frames_ctx->data);
    if (frames->sw_format != AV_PIX_FMT_NV12)
      return false;
    if (surface_ && (surface_->hw_frames_ctx->data != frame->hw_frames_ctx->data ||
                     surface_->width != frame->width || height_ != frame->height))
      reset();
    if ((!surface_ && !open(frame, frames->device_ref)) || !copy(frame)) {
      reset();
      disabled_ = true;
      return false;
    }

    planes->format = AV_PIX_FMT_NV12;
    planes->width = frame->width;
    planes->height = frame->height;
    planes->linesize[0] = planes->linesize[1] = frame->width;
    planes->data[0] = surface_->buf[0]->data;
    planes->data[1] = planes->data[0] + surface_->width * surface_->height;
    return true;
  }

private:
  bool open(AVFrame *frame, AVBufferRef *device) {
    height_ = frame->height;
    surface_ = DesktopSurface::create(device, frame->hw_frames_ctx, frame->width,
                                      (height_ + 15) & ~15);
    if (!surface_)
      return false;
    auto *hw = reinterpret_cast<AVHWDeviceContext *>(device->data);
    va_ = static_cast<AVVAAPIDeviceContext *>(hw->hwctx);
    VASurfaceID target = id(surface_);
    return va_->funcs->vaCreateConfig(va_->display, VAProfileNone, VAEntrypointVideoProc,
                                       nullptr, 0, &config_) == VA_STATUS_SUCCESS &&
           va_->funcs->vaCreateContext(va_->display, config_, surface_->width, surface_->height,
                                        VA_PROGRESSIVE, &target, 1, &context_) == VA_STATUS_SUCCESS;
  }

  static VASurfaceID id(AVFrame *frame) {
    return static_cast<VASurfaceID>(reinterpret_cast<uintptr_t>(frame->data[3]));
  }

  bool copy(AVFrame *frame) {
    auto *api = va_->funcs;
    auto display = va_->display;
    if (api->vaSyncSurface(display, id(frame)) != VA_STATUS_SUCCESS)
      return false;
    // Explicit regions exclude coded padding, e.g. 1088 rows for 1080p.
    VARectangle visible = {0, 0, static_cast<uint16_t>(frame->width),
                           static_cast<uint16_t>(frame->height)};
    VAProcPipelineParameterBuffer params = {};
    params.surface = id(frame);
    params.surface_region = &visible;
    params.output_region = &visible;
    params.filter_flags = VA_FRAME_PICTURE;
    VABufferID buffer = VA_INVALID_ID;
    if (api->vaCreateBuffer(display, context_, VAProcPipelineParameterBufferType,
                            sizeof(params), 1, &params, &buffer) != VA_STATUS_SUCCESS)
      return false;
    bool ok = false;
    if (api->vaBeginPicture(display, context_, id(surface_)) == VA_STATUS_SUCCESS) {
      VAStatus rendered = api->vaRenderPicture(display, context_, &buffer, 1);
      VAStatus ended = api->vaEndPicture(display, context_);
      ok = rendered == VA_STATUS_SUCCESS && ended == VA_STATUS_SUCCESS;
    }
    api->vaDestroyBuffer(display, buffer);
    return ok && api->vaSyncSurface(display, id(surface_)) == VA_STATUS_SUCCESS;
  }

  AVVAAPIDeviceContext *va_ = nullptr;
  VAConfigID config_ = VA_INVALID_ID;
  VAContextID context_ = VA_INVALID_ID;
  AVFrame *surface_ = nullptr;
  int height_ = 0;
  bool disabled_ = false;
};
