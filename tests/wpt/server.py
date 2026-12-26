"""Serve a web-platform-tests checkout to browsers on this computer only.

    python tests/wpt/server.py CHECKOUT

WPT's own server with its handlers, on 127.0.0.1 and with names below
`.localhost`, which browsers resolve themselves: the hosts file stays as it
is. `report.js` and `driver.js` take the places meant for them."""
import multiprocessing
import os
import sys
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
# (The server's processes import this file again.)
ROOT = os.environ.get("WPT_ROOT") or os.path.abspath(sys.argv[1])
os.environ["WPT_ROOT"] = ROOT
sys.path.insert(0, os.path.join(ROOT, "tools"))
import localpaths  # noqa: E402,F401
from serve import serve  # noqa: E402

if parent := multiprocessing.parent_process():
    # One of the servers: it ends with the program that started it.
    threading.Thread(target=lambda: (parent.join(), os._exit(0)), daemon=True).start()

HOST, OTHER, PORT = "web-platform.localhost", "not-web-platform.localhost", 8710


class Config(serve.ConfigBuilder):
    def __init__(self, logger, *args, **kwargs):
        super().__init__(logger, *args, **kwargs)
        self.browser_host = HOST
        self.alternate_hosts = {"alt": OTHER}
        self.server_host = "127.0.0.1"
        self.ports = {**serve.ConfigBuilder._default["ports"], "http": [PORT, "auto"], "https": ["auto", "auto"], "h2": ["auto"]}
        self.check_subdomains = False
        self.logging = {"level": "error", "suppress_handler_traceback": True}


def routes(logger, aliases, config):
    builder = serve.get_route_builder(logger, aliases, config)
    for name, file in (("testharnessreport.js", "report.js"), ("testdriver-vendor.js", "driver.js")):
        builder.add_static(os.path.join(HERE, file), {}, "text/javascript;charset=utf8", f"/resources/{name}")
    return builder


if __name__ == "__main__":
    serve.run(config_cls=Config, route_builder=routes, mp_context=multiprocessing.get_context("spawn"), h2=False)
