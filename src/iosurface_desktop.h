#pragma once
// Bind VideoToolbox's IOSurface planes to rectangle textures. Keep the
// CVPixelBuffer alive until GL has consumed the previous draw.
#include <CoreVideo/CoreVideo.h>
#include <IOSurface/IOSurface.h>
#include <OpenGL/gl3.h>
#include <OpenGL/OpenGL.h>
#include <OpenGL/CGLIOSurface.h>

class DesktopTextures {
  CGLContextObj context_ = nullptr;
  GLuint names_[2] = {};
  CVPixelBufferRef current_ = nullptr;

  static CVPixelBufferRef pixels(const AVFrame *frame) {
    return reinterpret_cast<CVPixelBufferRef>(frame->data[3]);
  }

  void retire() {
    if (current_) {
      // The encoder may recycle a buffer as soon as its last reference
      // goes away. Wait for the last sampling command before releasing it.
      glFinish();
      CVPixelBufferRelease(current_);
      current_ = nullptr;
    }
  }

public:
  static bool supported(const AVFrame *frame) {
    if (frame->format != AV_PIX_FMT_VIDEOTOOLBOX || !frame->hw_frames_ctx || !pixels(frame))
      return false;
    const auto buffer = pixels(frame);
    return CVPixelBufferGetPixelFormatType(buffer) ==
               kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange &&
           CVPixelBufferGetPlaneCount(buffer) == 2 && CVPixelBufferGetIOSurface(buffer) &&
           CVPixelBufferGetWidth(buffer) == size_t(frame->width) &&
           CVPixelBufferGetHeight(buffer) == size_t(frame->height);
  }

  bool attach(const AVFrame *, unsigned y, unsigned uv) {
    context_ = CGLGetCurrentContext();
    names_[0] = y;
    names_[1] = uv;
    return context_ != nullptr;
  }

  bool matches(const AVFrame *) const { return context_ == CGLGetCurrentContext(); }

  bool upload(const AVFrame *frame) {
    retire();
    const auto buffer = pixels(frame);
    const auto surface = CVPixelBufferGetIOSurface(buffer);
    for (int i = 0; i < 2; ++i) {
      glBindTexture(GL_TEXTURE_RECTANGLE, names_[i]);
      CGLError err = CGLTexImageIOSurface2D(
          context_, GL_TEXTURE_RECTANGLE, i == 0 ? GL_R8 : GL_RG8,
          frame->width >> i, frame->height >> i, i == 0 ? GL_RED : GL_RG,
          GL_UNSIGNED_BYTE, surface, i);
      glBindTexture(GL_TEXTURE_RECTANGLE, 0);
      if (err != kCGLNoError)
        return false;
    }
    current_ = CVPixelBufferRetain(buffer);
    return current_ != nullptr;
  }

  ~DesktopTextures() { retire(); }
};
