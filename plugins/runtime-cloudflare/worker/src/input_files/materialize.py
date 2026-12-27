import base64
import http.client
import json
import os
import secrets
import ssl
import sys
import urllib.error
import urllib.request

USER_AGENT = "nacho-sandbox-input/1.0"


class AttachmentError(Exception):
    pass


def failure_reason(error):
    if isinstance(error, AttachmentError):
        return error.args[0]
    if isinstance(error, urllib.error.HTTPError):
        return f"http_{error.code}"
    cause = error.reason if isinstance(error, urllib.error.URLError) else error
    if isinstance(cause, TimeoutError):
        return "timeout"
    if isinstance(cause, ssl.SSLError):
        return "ssl_error"
    if isinstance(error, http.client.IncompleteRead):
        return "truncated"
    if isinstance(error, http.client.BadStatusLine):
        return "bad_status"
    if isinstance(error, (urllib.error.URLError, ConnectionError, http.client.HTTPException)):
        return "network_error"
    if isinstance(error, OSError) and error.filename is not None:
        return "filesystem_error"
    if isinstance(error, OSError):
        return "io_error"
    return "error"


def materialize(url, path, size):
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    directory, name = os.path.split(path)
    try:
        os.mkdir(directory, mode=0o700)
    except FileExistsError:
        pass
    root = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(root)
        if info.st_uid != os.geteuid() or info.st_mode & 0o077:
            raise AttachmentError("unsafe_directory")
        temp = "." + secrets.token_hex(16)
        fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=root)
        try:
            with os.fdopen(fd, "wb") as output, urllib.request.urlopen(request, timeout=300) as source:
                length = source.headers.get("Content-Length")
                if source.status != 200:
                    raise AttachmentError("bad_status")
                if length is not None and (not length.isdecimal() or int(length) != size):
                    raise AttachmentError("size_mismatch")
                remaining = size
                while remaining:
                    block = source.read(min(remaining, 128 * 1024))
                    if not block:
                        raise AttachmentError("truncated")
                    output.write(block)
                    remaining -= len(block)
                if length is None and source.read(1):
                    raise AttachmentError("size_mismatch")
            os.replace(temp, name, src_dir_fd=root, dst_dir_fd=root)
        except BaseException:
            os.unlink(temp, dir_fd=root)
            raise
    finally:
        os.close(root)
    print(path)


try:
    materialize(*json.loads(base64.b64decode(sys.argv[1])))
except Exception as error:
    sys.exit(f"Failed to materialize sandbox attachment: {failure_reason(error)}")
