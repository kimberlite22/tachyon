"""Transfer Tachyon's compiled Win32 resources to the CEF sandbox launcher."""
from ctypes import WinDLL, WinError, c_int, c_void_p, c_wchar_p, c_ushort, c_uint
from pathlib import Path
import sys


kernel = WinDLL("kernel32", use_last_error=True)


def checked(name, result, *args):
    function = getattr(kernel, name)
    function.restype = result
    function.argtypes = args

    def call(*values):
        value = function(*values)
        if not value:
            raise WinError()
        return value

    return call


load = checked("LoadLibraryExW", c_void_p, c_wchar_p, c_void_p, c_uint)
find = checked("FindResourceW", c_void_p, c_void_p, c_void_p, c_void_p)
size = checked("SizeofResource", c_uint, c_void_p, c_void_p)
data = checked("LoadResource", c_void_p, c_void_p, c_void_p)
lock = checked("LockResource", c_void_p, c_void_p)
begin = checked("BeginUpdateResourceW", c_void_p, c_wchar_p, c_int)
update = checked("UpdateResourceW", c_int, c_void_p, c_void_p, c_void_p, c_ushort, c_void_p, c_uint)
end = checked("EndUpdateResourceW", c_int, c_void_p, c_int)

directory = Path(sys.argv[1]).resolve()
source = load(str(directory / "tachyon.dll"), None, 2)  # LOAD_LIBRARY_AS_DATAFILE
target = begin(str(directory / "tachyon.exe"), 0)


def copy(kind, name=1):
    resource = find(source, name, kind)
    address = lock(data(source, resource))
    update(target, kind, name, 0x409, address, size(source, resource))
    return address


try:
    # Each packed GRPICONDIRENTRY ends with the resource ID of one icon size.
    group = copy(14)
    for index in range(c_ushort.from_address(group + 4).value):
        copy(3, c_ushort.from_address(group + 6 + index * 14 + 12).value)
    copy(16)  # version information
    copy(24)  # DPI and UTF-8 manifest
except Exception:
    end(target, 1)
    raise
end(target, 0)
