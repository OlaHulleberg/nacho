import base64
import json
import os
from pathlib import Path
import stat
import sys
import urllib.parse

root = Path(sys.argv[1])
operation = sys.argv[2]

def send_part(upload, number, data):
    import http.client
    import time

    url = urllib.parse.urlsplit(upload["url"])
    if url.scheme != "https" or not url.hostname or "@" in url.netloc or url.query or url.fragment:
        raise ValueError("Invalid upload endpoint")
    path = f"{url.path}/part/{number}"
    headers = {"Authorization": "Bearer " + upload["token"], "Content-Type": "application/octet-stream"}
    for attempt in range(3):
        conn = http.client.HTTPSConnection(url.hostname, url.port, timeout=60)
        try:
            conn.request("PUT", path, body=data, headers=headers)
            response = conn.getresponse()
            if response.status == 200:
                return json.loads(response.read(4096))["etag"]
            if response.status != 429 and response.status < 500:
                raise ValueError(f"Upload rejected: {response.status}")
        except (OSError, http.client.HTTPException):
            pass
        finally:
            conn.close()
        if attempt < 2:
            time.sleep(2 ** attempt)
    raise ValueError("File transfer interrupted; retry attaching the file")


def upload_output(fd, info):
    upload = json.loads(os.environ["NACHO_UPLOAD"])
    if not stat.S_ISREG(info.st_mode) or info.st_size > min(upload["limit"], 512 * 1024 * 1024):
        raise ValueError("Expected a regular file up to 512 MiB")
    part_bytes = upload["part_bytes"]
    if part_bytes != 8 * 1024 * 1024:
        raise ValueError("Invalid upload part size")
    etags = []
    remaining = info.st_size
    with os.fdopen(fd, "rb", closefd=False) as file:
        while remaining:
            size = min(remaining, part_bytes)
            data = file.read(size)
            if len(data) != size:
                raise ValueError("File truncated during upload")
            etags.append(send_part(upload, len(etags) + 1, data))
            remaining -= size
            del data
    final = os.fstat(fd)
    if (final.st_size, final.st_mtime_ns, final.st_ctime_ns) != (info.st_size, info.st_mtime_ns, info.st_ctime_ns):
        raise ValueError("File changed during upload")
    print(json.dumps(dict(size_bytes=info.st_size, etags=etags)))


def download_file(output, request):
    import http.client

    size = request["object"]["size_bytes"]
    url = urllib.parse.urlsplit(request["url"])
    if url.scheme != "https" or not url.hostname or "@" in url.netloc or url.query or url.fragment:
        raise ValueError("Invalid file endpoint")
    if not 0 <= size <= 512 * 1024 * 1024:
        raise ValueError("Invalid file size")
    conn = http.client.HTTPSConnection(url.hostname, url.port, timeout=60)
    try:
        conn.request("GET", url.path)
        response = conn.getresponse()
        if response.status != 200 or response.getheader("Content-Length") != str(size):
            raise ValueError("File unavailable")
        remaining = size
        while remaining:
            chunk = response.read(min(remaining, 128 * 1024))
            if not chunk:
                raise ValueError("Incomplete file")
            output.write(chunk)
            remaining -= len(chunk)
    finally:
        conn.close()


def import_file():
    import secrets

    request = json.loads(os.environ["NACHO_UPLOAD"])
    path = request["path"]
    parts = path.split("/")
    if len(path) > 1024 or "\\" in path or ":" in path or any(not p or p.startswith(".") for p in parts):
        raise ValueError("Invalid workspace path")
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY
    parent = os.open(root, flags)
    try:
        for part in parts[:-1]:
            try:
                os.mkdir(part, 0o700, dir_fd=parent)
            except FileExistsError:
                pass
            child = os.open(part, flags, dir_fd=parent)
            os.close(parent)
            parent = child
        temp = ".import-" + secrets.token_hex(16)
        fd = os.open(temp, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600, dir_fd=parent)
        try:
            with os.fdopen(fd, "wb") as output:
                download_file(output, request)
            os.link(temp, parts[-1], src_dir_fd=parent, dst_dir_fd=parent, follow_symlinks=False)
        finally:
            os.unlink(temp, dir_fd=parent)
    finally:
        os.close(parent)
    print(json.dumps(dict(size_bytes=request["object"]["size_bytes"])))


def read_bytes():
    parts = os.environ["NACHO_READ_PATH"].split("/")
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    fd = os.open(root, flags | os.O_DIRECTORY)
    try:
        for part in parts:
            if not part or part.startswith(".") or "\\" in part:
                raise ValueError("Invalid workspace path")
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        info = os.fstat(fd)
        if operation == "upload_output":
            return upload_output(fd, info)
        limit = 4 * 1024 * 1024
        if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
            raise ValueError("Expected a regular file up to 4 MiB")
        with os.fdopen(fd, "rb", closefd=False) as file:
            data = file.read(limit + 1)
        if len(data) != info.st_size:
            raise ValueError("File changed during read")
        print(json.dumps(dict(size_bytes=len(data), bytes_base64=base64.b64encode(data).decode())))
    finally:
        os.close(fd)


if operation == "import_file":
    import_file()
else:
    read_bytes()
