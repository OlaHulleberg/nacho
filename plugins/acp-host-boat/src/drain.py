
import atexit


def abort_drain(port, token):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        conn.request("POST", "/v1/drain/abort", headers={"Authorization": "Bearer " + token})
        conn.getresponse().close()
    except (OSError, http.client.HTTPException):
        pass
    finally:
        conn.close()


proxy_request = request


def request(port, token, drain=False):
    result = proxy_request(port, token, drain)
    if drain and result == 409 and spec.get("defer_if_busy"):
        sys.exit(75)
    if drain and result == 204:
        atexit.register(abort_drain, port, token)
    return result
