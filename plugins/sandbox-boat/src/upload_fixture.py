import http.client
import json
import sys
import time

if sys.platform == "linux":
    import resource
    limit = 96 * 1024 * 1024
    resource.setrlimit(resource.RLIMIT_AS, (limit, limit))


class UploadConnection:
    expected = 1
    retry = True

    def __init__(self, host, port, timeout):
        assert host == "worker.invalid"

    def request(self, method, path, body, headers):
        assert headers["Authorization"] == "Bearer test"
        assert method == "PUT" and path.endswith(f"/part/{self.expected}")
        assert 0 < len(body) <= 8 * 1024 * 1024
        self.tag = f"{self.expected}-{len(body)}"

    def getresponse(self):
        if self.retry:
            self.status = 503
            UploadConnection.retry = False
        else:
            self.status = 200
            UploadConnection.expected += 1
        return self

    def read(self, size):
        return json.dumps({"etag": self.tag}).encode()

    def close(self):
        pass


http.client.HTTPSConnection = UploadConnection
time.sleep = lambda seconds: None
