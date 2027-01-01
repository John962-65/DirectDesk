#pragma once
// D3D11VA decodes into an NV12 texture array. The video processor writes a
// single BGRA texture shared with the current WGL context, without staging.
#include <GL/gl.h>
#include <cstdint>
#pragma comment(lib, "opengl32.lib")

class DesktopTextures {
  using Open = HANDLE(WINAPI *)(void *);
  using Close = BOOL(WINAPI *)(HANDLE);
  using Register = HANDLE(WINAPI *)(HANDLE, void *, GLuint, GLenum, GLenum);
  using Unregister = BOOL(WINAPI *)(HANDLE, HANDLE);
  using Access = BOOL(WINAPI *)(HANDLE, GLint, HANDLE *);
  HANDLE interop_ = nullptr;
  HANDLE shared_ = nullptr;
  Close close_ = nullptr;
  Unregister release_ = nullptr;
  Access lock_ = nullptr;
  Access unlock_ = nullptr;
  bool locked_ = false;
  NativeDevice processor_;
  ComPtr<ID3D11Texture2D> target_;
  AVBufferRef *device_ = nullptr;

  template <typename T> static bool load(T &fn, const char *name) {
    auto address = wglGetProcAddress(name);
    const auto value = reinterpret_cast<intptr_t>(address);
    if (value == -1 || (value >= 0 && value <= 3))
      return false;
    fn = reinterpret_cast<T>(address);
    return true;
  }

  static AVHWFramesContext *pool(const AVFrame *frame) {
    return reinterpret_cast<AVHWFramesContext *>(frame->hw_frames_ctx->data);
  }

  static AVD3D11VADeviceContext *decoder(const AVFrame *frame) {
    return static_cast<AVD3D11VADeviceContext *>(pool(frame)->device_ctx->hwctx);
  }

public:
  static bool supported(const AVFrame *frame) {
    if (frame->format != AV_PIX_FMT_D3D11 || !frame->hw_frames_ctx || !frame->data[0])
      return false;
    auto *ctx = pool(frame);
    if (!ctx || !ctx->device_ref || !ctx->device_ctx || !ctx->device_ctx->hwctx ||
        ctx->sw_format != AV_PIX_FMT_NV12 || ctx->device_ctx->type != AV_HWDEVICE_TYPE_D3D11VA)
      return false;
    D3D11_TEXTURE2D_DESC desc = {};
    reinterpret_cast<ID3D11Texture2D *>(frame->data[0])->GetDesc(&desc);
    auto *hw = decoder(frame);
    return hw->device && hw->lock && hw->unlock && desc.Format == DXGI_FORMAT_NV12 &&
           desc.Width >= UINT(frame->width) && desc.Height >= UINT(frame->height) &&
           reinterpret_cast<uintptr_t>(frame->data[1]) < desc.ArraySize;
  }

  bool attach(const AVFrame *frame, unsigned texture, unsigned) {
    Open open;
    Register share;
    if (!wglGetCurrentContext() ||
        !load(open, "wglDXOpenDeviceNV") || !load(close_, "wglDXCloseDeviceNV") ||
        !load(share, "wglDXRegisterObjectNV") || !load(release_, "wglDXUnregisterObjectNV") ||
        !load(lock_, "wglDXLockObjectsNV") || !load(unlock_, "wglDXUnlockObjectsNV"))
      return false;
    auto *hw = decoder(frame);
    device_ = av_buffer_ref(pool(frame)->device_ref);
    if (!device_ || !processor_.Init(0, hw->device, 0))
      return false;
    D3D11_TEXTURE2D_DESC desc = {};
    desc.Width = frame->width;
    desc.Height = frame->height;
    desc.ArraySize = 1;
    desc.MipLevels = 1;
    desc.SampleDesc.Count = 1;
    desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
    if (FAILED(hw->device->CreateTexture2D(&desc, nullptr, target_.GetAddressOf())))
      return false;
    interop_ = open(hw->device);
    if (!interop_)
      return false;
    constexpr GLenum read_only = 0; // WGL_ACCESS_READ_ONLY_NV
    shared_ = share(interop_, target_.Get(), texture, GL_TEXTURE_2D, read_only);
    return shared_ != nullptr;
  }

  bool matches(const AVFrame *frame) const {
    return device_ && device_->data == pool(frame)->device_ref->data;
  }

  bool upload(const AVFrame *frame) {
    if (locked_ && !unlock_(interop_, 1, &shared_))
      return false;
    locked_ = false;
    auto *hw = decoder(frame);
    auto *src = reinterpret_cast<ID3D11Texture2D *>(frame->data[0]);
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC desc = {};
    desc.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
    desc.InputWidth = desc.OutputWidth = frame->width;
    desc.InputHeight = desc.OutputHeight = frame->height;
    desc.InputFrameRate = desc.OutputFrameRate = DXGI_RATIONAL{60, 1};
    const auto color = frame->colorspace == AVCOL_SPC_BT709
                           ? DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
                           : DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601;
    hw->lock(hw->lock_ctx);
    bool ok = processor_.Process(src, target_.Get(), frame->width, frame->height, desc,
                                 color, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                                 static_cast<int>(reinterpret_cast<uintptr_t>(frame->data[1])));
    hw->unlock(hw->lock_ctx);
    // Keep GL ownership through the paint callback and idle repaints.
    locked_ = ok && lock_(interop_, 1, &shared_);
    return locked_;
  }

  ~DesktopTextures() {
    if (locked_)
      unlock_(interop_, 1, &shared_);
    if (shared_)
      release_(interop_, shared_);
    if (interop_)
      close_(interop_);
    av_buffer_unref(&device_);
  }
};
