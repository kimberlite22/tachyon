#include <gtk/gtk.h>
#include <X11/Xlib.h>
#include <X11/Xatom.h>
#include <stdbool.h>

// Dragging a native tab must work before the first Chromium page is loaded.
// Borrow winit's Xlib display instead of opening another X connection.
static Display *drag_display;

void tachyon_drag_display(Display *display) {
    drag_display = display;
}

bool tachyon_pointer(int *x, int *y) {
    if (!drag_display) return false;
    Window root, child;
    int local_x, local_y;
    unsigned int mask;
    return XQueryPointer(drag_display, DefaultRootWindow(drag_display), &root, &child,
                         x, y, &local_x, &local_y, &mask) && (mask & Button1Mask);
}

void tachyon_menu_owner(Window menu, Window owner) {
    if (!drag_display || !menu || !owner) return;
    XSetTransientForHint(drag_display, menu, owner);
    XFlush(drag_display);
}

void tachyon_work_area(int x, int y, int *rect) {
    // GDK monitor geometry is in logical units. Use the same physical
    // coordinates that winit uses for the menu button.
    GdkRectangle area = {0, 0, x, y};
    int scale = 1;
    if (gtk_init_check(NULL, NULL)) {
        GdkDisplay *display = gdk_display_get_default();
        for (int i = 0; i < gdk_display_get_n_monitors(display); ++i) {
            GdkMonitor *monitor = gdk_display_get_monitor(display, i);
            GdkRectangle bounds;
            gdk_monitor_get_geometry(monitor, &bounds);
            int factor = gdk_monitor_get_scale_factor(monitor);
            if (x >= bounds.x * factor && x < (bounds.x + bounds.width) * factor &&
                y >= bounds.y * factor && y < (bounds.y + bounds.height) * factor) {
                gdk_monitor_get_workarea(monitor, &area);
                scale = factor;
                break;
            }
        }
    }
    rect[0] = area.x * scale;
    rect[1] = area.y * scale;
    rect[2] = (area.x + area.width) * scale;
    rect[3] = (area.y + area.height) * scale;
}

int tachyon_window_origin(Window win, int *x, int *y) {
    Window child;
    XWindowAttributes attrs;
    if (!drag_display || !XGetWindowAttributes(drag_display, win, &attrs)) return 0;
    XTranslateCoordinates(drag_display, win, DefaultRootWindow(drag_display), 0, 0, x, y, &child);
    return attrs.width;
}

int tachyon_drop_target(int x, int y, Window above, const Window *ours, size_t count) {
    if (!drag_display) return -1;
    Window root = DefaultRootWindow(drag_display);
    Atom key = XInternAtom(drag_display, "_NET_CLIENT_LIST_STACKING", True);
    Atom type;
    int bits;
    unsigned long length = 0, left;
    unsigned char *data = NULL;
    if (key != None)
        XGetWindowProperty(drag_display, root, key, 0, 65536, False, XA_WINDOW,
                           &type, &bits, &length, &left, &data);
    // Without a window manager we can still join two of our own windows.
    const Window *stack = length ? (const Window *)data : ours;
    int result = -1;
    for (size_t i = length ? length : count; i > 0; --i) {
        Window win = stack[i-1], child;
        if (win == above) continue;
        XWindowAttributes attrs;
        int lx, ly;
        if (!XGetWindowAttributes(drag_display, win, &attrs) || attrs.map_state != IsViewable)
            continue;
        if (!XTranslateCoordinates(drag_display, root, win, x, y, &lx, &ly, &child) ||
            lx < 0 || ly < 0 || lx >= attrs.width || ly >= attrs.height)
            continue;
        for (size_t j = 0; j < count; ++j) {
            if (ours[j] == win) result = (int)j;
        }
        break;
    }
    if (data) XFree(data);
    return result;
}

static Window child_parent(Display *display, Window child) {
    Window root, parent, *children = NULL;
    unsigned int count;
    if (!XQueryTree(display, child, &root, &parent, &children, &count))
        return None;
    if (children) XFree(children);
    return parent;
}

bool tachyon_reparent_x11(Display *display, Window child, Window parent) {
    if (!display || !child || !parent) return false;
    Window old = child_parent(display, child);
    if (!old) return false;
    if (old == parent) return true;
    XReparentWindow(display, child, parent, 0, 0);
    // Wait for the server to confirm the move before retiring the old parent.
    return child_parent(display, child) == parent;
}

// Read the desktop setting without starting GTK just to show a blank tab.
bool tachyon_reduced_motion(void) {
    GSettingsSchemaSource *source = g_settings_schema_source_get_default();
    if (!source) return false;
    GSettingsSchema *schema = g_settings_schema_source_lookup(source, "org.gnome.desktop.interface", TRUE);
    if (!schema) return false;
    bool reduced = false;
    if (g_settings_schema_has_key(schema, "enable-animations")) {
        GSettings *settings = g_settings_new_full(schema, NULL, NULL);
        reduced = !g_settings_get_boolean(settings, "enable-animations");
        g_object_unref(settings);
    }
    g_settings_schema_unref(schema);
    return reduced;
}

bool tachyon_ctrl_down(void) {
    if (!drag_display) return false;
    Window root, child;
    int x, y, local_x, local_y;
    unsigned int mask;
    return XQueryPointer(drag_display, DefaultRootWindow(drag_display), &root, &child,
                         &x, &y, &local_x, &local_y, &mask) && (mask & ControlMask);
}

// A window manager may temporarily grab the keyboard while mapping a menu.
// Ask X11 which window has focus when processing the queued focus notification.
Window tachyon_foreground_window(void) {
    Window focus = None;
    int revert;
    if (drag_display) XGetInputFocus(drag_display, &focus, &revert);
    return focus;
}
