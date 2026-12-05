"""Shared Windows file guards and durable evidence I/O for offline historical maintenance."""

import contextlib
import ctypes
from ctypes import wintypes
from datetime import datetime, timedelta, timezone
import hashlib
import json
import msvcrt
import os
from pathlib import Path
import subprocess
import tempfile

REPARSE = 0x400
COMPRESSED = 0x800
PAUSE_SECONDS = 300
TASK_NAMES = ("AI Daily Report", "AI Daily Report Health")


class ToolError(Exception):
    def __init__(self, code, message, *, status="failed"):
        super().__init__(message)
        self.code = code
        self.status = status


class _HandleInformation(ctypes.Structure):
    _fields_ = [
        ("attributes", wintypes.DWORD), ("creation_time", wintypes.FILETIME),
        ("access_time", wintypes.FILETIME), ("write_time", wintypes.FILETIME),
        ("volume_serial", wintypes.DWORD), ("size_high", wintypes.DWORD),
        ("size_low", wintypes.DWORD), ("nlink", wintypes.DWORD),
        ("index_high", wintypes.DWORD), ("index_low", wintypes.DWORD),
    ]


class _CompressionInformation(ctypes.Structure):
    _fields_ = [
        ("allocated_bytes", ctypes.c_longlong), ("format", wintypes.WORD),
        ("unit_shift", wintypes.BYTE), ("chunk_shift", wintypes.BYTE),
        ("cluster_shift", wintypes.BYTE), ("reserved", wintypes.BYTE * 3),
    ]


class StreamInfo(ctypes.Structure):
    _fields_ = [("size", ctypes.c_longlong), ("name", wintypes.WCHAR * 296)]


kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
kernel32.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID,
                                wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
kernel32.CreateFileW.restype = wintypes.HANDLE
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
kernel32.CloseHandle.restype = wintypes.BOOL
kernel32.CreateMutexW.argtypes = [wintypes.LPVOID, wintypes.BOOL, wintypes.LPCWSTR]
kernel32.CreateMutexW.restype = wintypes.HANDLE
kernel32.GetFileInformationByHandle.argtypes = [wintypes.HANDLE, ctypes.POINTER(_HandleInformation)]
kernel32.GetFileInformationByHandle.restype = wintypes.BOOL
kernel32.GetFileInformationByHandleEx.argtypes = [wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD]
kernel32.GetFileInformationByHandleEx.restype = wintypes.BOOL
kernel32.GetFinalPathNameByHandleW.argtypes = [wintypes.HANDLE, wintypes.LPWSTR, wintypes.DWORD, wintypes.DWORD]
kernel32.GetFinalPathNameByHandleW.restype = wintypes.DWORD
kernel32.DeviceIoControl.argtypes = [
    wintypes.HANDLE, wintypes.DWORD, wintypes.LPVOID, wintypes.DWORD,
    wintypes.LPVOID, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD), wintypes.LPVOID,
]
kernel32.DeviceIoControl.restype = wintypes.BOOL
kernel32.SetFileTime.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.FILETIME),
                               ctypes.POINTER(wintypes.FILETIME), ctypes.POINTER(wintypes.FILETIME)]
kernel32.SetFileTime.restype = wintypes.BOOL
kernel32.GetDiskFreeSpaceW.argtypes = [wintypes.LPCWSTR] + [ctypes.POINTER(wintypes.DWORD)] * 4
kernel32.GetDiskFreeSpaceW.restype = wintypes.BOOL
kernel32.SetFileAttributesW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD]
kernel32.SetFileAttributesW.restype = wintypes.BOOL
kernel32.SetFileInformationByHandle.argtypes = [
    wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD,
]
kernel32.SetFileInformationByHandle.restype = wintypes.BOOL
kernel32.FindFirstStreamW.argtypes = [wintypes.LPCWSTR, ctypes.c_int, ctypes.POINTER(StreamInfo), wintypes.DWORD]
kernel32.FindFirstStreamW.restype = wintypes.HANDLE
kernel32.FindNextStreamW.argtypes = [wintypes.HANDLE, ctypes.POINTER(StreamInfo)]
kernel32.FindNextStreamW.restype = wintypes.BOOL
kernel32.FindClose.argtypes = [wintypes.HANDLE]
kernel32.FindClose.restype = wintypes.BOOL


def absolute_path(value):
    path = Path(value)
    if (not path.is_absolute() or len(path.drive) != 2 or path.drive[1] != ":"
            or ".." in path.parts or any(":" in part for part in path.parts[1:])):
        raise ToolError("SCOPE_REJECTED", "An explicit absolute local-volume path is required")
    if any(part.endswith((".", " ")) for part in path.parts[1:]):
        raise ToolError("SCOPE_REJECTED", "Windows path aliases are not allowed")
    return path


