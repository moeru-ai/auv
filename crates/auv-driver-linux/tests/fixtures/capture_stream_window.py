"""Test-owned GTK4 window for the opt-in Linux window stream test.

It redraws on every frame clock tick, so the compositor has new content for
every capture. It quits when stdin closes. argv[1] is a unique title so the
test binds to this window only.
"""

import sys

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib, Gtk  # noqa: E402 - must follow gi.require_version


def emit(*parts: object) -> None:
    print(*parts, flush=True)


app = Gtk.Application(flags=Gio.ApplicationFlags.NON_UNIQUE)


def activate(app: Gtk.Application) -> None:
    window = Gtk.ApplicationWindow(application=app, title=sys.argv[1])
    window.set_default_size(480, 320)
    area = Gtk.DrawingArea()
    window.set_child(area)
    frame = [0]

    def draw(_area: Gtk.DrawingArea, cr: object, width: int, height: int) -> None:
        hue = (frame[0] % 120) / 120.0
        cr.set_source_rgb(hue, 1.0 - hue, 0.5)
        cr.paint()
        cr.set_source_rgb(1, 1, 1)
        cr.rectangle((frame[0] * 7) % max(width - 40, 1), height / 2 - 20, 40, 40)
        cr.fill()

    area.set_draw_func(draw)

    def tick(_widget: Gtk.Widget, _clock: object) -> bool:
        frame[0] += 1
        area.queue_draw()
        return GLib.SOURCE_CONTINUE

    area.add_tick_callback(tick)

    def command(_source: object, _condition: GLib.IOCondition) -> bool:
        line = sys.stdin.readline()
        if not line:
            app.quit()
            return False
        return True

    GLib.io_add_watch(sys.stdin, GLib.IO_IN | GLib.IO_HUP, command)
    GLib.timeout_add_seconds(120, lambda: (app.quit(), False)[1])
    window.present()
    emit("ready")


app.connect("activate", activate)
app.run([])
