"""Off-screen Linux WebKitGTK renderer. Uses a private Unix socket and no desktop."""
import base64
from contextlib import contextmanager
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import gi

gi.require_version('Gtk', '3.0')
gi.require_version('Gdk', '3.0')
gi.require_version('WebKit2', '4.1')


def window(width, height, scale):
    from gi.repository import Gdk, Gtk, WebKit2

    # Broadway has no physical monitor and can report -1 DPI.
    Gtk.Settings.get_default().set_property('gtk-xft-dpi', 96 * 1024)
    Gdk.Screen.get_default().set_resolution(96.0)

    win = Gtk.OffscreenWindow()
    context = WebKit2.WebContext.new_ephemeral()
    view = WebKit2.WebView.new_with_context(context)
    settings = view.get_settings()
    settings.set_hardware_acceleration_policy(WebKit2.HardwareAccelerationPolicy.NEVER)
    settings.set_enable_page_cache(False)
    view.set_size_request(width * scale, height * scale)
    view.set_zoom_level(scale)
    win.add(view)
    return win, view


def render(task):
    from gi.repository import GLib, Gtk, WebKit2

    frames = []
    errors = []
    width, height = task['viewport']['width'], task['viewport']['height']
    win, view = window(width, height, 2)

    def fail(message):
        errors.append(str(message))
        Gtk.main_quit()
        return False

    def snapshot(web, result):
        try:
            surface = web.get_snapshot_finish(result)
            buf = io.BytesIO()
            surface.write_to_png(buf)
            frames.append(base64.b64encode(buf.getvalue()).decode('ascii'))
            if len(frames) == len(task['steps']):
                Gtk.main_quit()
            else:
                advance()
        except Exception as exc:
            fail(exc)

    def evaluated(web, result):
        try:
            if not web.evaluate_javascript_finish(result).to_boolean():
                raise ValueError('Expected visible checkpoint at step ' + str(len(frames) + 1))
            web.get_snapshot(WebKit2.SnapshotRegion.VISIBLE, WebKit2.SnapshotOptions.NONE, None, snapshot)
        except Exception as exc:
            fail(exc)

    def advance():
        step = task['steps'][len(frames)]
        # The worker contract uses synchronous transitions with a visible marker at each step.
        script = """((step) => {
          if (step.click) document.querySelector(step.click).click();
          const el = document.querySelector(step.expect);
          if (innerWidth !== step.width || innerHeight !== step.height || devicePixelRatio !== 2) return false;
          if (!el || getComputedStyle(el).visibility !== 'visible') return false;
          const rect = el.getBoundingClientRect();
          return rect.width > 0 && rect.height > 0 && rect.top >= 0 && rect.bottom <= innerHeight;
        })(""" + json.dumps({**step, 'width': width, 'height': height}) + ')'
        view.evaluate_javascript(script, -1, None, None, None, evaluated)

    def loaded(web, state):
        if state == WebKit2.LoadEvent.FINISHED:
            advance()

    view.connect('load-changed', loaded)
    view.connect('web-process-terminated', lambda *_: fail('Web process terminated'))
    win.show_all()
    GLib.timeout_add_seconds(20, fail, 'WebKit timed out')
    view.load_html(task['html'], 'about:blank')
    Gtk.main()
    win.destroy()
    if errors:
        raise RuntimeError(errors[0])
    return frames


@contextmanager
def display_session():
    with tempfile.TemporaryDirectory(prefix='rz-') as tmp:
        sock = Path(tmp) / 'display.sock'
        os.environ.update(GDK_BACKEND='broadway', BROADWAY_DISPLAY=':1', XDG_RUNTIME_DIR=tmp)
        with subprocess.Popen(['broadwayd', '--unixsocket', str(sock), ':1'], stdout=subprocess.DEVNULL) as display:
            try:
                deadline = time.monotonic() + 3
                while not sock.exists():
                    if display.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError('Private off-screen display unavailable')
                    time.sleep(0.01)
                yield
            finally:
                display.terminate()


if __name__ == '__main__':
    with display_session():
        print(json.dumps(render(json.load(sys.stdin))))
