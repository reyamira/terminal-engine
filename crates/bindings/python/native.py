"""Terminal Engine Python SDK. Generated from the native library's SDK schema."""

from __future__ import annotations

import ctypes as _ct
from dataclasses import dataclass as _dataclass, fields as _fields
from enum import Enum as _Enum
import hashlib as _hashlib
import itertools as _itertools
import json as _json
import operator as _operator
from pathlib import Path as _Path
import struct as _struct
import sys as _sys
import threading as _threading
import traceback as _traceback
from typing import Protocol as _Protocol
import weakref as _weakref


class InternalError(Exception):
    """The native SDK rejected a call or returned invalid data."""


class EventListener(_Protocol):
    """Runs on the native owner thread. Do not block or call the session here.

    Events own their data and can be retained. Raw output can contain secrets.
    Listener exceptions are reported to standard error, not propagated to Rust.
    """

    def on_event(self, sequence: int, event: Event) -> None:
        raise NotImplementedError


class _Buffer(_ct.Structure):
    _fields_ = [("data", _ct.c_void_p), ("len", _ct.c_size_t)]


_Callback = _ct.CFUNCTYPE(None, _ct.c_uint64, _ct.c_uint64, _ct.c_void_p, _ct.c_size_t)
_no_callback = _Callback()


def _load_library():
    extension = {"linux": "so", "darwin": "dylib"}.get(_sys.platform)
    if not extension or _ct.sizeof(_ct.c_void_p) != 8:
        raise ImportError("Terminal Engine requires 64-bit Linux or macOS")
    path = _Path(__file__).resolve().with_name(f"libterminal_engine_bindings.{extension}")
    lib = _ct.CDLL(str(path))
    lib.te_interop_abi_version.argtypes = []
    lib.te_interop_abi_version.restype = _ct.c_uint32
    version = lib.te_interop_abi_version()
    if version >> 16 != 1 or version < 0x00010002:
        raise ImportError(f"Terminal Engine SDK requires ABI 1.2 or newer in family 1: {version:#x}")
    lib.te_interop_buffer_free.argtypes = [_Buffer]
    lib.te_interop_buffer_free.restype = None
    lib.te_sdk_schema.argtypes = [_ct.POINTER(_Buffer)]
    lib.te_sdk_schema.restype = _ct.c_uint32
    lib.te_sdk_release.argtypes = [_ct.c_uint64]
    lib.te_sdk_release.restype = _ct.c_uint32
    lib.te_sdk_call.argtypes = [
        _ct.c_char_p, _ct.c_void_p, _ct.c_size_t, _ct.c_uint64, _Callback, _ct.POINTER(_Buffer),
    ]
    lib.te_sdk_call.restype = _ct.c_uint32
    return lib


_lib = _load_library()


def _load_schema(expected, features, type_names, method_names):
    out = _Buffer()
    try:
        status = _lib.te_sdk_schema(_ct.byref(out))
        raw = _ct.string_at(out.data, out.len)
        if status:
            raise ImportError(f"Terminal Engine SDK schema error {status}: {raw.decode()}")
        schema = _json.loads(raw)
    finally:
        _lib.te_interop_buffer_free(out)
    # New ABI minors may add unrelated types or methods and reorder declarations.
    # Compare only the signatures and positional layouts this client uses.
    available = {
        (m["owner"] + "." if m["owner"] else "") + m["name"]: m for m in schema["methods"]
    }
    try:
        required = {
            "features": features,
            "types": {name: schema["types"][name] for name in type_names},
            "methods": [available[name] for name in method_names],
        }
    except KeyError as error:
        raise ImportError(f"Missing Terminal Engine SDK declaration: {error}") from error
    canonical = _json.dumps(required, sort_keys=True, separators=(",", ":")).encode()
    if (not set(features).issubset(schema["features"])
            or _hashlib.sha256(canonical).hexdigest() != expected):
        raise ImportError("Terminal Engine SDK schema does not match the generated Python API")
    methods = {}
    for key, method in zip(method_names, required["methods"], strict=True):
        owner = method["owner"]
        args = [] if method["static"] else [owner]
        args.extend(arg["type"] for arg in method["args"])
        methods[key.encode("ascii")] = (args, method["return"], method["error"])
    return required["types"], methods


class _Object:
    def __init__(self):
        raise ValueError("This class has no default constructor")

    @classmethod
    def _from_handle(cls, handle):
        if not handle:
            raise InternalError("Null SDK object handle")
        obj = object.__new__(cls)
        obj._handle = handle
        _weakref.finalize(obj, _lib.te_sdk_release, handle)
        return obj


class _Variant:
    def __init__(self):
        raise TypeError(f"{type(self).__name__} requires a variant")


class _TypedError(Exception):
    def __post_init__(self):
        fields = _fields(self)
        if fields:
            super().__init__(", ".join(f"{f.name}={getattr(self, f.name)!r}" for f in fields))


def _variant(owner, name, cls):
    cls.__name__ = name
    cls.__qualname__ = f"{owner.__name__}.{name}"
    cls._tag = len(owner._variants)
    owner._variants.append(cls)
    return cls


_scalars = {
    name: _struct.Struct("<" + fmt) for name, fmt in {
        "u8": "B", "u16": "H", "u32": "I", "u64": "Q",
        "i8": "b", "i16": "h", "i32": "i", "i64": "q", "f32": "f", "f64": "d",
    }.items()
}
_u32 = _scalars["u32"]
_u64 = _scalars["u64"]


