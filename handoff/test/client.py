"""Exercise the served page in WebKit with a private, disposable display."""
import json
from pathlib import Path
import sys
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from webkit import display_session, window


def exercise(config):
    from gi.repository import GLib, Gtk, WebKit2

    if urlsplit(config['url']).hostname != '127.0.0.1':
        raise ValueError('Use an isolated local fixture')
    win, view = window(config['width'], config['height'], 1)
    result = {}

    def fail(message):
        result['error'] = str(message)
        Gtk.main_quit()
        return False

    def saved(web, task):
        try:
            web.get_snapshot_finish(task).write_to_png(config['snapshot'])
            Gtk.main_quit()
        except Exception as exc:
            fail(exc)

    def checked(web, task):
        try:
            value = web.call_async_javascript_function_finish(task)
            result.update(json.loads(value.to_string()))
            if config.get('snapshot'):
                web.get_snapshot(WebKit2.SnapshotRegion.VISIBLE, WebKit2.SnapshotOptions.NONE, None, saved)
            else:
                Gtk.main_quit()
        except Exception as exc:
            fail(exc)

    def loaded(web, event):
        if event == WebKit2.LoadEvent.FINISHED:
            web.call_async_javascript_function(config['checks'], -1, None, None, None, None, checked)

    view.connect('load-changed', loaded)
    view.connect('web-process-terminated', lambda *_: fail('Web process terminated'))
    win.show_all()
    GLib.timeout_add_seconds(20, fail, 'Client test timed out')
    view.load_uri(config['url'])
    Gtk.main()
    win.destroy()
    return result


if __name__ == '__main__':
    with display_session():
        print(json.dumps(exercise(json.load(sys.stdin))))
