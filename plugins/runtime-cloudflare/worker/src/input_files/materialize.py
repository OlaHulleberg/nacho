import base64
import json
import os
import secrets
import sys
import urllib.request


def materialize(url, path, size):
    directory, name = os.path.split(path)
    try:
        os.mkdir(directory, mode=0o700)
    except FileExistsError:
        pass
    root = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(root)
        if info.st_uid != os.geteuid() or info.st_mode & 0o077:
            raise PermissionError("Unsafe attachment directory")
        temp = "." + secrets.token_hex(16)
        fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=root)
        try:
            with os.fdopen(fd, "wb") as output, urllib.request.urlopen(url, timeout=300) as source:
                length = source.headers.get("Content-Length")
                if source.status != 200 or (length is not None and int(length) != size):
                    raise ValueError("Unexpected attachment response")
                remaining = size
                while remaining:
                    block = source.read(min(remaining, 128 * 1024))
                    if not block:
                        raise EOFError("Truncated attachment")
                    output.write(block)
                    remaining -= len(block)
                if length is None and source.read(1):
                    raise ValueError("Oversized attachment")
            os.replace(temp, name, src_dir_fd=root, dst_dir_fd=root)
        except BaseException:
            os.unlink(temp, dir_fd=root)
            raise
    finally:
        os.close(root)
    print(path)


try:
    materialize(*json.loads(base64.b64decode(sys.argv[1])))
except Exception:
    sys.exit("Failed to materialize sandbox attachment")
