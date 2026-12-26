// Native OLE destination on the Flutter platform thread, reusing the view's
// IDropTarget. No keyboard focus, mouse capture, or system cursor changes.
#pragma once

#include <algorithm>
#include <flutter/method_result.h>
#include <flutter/standard_method_codec.h>
#include <windows.h>
#include <ole2.h>

namespace {
class EdgeDrop {
 public:
  using Result = flutter::MethodResult<flutter::EncodableValue>;

  void Show(IDropTarget* target, std::unique_ptr<Result> result) {
    Close();
    POINT cursor{};
    MONITORINFO monitor{};
    monitor.cbSize = sizeof(monitor);
    if (GetAsyncKeyState(VK_LBUTTON) >= 0 || !GetCursorPos(&cursor) ||
        !GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &monitor)) {
      result->Success();
      return;
    }
    const RECT bounds = monitor.rcMonitor;
    const LONG width = (std::min<LONG>)(272, bounds.right - bounds.left);
    const LONG height = (std::min<LONG>)(80, bounds.bottom - bounds.top);
    const int x = (std::clamp<LONG>)(cursor.x - width / 2, bounds.left, bounds.right - width);
    const int y = (std::clamp<LONG>)(cursor.y - height / 2, bounds.top, bounds.bottom - height);
    popup_ = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, L"STATIC",
        L"DirectDesk  \u00b7  \u677e\u5f00\u6587\u4ef6\uff0c\u9009\u62e9\u8fdc\u7aef\u76ee\u5f55",
        WS_POPUP | WS_BORDER | SS_CENTER | SS_CENTERIMAGE | SS_NOTIFY,
        x, y, width, height, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    if (!popup_ || FAILED(RegisterDragDrop(popup_, target))) {
      if (popup_) DestroyWindow(popup_);
      popup_ = nullptr;
      result->Error("unavailable", "Cannot create drop destination");
      return;
    }
    result_ = std::move(result);
    SendMessageW(popup_, WM_SETFONT, reinterpret_cast<WPARAM>(GetStockObject(DEFAULT_GUI_FONT)), FALSE);
    ShowWindow(popup_, SW_SHOWNOACTIVATE);
  }

  bool Contains(POINTL point) const {
    RECT rect{};
    return popup_ && GetWindowRect(popup_, &rect) && PtInRect(&rect, {point.x, point.y});
  }

  void Close(const flutter::EncodableList& files = {}) {
    if (!popup_) return;
    RevokeDragDrop(popup_);
    DestroyWindow(popup_);
    popup_ = nullptr;
    auto result = std::move(result_);
    result->Success(flutter::EncodableValue(files));
  }

 private:
  HWND popup_ = nullptr;
  std::unique_ptr<Result> result_;
};
}  // namespace
