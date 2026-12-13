#!/usr/bin/env python3
"""Write the schema of a built library to a JSON file.

    export_schema.py /path/to/libferogram_ffi.so schema.json

The file lists every Telegram function, constructor and type the library knows, which is all a
binding generator needs. Output is pretty-printed with a stable key order, so a new Telegram
layer shows up as a readable diff.
"""
import ctypes
import json
import sys


class Buf(ctypes.Structure):
    _fields_ = [("data", ctypes.POINTER(ctypes.c_uint8)), ("len", ctypes.c_size_t), ("cap", ctypes.c_size_t)]


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    lib = ctypes.CDLL(sys.argv[1])
    lib.fg_client_new.argtypes = [ctypes.c_char_p, ctypes.POINTER(ctypes.c_void_p)]
    lib.fg_call.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.POINTER(Buf)]
    lib.fg_client_free.argtypes = [ctypes.c_void_p]
    lib.fg_buf_free.argtypes = [ctypes.POINTER(Buf)]
    handle = ctypes.c_void_p()
    if lib.fg_client_new(b'{"api_id":1,"api_hash":"x"}', ctypes.byref(handle)) < 0:
        sys.exit("fg_client_new failed")
    out = Buf()
    if lib.fg_call(handle, b"tl_schema", b"{}", ctypes.byref(out)) < 0:
        sys.exit("tl_schema failed; is this a ferogram-ffi library?")
    schema = json.loads(ctypes.string_at(out.data, out.len))
    lib.fg_buf_free(ctypes.byref(out))
    lib.fg_client_free(handle)
    with open(sys.argv[2], "w", encoding="utf-8") as f:
        f.write(json.dumps(schema, indent=1, ensure_ascii=False) + "\n")
    print(f"{sys.argv[2]}: layer {schema['layer']}, {len(schema['functions'])} functions, "
          f"{len(schema['constructors'])} constructors, {len(schema['types'])} types")


if __name__ == "__main__":
    main()