class _Writer:
    def __init__(self):
        self.data = bytearray()
        # A mutable argument may drop a nested object while ctypes releases the GIL.
        self.owners = []

    def blob(self, value):
        if type(value) is bytes:
            size = len(value)
        else:
            # Use the buffer's byte count, never an overridden len() or element count.
            value = memoryview(value)
            size = value.nbytes
            if not value.c_contiguous:
                value = value.tobytes()
            elif size and (value.ndim != 1 or value.format != "B"):
                value = value.cast("B")
        self.data.extend(_u32.pack(size))
        self.data.extend(value)

    def write(self, name, value):
        if name in _scalars:
            if name[0] != "f":
                value = _operator.index(value)
            try:
                self.data.extend(_scalars[name].pack(value))
            except _struct.error as error:
                raise ValueError(f"Invalid {name}: {error}") from error
        elif name == "bool":
            self.data.append(bool(value))
        elif name == "String":
            self.blob(str.encode(value))
        elif name == "Vec<u8>":
            self.blob(value)
        elif name.startswith("Option<"):
            self.data.append(value is not None)
            if value is not None:
                self.write(name[7:-1], value)
        elif name.startswith("Vec<"):
            self.data.extend(_u32.pack(len(value)))
            item_type = name[4:-1]
            for item in value:
                self.write(item_type, item)
        elif name == "HashMap<String,String>":
            self.data.extend(_u32.pack(len(value)))
            for key, item in value.items():
                self.blob(str.encode(key))
                self.blob(str.encode(item))
        else:
            cls = globals()[name]
            if not isinstance(value, cls):
                raise TypeError(f"Expected {name}, got {type(value).__name__}")
            spec = _types[name]
            if spec["kind"] == "object":
                self.owners.append(value)
                self.data.extend(_u64.pack(value._handle))
                return
            if isinstance(value, _Enum):
                self.data.extend(_u32.pack(value.value))
                return
            if "variants" in spec:
                self.data.extend(_u32.pack(value._tag))
                spec = spec["variants"][value._tag]
            for field in spec["fields"]:
                self.write(field["type"], getattr(value, field["name"]))


class _Reader:
    def __init__(self, data):
        self.data = data
        self.pos = 0

    def scalar(self, fmt):
        value, = fmt.unpack_from(self.data, self.pos)
        self.pos += fmt.size
        return value

    def tag(self):
        value = self.scalar(_scalars["u8"])
        if value > 1:
            raise InternalError(f"Invalid SDK boolean tag: {value}")
        return bool(value)

    def blob(self):
        size = self.scalar(_u32)
        start = self.pos
        self.pos += size
        if self.pos > len(self.data):
            raise InternalError("Truncated SDK buffer")
        return self.data[start:self.pos]

    def read(self, name):
        if name == "()":
            return None
        if name in _scalars:
            return self.scalar(_scalars[name])
        if name == "bool":
            return self.tag()
        if name == "String":
            return str(self.blob(), "utf-8")
        if name == "Vec<u8>":
            return bytes(self.blob())
        if name.startswith("Option<"):
            return self.read(name[7:-1]) if self.tag() else None
        if name.startswith("Vec<"):
            item_type = name[4:-1]
            return [self.read(item_type) for _ in range(self.scalar(_u32))]
        if name == "HashMap<String,String>":
            return {self.read("String"): self.read("String") for _ in range(self.scalar(_u32))}
        cls = globals()[name]
        spec = _types[name]
        if spec["kind"] == "object":
            return cls._from_handle(self.scalar(_u64))
        if "variants" in spec:
            tag = self.scalar(_u32)
            if tag >= len(spec["variants"]):
                raise InternalError(f"Invalid {name} tag: {tag}")
            if issubclass(cls, _Enum):
                return cls(tag)
            cls = cls._variants[tag]
            spec = spec["variants"][tag]
        return cls(**{field["name"]: self.read(field["type"]) for field in spec["fields"]})

    def decode(self, name):
        try:
            result = self.read(name)
        except _struct.error as error:
            raise InternalError("Truncated SDK value") from error
        if self.pos != len(self.data):
            raise InternalError("Unexpected bytes after SDK value")
        return result


def _decode(name, address, size):
    # Decode in place. All returned strings and bytes own their storage.
    with memoryview((_ct.c_ubyte * size).from_address(address or 0)) as data:
        return _Reader(data).decode(name)


_listeners = {}
_listener_ids = _itertools.count(1)
_listener_lock = _threading.Lock()


@_Callback
def _on_event(context, sequence, address, size):
    try:
        with _listener_lock:
            # The final null event transfers the last reference back to Python.
            listener = _listeners[context] if address else _listeners.pop(context)
        if address:
            listener.on_event(sequence, _decode("Event", address, size))
    except BaseException:
        # ctypes callbacks cannot propagate exceptions back to a native thread.
        _traceback.print_exc()


def _call(method, *values):
    args, result, error = _methods[method]
    writer = _Writer()
    listener = None
    for name, value in zip(args, values, strict=True):
        if name == "Option<EventListener>":
            listener = value
        else:
            writer.write(name, value)
    data = writer.data
    ptr = _ct.byref(_ct.c_ubyte.from_buffer(data)) if data else None
    out = _Buffer()
    context, callback = 0, _no_callback
    if listener is not None:
        if not callable(getattr(listener, "on_event", None)):
            raise TypeError("Expected an EventListener")
        callback = _on_event
        with _listener_lock:
            context = next(_listener_ids)
            _listeners[context] = listener
    # The SDK owns the callback context from entry, including on failed calls.
    try:
        status = _lib.te_sdk_call(method, ptr, len(data), context, callback, _ct.byref(out))
        if status == 0:
            return _decode(result, out.data, out.len)
        if status == 1 and error:
            raise _decode(error, out.data, out.len)
        message = _ct.string_at(out.data, out.len).decode("utf-8", "replace")
        raise InternalError(f"{method.decode()} failed ({status}): {message}")
    finally:
        _lib.te_interop_buffer_free(out)
