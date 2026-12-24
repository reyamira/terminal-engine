"""Replace the content of single members in an SDK package, and compare everything else byte for byte.

A package is a gzip-compressed tar stream or a ZIP file. A replacement also changes the length, the checksum and, in
a ZIP file, the offsets that describe it. frame() returns all bytes except these and the replaced content, so equal
frames prove that two packages agree in every other content, all metadata, the order and the unused space.
"""

import gzip
import io
import struct
import tarfile
import zipfile
import zlib

BLOCK = 512  # A tar header, and the unit of tar content.
LOCAL, CENTRAL, END = 30, 46, 22  # Fixed lengths of the ZIP headers.


def load(path):
    """Return a ZIP file, or the tar stream of a gzip file without a time or other optional header fields."""
    data = path.read_bytes()
    if is_zip(data):
        return data
    if data[3:8] != bytes(5):
        raise ValueError(f"The gzip header of {path} has a time or optional fields")
    return gzip.decompress(data)


def store(path, data):
    path.write_bytes(data if is_zip(data) else gzip.compress(data, compresslevel=6, mtime=0))


def is_zip(data):
    return data.startswith(b"PK\3\4")


def names(data):
    """Return every member name in archive order."""
    if is_zip(data):
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            found = archive.namelist()
    else:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
            found = archive.getnames()
    if len(set(found)) != len(found):
        raise ValueError("The package has duplicate members")
    return found


def read(data, name):
    if is_zip(data):
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            return archive.read(name)
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
        return archive.extractfile(name).read()


def replace(data, contents):
    """Return the package with new CONTENTS, which maps member names to bytes."""
    return (_replace_zip if is_zip(data) else _replace_tar)(data, contents)


def frame(data, selected):
    """Return every piece of the package that a replacement of the SELECTED members must keep."""
    return (_frame_zip if is_zip(data) else _frame_tar)(data, selected)


def _require_found(found, selected):
    if sorted(found) != sorted(selected):
        raise ValueError(f"Expected exactly one regular member for each of: {', '.join(sorted(selected))}")


def _tar_members(data, selected):
    """Return the header, content and end offsets of the selected regular files. Their padding must be empty."""
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
        found = [item for item in archive if item.name in selected and item.isfile()]
    _require_found([item.name for item in found], selected)
    members = []
    for item in found:
        stop = item.offset_data + item.size
        end = stop + -item.size % BLOCK
        if any(data[stop:end]):
            raise ValueError(f"The padding of {item.name} is not empty")
        members.append((item.name, item.offset_data - BLOCK, item.offset_data, end))
    return members


def _replace_tar(data, contents):
    pieces, position = [], 0
    for name, start, content, end in _tar_members(data, contents):
        new, header = contents[name], bytearray(data[start:content])
        header[124:136] = b"%011o\0" % len(new)
        header[148:156] = b" " * 8
        header[148:156] = b"%06o\0 " % sum(header)
        pieces += [data[position:start], header, new, bytes(-len(new) % BLOCK)]
        position = end
    return b"".join([*pieces, data[position:]])


def _frame_tar(data, selected):
    view, pieces, position = memoryview(data), [], 0
    for _name, start, content, end in _tar_members(data, selected):
        pieces += [view[position:start + 124], view[start + 136:start + 148], view[start + 156:content]]
        position = end
    return [*pieces, view[position:]]


def _zip_members(data):
    """Return the name, the complete local entry and the central entry of every member, and the end record."""
    end = data[-END:]
    count, size, start = struct.unpack("<HII", end[10:20])
    if end[:4] != b"PK\5\6" or end[20:] != bytes(2) or start + size + END != len(data):
        raise ValueError("Unsupported ZIP end record")
    entries, position = [], start
    for _ in range(count):
        stop = position + CENTRAL + sum(struct.unpack("<HHH", data[position + 28:position + 34]))
        entries.append(data[position:stop])
        position = stop
    offsets = [struct.unpack("<I", entry[42:46])[0] for entry in entries]
    if position != start + size or offsets[:1] != [0] or offsets != sorted(set(offsets)):
        raise ValueError("Unsupported ZIP directory")
    view, members = memoryview(data), []
    for entry, offset, stop in zip(entries, offsets, [*offsets[1:], start]):
        length, = struct.unpack("<H", entry[28:30])
        members.append((entry[CENTRAL:CENTRAL + length].decode(), view[offset:stop], entry))
    return members, end


def _local_header(local, entry):
    """Return the length of a local header. It must agree with the central entry, and only its content can follow."""
    length = LOCAL + sum(struct.unpack("<HH", local[26:30]))
    packed, = struct.unpack("<I", entry[20:24])
    if local[6] & 8 or local[14:26] != entry[16:28] or len(local) != length + packed:
        raise ValueError("Unsupported ZIP member layout")
    return length


def _replace_zip(data, contents):
    members, end = _zip_members(data)
    _require_found([name for name, _local, _entry in members if name in contents], contents)
    pieces, directory, position = [], [], 0
    for name, local, entry in members:
        if name in contents:
            new, packed = contents[name], contents[name]
            if entry[10:12] == b"\x08\x00":
                deflate = zlib.compressobj(9, zlib.DEFLATED, -zlib.MAX_WBITS)
                packed = deflate.compress(new) + deflate.flush()
            sizes = struct.pack("<III", zlib.crc32(new), len(packed), len(new))
            local = b"".join([local[:14], sizes, local[26:_local_header(local, entry)], packed])
            entry = entry[:16] + sizes + entry[28:]
        pieces.append(local)
        directory.append(entry[:42] + struct.pack("<I", position) + entry[46:])
        position += len(local)
    size = sum(map(len, directory))
    return b"".join([*pieces, *directory, end[:12], struct.pack("<II", size, position), end[20:]])


def _frame_zip(data, selected):
    members, end = _zip_members(data)
    _require_found([name for name, _local, _entry in members if name in selected], selected)
    pieces = []
    for name, local, entry in members:
        if name in selected:
            pieces += [local[:14], local[26:_local_header(local, entry)], entry[:16], entry[28:42], entry[46:]]
        else:
            pieces += [local, entry[:42], entry[46:]]
    return [*pieces, end[:12]]
