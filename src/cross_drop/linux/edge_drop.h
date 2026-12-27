// A short-lived X11 drop destination. The original drag owner keeps its grab.
#pragma once

#include <flutter_linux/flutter_linux.h>
#include <gtk/gtk.h>
#include <gdk/gdkx.h>

class EdgeDrop {
 public:
  ~EdgeDrop() { Close(); }

  void Show(FlMethodCall* request) {
    Close();
    request_ = FL_METHOD_CALL(g_object_ref(request));
    GdkDisplay* display = gdk_display_get_default();
    auto* pointer = gdk_seat_get_pointer(gdk_display_get_default_seat(display));
    int x = 0, y = 0;
    GdkModifierType state{};
    gdk_window_get_device_position(gdk_get_default_root_window(), pointer,
                                   &x, &y, &state);
    auto* monitor = gdk_display_get_monitor_at_point(display, x, y);
    if (!monitor || !(state & GDK_BUTTON1_MASK)) {
      Close();
      return;
    }

    GdkRectangle area;
    gdk_monitor_get_geometry(monitor, &area);
    window_ = gtk_window_new(GTK_WINDOW_POPUP);
    auto* popup = GTK_WINDOW(window_);
    gtk_window_set_title(popup, "DirectDesk Drop");
    gtk_window_set_accept_focus(popup, FALSE);
    gtk_window_set_default_size(popup, 230, 86);
    gtk_window_move(popup, CLAMP(x - 115, area.x, area.x + area.width - 230),
                    CLAMP(y - 43, area.y, area.y + area.height - 86));
    auto* text = gtk_label_new(nullptr);
    gtk_label_set_markup(GTK_LABEL(text),
                         "<b>DirectDesk</b>\n松开文件，选择远端目录");
    gtk_label_set_justify(GTK_LABEL(text), GTK_JUSTIFY_CENTER);
    gtk_container_add(GTK_CONTAINER(popup), text);
    gtk_drag_dest_set(window_, GTK_DEST_DEFAULT_ALL, nullptr, 0, GDK_ACTION_COPY);
    gtk_drag_dest_add_uri_targets(window_);
    g_signal_connect(window_, "drag-data-received", G_CALLBACK(Receive), this);
    gtk_widget_show_all(window_);
    // A stationary XDND source only discovers a newly mapped target on motion.
    // A zero relative move inside this popup preserves the exact physical pixel.
    auto* target = gtk_widget_get_window(window_);
    if (GDK_IS_X11_WINDOW(target)) {
      XWarpPointer(GDK_DISPLAY_XDISPLAY(display), GDK_WINDOW_XID(target),
                   None, 0, 0, 0, 0, 0, 0);
      gdk_display_flush(display);
    }
  }

  void Close(FlValue* paths = nullptr) {
    if (window_) {
      gtk_widget_destroy(window_);
      window_ = nullptr;
    }
    if (request_) {
      fl_method_call_respond_success(request_, paths, nullptr);
      g_clear_object(&request_);
    }
  }

  static FlValue* LocalFiles(GtkSelectionData* data) {
    g_auto(GStrv) uris = gtk_selection_data_get_uris(data);
    if (!uris || g_strv_length(uris) > 128) return fl_value_new_list();
    g_autoptr(FlValue) paths = fl_value_new_list();
    for (int i = 0; uris[i]; ++i) {
      g_autofree gchar* host = nullptr;
      g_autofree gchar* path = g_filename_from_uri(uris[i], &host, nullptr);
      if (!path || (host && g_ascii_strcasecmp(host, "localhost") != 0) ||
          !g_utf8_validate(path, -1, nullptr)) {
        return fl_value_new_list();
      }
      fl_value_append_take(paths, fl_value_new_string(path));
    }
    return g_steal_pointer(&paths);
  }

 private:
  static void Receive(GtkWidget*, GdkDragContext*, gint, gint,
                      GtkSelectionData* data, guint, guint, gpointer user_data) {
    g_autoptr(FlValue) paths = LocalFiles(data);
    static_cast<EdgeDrop*>(user_data)->Close(paths);
  }

  GtkWidget* window_ = nullptr;
  FlMethodCall* request_ = nullptr;
};
