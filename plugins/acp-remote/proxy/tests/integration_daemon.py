import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

oauth = "/api/integration/test/connect/oauth"


class Daemon(BaseHTTPRequestHandler):
    def reply(self, data):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps({"data": data}).encode())

    def do_GET(self):
        if self.path == oauth + "/attempt":
            return self.reply({"status": "pending"})
        assert self.path == "/api/integration"
        self.server.probes += 1
        methods = [{"type": "key"}]
        if self.server.probes >= 3:
            methods.append({
                "id": "browser",
                "type": "oauth",
                "form": [{"key": "region", "default": "west"}],
            })
        self.reply([{"id": "test", "methods": methods}])

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == oauth:
            assert body == {"methodID": "browser", "answer": {"region": "west"}}
            return self.reply({"attemptID": "attempt", "mode": "auto", "paste": True})
        assert self.path == oauth + "/attempt/complete"
        assert body == {"code": "http://127.0.0.1:1234/callback?code=test"}
        self.send_response(204)
        self.end_headers()


server = HTTPServer(("127.0.0.1", int(sys.argv[1])), Daemon)
server.probes = 0
server.serve_forever()
