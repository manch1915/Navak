"""Windows Credential Manager copies for the offline profile migration. Values stay in native memory."""
import contextlib
import ctypes as c
from ctypes import wintypes as w

GENERIC = 1
NOT_FOUND = 1168


class Credential(c.Structure):
    _fields_ = [
        ("Flags", w.DWORD), ("Type", w.DWORD), ("TargetName", w.LPWSTR),
        ("Comment", w.LPWSTR), ("LastWritten", w.FILETIME),
        ("CredentialBlobSize", w.DWORD), ("CredentialBlob", c.c_void_p),
        ("Persist", w.DWORD), ("AttributeCount", w.DWORD),
        ("Attributes", c.c_void_p), ("TargetAlias", w.LPWSTR), ("UserName", w.LPWSTR),
    ]


PCred = c.POINTER(Credential)
api = c.WinDLL("advapi32", use_last_error=True)
for name, args, result in [
    ("CredEnumerateW", [w.LPCWSTR, w.DWORD, c.POINTER(w.DWORD), c.POINTER(c.POINTER(PCred))], w.BOOL),
    ("CredReadW", [w.LPCWSTR, w.DWORD, w.DWORD, c.POINTER(PCred)], w.BOOL),
    ("CredWriteW", [PCred, w.DWORD], w.BOOL),
    ("CredFree", [c.c_void_p], None),
]:
    func = getattr(api, name)
    func.argtypes, func.restype = args, result
memcmp = c.CDLL("msvcrt").memcmp
memcmp.argtypes, memcmp.restype = [c.c_void_p, c.c_void_p, c.c_size_t], c.c_int


def wipe(item):
    if item.CredentialBlob and item.CredentialBlobSize:
        c.memset(item.CredentialBlob, 0, item.CredentialBlobSize)


def names(prefix):
    count, entries = w.DWORD(), c.POINTER(PCred)()
    if not api.CredEnumerateW(prefix + "*", 0, c.byref(count), c.byref(entries)):
        err = c.get_last_error()
        if err == NOT_FOUND:
            return []
        raise c.WinError(err)
    try:
        return sorted(entries[i].contents.TargetName for i in range(count.value)
                      if entries[i].contents.Type == GENERIC
                      and entries[i].contents.TargetName.casefold().startswith(prefix.casefold()))
    finally:
        for i in range(count.value):
            wipe(entries[i].contents)
        api.CredFree(entries)


@contextlib.contextmanager
def read(name):
    entry = PCred()
    if not api.CredReadW(name, GENERIC, 0, c.byref(entry)):
        err = c.get_last_error()
        if err != NOT_FOUND:
            raise c.WinError(err)
        yield None
        return
    try:
        yield entry.contents
    finally:
        wipe(entry.contents)
        api.CredFree(entry)


def same(left, right):
    return (right is not None and left.CredentialBlobSize == right.CredentialBlobSize
            and (not left.CredentialBlobSize or not memcmp(left.CredentialBlob,
                right.CredentialBlob, left.CredentialBlobSize)))


def transfer(old_prefix, new_prefix, apply):
    entries = names(old_prefix)
    expected = {(new_prefix + name[len(old_prefix):]).casefold() for name in entries}
    if any(name.casefold() not in expected for name in names(new_prefix)):
        raise ValueError("The destination contains a credential absent from the source profile.")
    for name in entries:
        target = new_prefix + name[len(old_prefix):]
        with read(name) as source, read(target) as current:
            if source is None:
                raise ValueError("The source credential set changed. Stop both applications.")
            if current is not None:
                if not same(source, current):
                    raise ValueError("A destination credential has a different value. No overwrite allowed.")
                continue
            if apply:
                # Only the target name changes. Preserve persistence, opaque binary data and metadata.
                record = Credential.from_buffer_copy(source)
                record.TargetName = target
                if not api.CredWriteW(c.byref(record), 0):
                    raise c.WinError(c.get_last_error())
                with read(target) as written:
                    if not same(source, written):
                        raise ValueError("Credential verification failed.")
    return len(entries)

def process_images():
    """Read image names without opening any process or querying WMI."""
    class Entry(c.Structure):
        _fields_ = [
            ("size", w.DWORD), ("usage", w.DWORD), ("pid", w.DWORD),
            ("heap", c.c_size_t), ("module", w.DWORD), ("threads", w.DWORD),
            ("parent", w.DWORD), ("priority", w.LONG), ("flags", w.DWORD),
            ("image", w.WCHAR * 260),
        ]

    kernel = c.WinDLL("kernel32", use_last_error=True)
    for name, args, result in [
        ("CreateToolhelp32Snapshot", [w.DWORD, w.DWORD], w.HANDLE),
        ("Process32FirstW", [w.HANDLE, c.POINTER(Entry)], w.BOOL),
        ("Process32NextW", [w.HANDLE, c.POINTER(Entry)], w.BOOL),
        ("CloseHandle", [w.HANDLE], w.BOOL),
    ]:
        func = getattr(kernel, name)
        func.argtypes, func.restype = args, result
    handle = kernel.CreateToolhelp32Snapshot(2, 0)
    if handle == c.c_void_p(-1).value:
        raise c.WinError(c.get_last_error())
    try:
        entry = Entry(size=c.sizeof(Entry))
        if not kernel.Process32FirstW(handle, c.byref(entry)):
            raise c.WinError(c.get_last_error())
        result = [entry.image]
        while kernel.Process32NextW(handle, c.byref(entry)):
            result.append(entry.image)
        error = c.get_last_error()
        if error != 18:  # ERROR_NO_MORE_FILES
            raise c.WinError(error)
        return result
    finally:
        kernel.CloseHandle(handle)
