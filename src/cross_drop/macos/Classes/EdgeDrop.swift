import Cocoa
import FlutterMacOS

// This non-activating panel belongs only to the requesting Flutter view.
final class EdgeDrop: NSView {
  private var pending: FlutterResult?
  private var panel: NSPanel?

  func show(_ result: @escaping FlutterResult) {
    close()
    let cursor = NSEvent.mouseLocation
    guard NSEvent.pressedMouseButtons & 1 != 0,
          let area = NSScreen.screens.first(where: {
            $0.frame.insetBy(dx: -0.5, dy: -0.5).contains(cursor)
          })?.frame else {
      result(nil)
      return
    }
    let frame = NSRect(x: min(max(area.minX, cursor.x - 115), area.maxX - 230),
                       y: min(max(area.minY, cursor.y - 43), area.maxY - 86),
                       width: 230, height: 86)
    let popup = NSPanel(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel],
                        backing: .buffered, defer: false)
    popup.level = .floating
    popup.hidesOnDeactivate = false
    popup.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
    popup.isReleasedWhenClosed = false
    popup.contentView = self
    if subviews.isEmpty {
      let text = NSTextField(labelWithString: "DirectDesk\n松开文件，选择远端目录")
      text.alignment = .center
      text.frame = NSRect(x: 4, y: 20, width: 222, height: 46)
      addSubview(text)
      registerForDraggedTypes([.fileURL])
    }
    pending = result
    panel = popup
    popup.orderFrontRegardless()
  }

  func close(_ paths: [String] = []) {
    let result = pending
    pending = nil
    panel?.orderOut(nil)
    panel?.contentView = nil
    panel = nil
    result?(paths)
  }

  override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
    return sender.draggingSourceOperationMask.contains(.copy) ? .copy : []
  }

  static func localPaths(_ sender: NSDraggingInfo) -> [String]? {
    let options: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
    guard sender.draggingSourceOperationMask.contains(.copy),
          let urls = sender.draggingPasteboard.readObjects(
            forClasses: [NSURL.self], options: options) as? [URL],
          (1...128).contains(urls.count),
          urls.allSatisfy({ $0.isFileURL && ["", "localhost"].contains($0.host ?? "") }) else {
      return nil
    }
    return urls.map { $0.path }
  }

  override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
    guard let paths = EdgeDrop.localPaths(sender) else {
      close()
      return false
    }
    close(paths)
    return true
  }
}
