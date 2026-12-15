#!/usr/bin/python3
import http.server
import json
import os
import secrets
import sys
from pathlib import Path

VERSION = "0.1.2"
BUILD = "old-1"
FAIL_LIVE = False

if "--version" in sys.argv:
    print(f"nacho-acp-proxy {VERSION} (proxy_api=17, build_id={BUILD})")
    sys.exit()

port = int(os.environ["NACHO_ACP_PORT"])
identity = dict(ok=True, proxy_api=17, version=VERSION, build_id=BUILD,
                instance_generation=secrets.token_hex(8))
if FAIL_LIVE and port:
    identity["build_id"] = "unexpected"


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        authorized = self.headers.get("Authorization") == "Bearer " + os.environ["NACHO_ACP_TOKEN"]
        self.send_response(200 if authorized else 401)
        self.end_headers()
        self.wfile.write(json.dumps(identity if authorized else {}).encode())

    def do_POST(self):
        self.send_response(409 if (Path.home() / "busy").exists() else 204)
        self.end_headers()


server = http.server.HTTPServer(("127.0.0.1", port), Handler)
print(f"nacho-acp-proxy listening on 127.0.0.1:{server.server_port}", flush=True)
server.serve_forever()