def no_reparse(path, *, missing_ok=False):
    for ancestor in (*reversed(path.parents), path):
        try:
            info = os.lstat(ancestor)
        except FileNotFoundError:
            if missing_ok:
                continue
            raise ToolError("SCOPE_REJECTED", f"Missing scope component: {ancestor}") from None
        if info.st_file_attributes & REPARSE:
            raise ToolError("SCOPE_REJECTED", f"Reparse scope component: {ancestor}")


def relative_parts(value, allowed_roots):
    if not isinstance(value, str) or not value or "\\" in value or ":" in value:
        raise ValueError("Invalid relative path")
    parts = value.split("/")
    if any(part in ("", ".", "..") or os.path.isreserved(part) for part in parts):
        raise ValueError("Unsafe relative path component")
    if not any(value.startswith(root + "/") for root in allowed_roots):
        raise ValueError("Path is outside the allowed directories")
    return parts


def _create_handle(path, access, share, disposition, flags):
    handle = kernel32.CreateFileW(str(path), access, share, None, disposition, flags, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    return handle


@contextlib.contextmanager
def file_handle(path, *, access, share, disposition=3, flags=0x00200000):
    handle = _create_handle(path, access, share, disposition, flags)
    try:
        yield handle
    finally:
        kernel32.CloseHandle(handle)


@contextlib.contextmanager
def open_source(path, *, writable=False, share_delete=False):
    # Deny writers. Deduplication needs delete sharing while replacing a guarded link.
    access = 0xC0000000 if writable else 0x80000000
    handle = _create_handle(path, access, 5 if share_delete else 1, 3, 0x00200000)
    try:
        fd = msvcrt.open_osfhandle(handle, (os.O_RDWR if writable else os.O_RDONLY) | os.O_BINARY)
    except BaseException:
        kernel32.CloseHandle(handle)
        raise
    try:
        # The descriptor owns the HANDLE, including when fdopen fails.
        with os.fdopen(fd, "r+b" if writable else "rb", buffering=0, closefd=False) as stream:
            stream.name = str(path)
            yield stream
    finally:
        os.close(fd)


def handle_information(handle):
    info = _HandleInformation()
    if not kernel32.GetFileInformationByHandle(handle, ctypes.byref(info)):
        raise ctypes.WinError(ctypes.get_last_error())
    return info


def file_metadata(stream, *, include_creation=False):
    handle = msvcrt.get_osfhandle(stream.fileno())
    info = handle_information(handle)
    compression = _CompressionInformation()
    if not kernel32.GetFileInformationByHandleEx(handle, 8, ctypes.byref(compression), ctypes.sizeof(compression)):
        raise ctypes.WinError(ctypes.get_last_error())
    # Use this same Win32 source in later locked-handle checks; os.stat.st_dev is a different format.
    value = {
        "file_id": {"volume_serial": info.volume_serial,
                    "file_index": (info.index_high << 32) | info.index_low},
        "nlink": info.nlink,
        "logical_bytes": (info.size_high << 32) | info.size_low,
        "mtime_ns": (((info.write_time.dwHighDateTime << 32) | info.write_time.dwLowDateTime)
                     - 116_444_736_000_000_000) * 100,
        "attributes": info.attributes,
        "was_compressed": bool(info.attributes & COMPRESSED),
        "allocated_before_bytes": compression.allocated_bytes,
    }
    if include_creation:
        value["creation_ticks"] = (info.creation_time.dwHighDateTime << 32) | info.creation_time.dwLowDateTime
    return value


def _final_handle_path(handle):
    length = kernel32.GetFinalPathNameByHandleW(handle, None, 0, 0)
    if not length:
        raise ctypes.WinError(ctypes.get_last_error())
    buffer = ctypes.create_unicode_buffer(length + 1)
    actual = kernel32.GetFinalPathNameByHandleW(handle, buffer, len(buffer), 0)
    if not actual or actual >= len(buffer):
        raise ctypes.WinError(ctypes.get_last_error())
    result = buffer.value
    if result.startswith("\\\\?\\UNC\\"):
        result = "\\\\" + result[8:]
    elif result.startswith("\\\\?\\"):
        result = result[4:]
    return Path(result)


def handle_matches_path(handle, path):
    return os.path.normcase(_final_handle_path(handle)) == os.path.normcase(path)


def matches_path(stream, path):
    return handle_matches_path(msvcrt.get_osfhandle(stream.fileno()), path)


@contextlib.contextmanager
def lock_directory(path, *, share_write=False):
    # LIST_DIRECTORY pins against rename. Deduplication also creates child links.
    with file_handle(path, access=0x81, share=3 if share_write else 1, flags=0x02200000) as handle:
        info = handle_information(handle)
        if (not info.attributes & 0x10 or info.attributes & REPARSE
                or not ((info.index_high << 32) | info.index_low)
                or not handle_matches_path(handle, path)):
            raise ToolError("SCOPE_REJECTED", "Directory identity/path cannot be locked")
        yield handle


def stream_names(path):
    info = StreamInfo()
    handle = kernel32.FindFirstStreamW(str(path), 0, ctypes.byref(info), 0)
    if handle == ctypes.c_void_p(-1).value:
        if ctypes.get_last_error() == 38:
            return []
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        names = [info.name]
        while kernel32.FindNextStreamW(handle, ctypes.byref(info)):
            names.append(info.name)
        if ctypes.get_last_error() != 38:
            raise ctypes.WinError(ctypes.get_last_error())
        return names
    finally:
        kernel32.FindClose(handle)


_TASK_QUERY = r"""
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$names = @('AI Daily Report', 'AI Daily Report Health')
$rows = @(foreach ($name in $names) {
    $task = Get-ScheduledTask -TaskName $name -TaskPath '\' -ErrorAction Stop
    $info = Get-ScheduledTaskInfo -InputObject $task -ErrorAction Stop
    if ($info.NextRunTime.Year -lt 2000) { throw 'No verifiable next trigger' }
    [pscustomobject]@{
        task_name = $task.TaskName
        state = [int]$task.State
        next_run_time_utc = $info.NextRunTime.ToUniversalTime().ToString('o')
    }
})
ConvertTo-Json -InputObject $rows -Compress
"""


def utc_time(value):
    if not isinstance(value, str):
        raise ValueError("UTC time must be a string")
    result = datetime.fromisoformat(value)
    if result.tzinfo is None or result.utcoffset() is None:
        raise ValueError("A time-zone offset is required")
    return result.astimezone(timezone.utc)


def read_task_window(now_utc: datetime) -> tuple[bool, datetime]:
    """Read exactly the two existing tasks; never start, register or edit a task."""
    try:
        if now_utc.tzinfo is None or now_utc.utcoffset() != timedelta(0):
            raise ValueError("now_utc must be aware UTC")
        powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
            result = subprocess.run(
                [str(powershell), "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", _TASK_QUERY],
                stdout=stdout, stderr=stderr, check=False, timeout=30,
            )
            if result.returncode != 0:
                raise ValueError("Scheduled-task query failed")
            stdout.seek(0)
            stderr.seek(0)
            if stderr.read().strip():
                raise ValueError("Scheduled-task query produced errors")
            rows = json.loads(stdout.read().decode("utf-8-sig"))
        if not isinstance(rows, list) or len(rows) != len(TASK_NAMES):
            raise ValueError("All current task records are required")
        names = []
        triggers = []
        running = False
        for row in rows:
            if not isinstance(row, dict) or set(row) != {"task_name", "state", "next_run_time_utc"}:
                raise ValueError("Malformed scheduled-task record")
            names.append(row["task_name"])
            if type(row["state"]) is not int or row["state"] not in (2, 3, 4):
                raise ValueError("Unverifiable task state")
            running = running or row["state"] in (2, 4)
            triggers.append(utc_time(row["next_run_time_utc"]))
        if set(names) != set(TASK_NAMES):
            raise ValueError("Missing or duplicate scheduled task")
        return running, min(triggers)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        raise ToolError("TASK_QUERY_FAILED", "Scheduled-task context cannot be verified", status="paused") from exc


def check_task_window(*, read_window=None, record=None):
    if read_window is None:
        read_window = read_task_window
    now = datetime.now(timezone.utc)
    try:
        running, upcoming = read_window(now)
        if type(running) is not bool or not isinstance(upcoming, datetime) or upcoming.utcoffset() != timedelta(0):
            raise ValueError("Task window is not UTC")
    except Exception as exc:
        if record:
            record({"checked_at_utc": now.isoformat(), "error_code": "TASK_QUERY_FAILED"})
        raise ToolError("TASK_QUERY_FAILED", "Scheduled-task context cannot be verified", status="paused") from exc
    if record:
        record({"checked_at_utc": now.isoformat(), "task_names": list(TASK_NAMES),
                "running_or_queued": running, "next_trigger_utc": upcoming.isoformat()})
    if running:
        raise ToolError("TASK_RUNNING", "A formal task is running or queued", status="paused")
    check_cutoff(upcoming)
    return upcoming


def check_cutoff(upcoming):
    if datetime.now(timezone.utc) >= upcoming - timedelta(seconds=PAUSE_SECONDS):
        raise ToolError("TASK_IMMINENT", "A formal trigger is within 300 seconds", status="paused")


def digest(stream):
    stream.seek(0)
    return hashlib.file_digest(stream, "sha256").hexdigest()


def unique_object(pairs):
    result = {}
    for name, value in pairs:
        if name in result:
            raise ToolError("MANIFEST_CHANGED", "Duplicate JSON object field")
        result[name] = value
    return result


def json_bytes(value):
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def _write_synced(stream, data):
    stream.write(data)
    stream.flush()
    os.fsync(stream.fileno())


def write_new(path, data):
    with path.open("xb") as stream:
        _write_synced(stream, data)


def append_json(stream, record):
    _write_synced(stream, (json.dumps(record, ensure_ascii=False) + "\n").encode("utf-8"))
