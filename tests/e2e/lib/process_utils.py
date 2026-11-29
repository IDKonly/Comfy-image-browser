"""Subprocess lifecycle, Win32 Job Object management, and zero-zombie checks.

100% Python 3.12 standard library.
"""

from __future__ import annotations

import ctypes
import ctypes.wintypes as wintypes
import os
import subprocess
import time
from pathlib import Path
from typing import Any, Iterable, Sequence

IS_WINDOWS = os.name == "nt"

# Win32 constants
JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000
JOB_OBJECT_LIMIT_BREAKAWAY_OK = 0x00000800
JOB_OBJECT_BASIC_PROCESS_ID_LIST = 3
JOB_OBJECT_EXTENDED_LIMIT_INFORMATION = 9

PROCESS_TERMINATE = 0x0001
PROCESS_SET_QUOTA = 0x0100
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
SYNCHRONIZE = 0x00100000
WAIT_TIMEOUT = 0x00000102
STILL_ACTIVE = 259
ERROR_MORE_DATA = 234


if IS_WINDOWS:
    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

    class _IO_COUNTERS(ctypes.Structure):
        _fields_ = [
            ("ReadOperationCount", ctypes.c_uint64),
            ("WriteOperationCount", ctypes.c_uint64),
            ("OtherOperationCount", ctypes.c_uint64),
            ("ReadTransferCount", ctypes.c_uint64),
            ("WriteTransferCount", ctypes.c_uint64),
            ("OtherTransferCount", ctypes.c_uint64),
        ]

    class _JOBOBJECT_BASIC_LIMIT_INFORMATION(ctypes.Structure):
        _fields_ = [
            ("PerProcessUserTimeLimit", ctypes.c_int64),
            ("PerJobUserTimeLimit", ctypes.c_int64),
            ("LimitFlags", wintypes.DWORD),
            ("MinimumWorkingSetSize", ctypes.c_size_t),
            ("MaximumWorkingSetSize", ctypes.c_size_t),
            ("ActiveProcessLimit", wintypes.DWORD),
            ("Affinity", ctypes.c_size_t),
            ("PriorityClass", wintypes.DWORD),
            ("SchedulingClass", wintypes.DWORD),
        ]

    class _JOBOBJECT_EXTENDED_LIMIT_INFORMATION(ctypes.Structure):
        _fields_ = [
            ("BasicLimitInformation", _JOBOBJECT_BASIC_LIMIT_INFORMATION),
            ("IoInfo", _IO_COUNTERS),
            ("ProcessMemoryLimit", ctypes.c_size_t),
            ("JobMemoryLimit", ctypes.c_size_t),
            ("PeakProcessMemoryUsed", ctypes.c_size_t),
            ("PeakJobMemoryUsed", ctypes.c_size_t),
        ]

    _kernel32.CreateJobObjectW.argtypes = [wintypes.LPVOID, wintypes.LPCWSTR]
    _kernel32.CreateJobObjectW.restype = wintypes.HANDLE

    _kernel32.SetInformationJobObject.argtypes = [
        wintypes.HANDLE,
        ctypes.c_int,
        wintypes.LPVOID,
        wintypes.DWORD,
    ]
    _kernel32.SetInformationJobObject.restype = wintypes.BOOL

    _kernel32.QueryInformationJobObject.argtypes = [
        wintypes.HANDLE,
        ctypes.c_int,
        wintypes.LPVOID,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
    ]
    _kernel32.QueryInformationJobObject.restype = wintypes.BOOL

    _kernel32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
    _kernel32.AssignProcessToJobObject.restype = wintypes.BOOL

    _kernel32.TerminateJobObject.argtypes = [wintypes.HANDLE, wintypes.UINT]
    _kernel32.TerminateJobObject.restype = wintypes.BOOL

    _kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    _kernel32.OpenProcess.restype = wintypes.HANDLE

    _kernel32.GetExitCodeProcess.argtypes = [
        wintypes.HANDLE,
        ctypes.POINTER(wintypes.DWORD),
    ]
    _kernel32.GetExitCodeProcess.restype = wintypes.BOOL

    _kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    _kernel32.WaitForSingleObject.restype = wintypes.DWORD

    _kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    _kernel32.CloseHandle.restype = wintypes.BOOL


class ZombieProcessError(AssertionError):
    """Raised when tracked subprocesses remain alive after teardown."""


class Win32JobObject:
    """Wrapper around a Windows Job Object with KILL_ON_JOB_CLOSE enabled."""

    def __init__(self, *, kill_on_close: bool = True, name: str | None = None) -> None:
        if not IS_WINDOWS:
            raise RuntimeError("Win32JobObject is only supported on Windows")
        handle = _kernel32.CreateJobObjectW(None, name)
        if not handle:
            raise ctypes.WinError(ctypes.get_last_error())
        self.handle: int | None = int(handle)
        if kill_on_close:
            info = _JOBOBJECT_EXTENDED_LIMIT_INFORMATION()
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            ok = _kernel32.SetInformationJobObject(
                wintypes.HANDLE(self.handle),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                ctypes.byref(info),
                ctypes.sizeof(info),
            )
            if not ok:
                err = ctypes.get_last_error()
                self.close()
                raise ctypes.WinError(err)

    def assign_process(self, proc: subprocess.Popen[Any]) -> None:
        if self.handle is None:
            raise RuntimeError("Job object is closed")
        proc_handle = getattr(proc, "_handle", None)
        if proc_handle is not None:
            ok = _kernel32.AssignProcessToJobObject(
                wintypes.HANDLE(self.handle), wintypes.HANDLE(int(proc_handle))
            )
            if not ok:
                raise ctypes.WinError(ctypes.get_last_error())
            return
        self.assign_pid(proc.pid)

    def assign_pid(self, pid: int) -> None:
        if self.handle is None:
            raise RuntimeError("Job object is closed")
        proc_handle = _kernel32.OpenProcess(
            PROCESS_SET_QUOTA | PROCESS_TERMINATE, False, pid
        )
        if not proc_handle:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            ok = _kernel32.AssignProcessToJobObject(
                wintypes.HANDLE(self.handle), proc_handle
            )
            if not ok:
                raise ctypes.WinError(ctypes.get_last_error())
        finally:
            _kernel32.CloseHandle(proc_handle)

    def query_pids(self) -> list[int]:
        if self.handle is None:
            return []
        capacity = 64
        while True:
            class _PidList(ctypes.Structure):
                _fields_ = [
                    ("NumberOfAssignedProcesses", wintypes.DWORD),
                    ("NumberOfProcessIdsInList", wintypes.DWORD),
                    ("ProcessIdList", ctypes.c_size_t * capacity),
                ]

            buf = _PidList()
            ret_len = wintypes.DWORD(0)
            ok = _kernel32.QueryInformationJobObject(
                wintypes.HANDLE(self.handle),
                JOB_OBJECT_BASIC_PROCESS_ID_LIST,
                ctypes.byref(buf),
                ctypes.sizeof(buf),
                ctypes.byref(ret_len),
            )
            if ok:
                count = int(buf.NumberOfProcessIdsInList)
                return [int(buf.ProcessIdList[i]) for i in range(count)]
            err = ctypes.get_last_error()
            if err == ERROR_MORE_DATA and capacity < 4096:
                capacity *= 2
                continue
            raise ctypes.WinError(err)

    def terminate(self, exit_code: int = 1) -> None:
        if self.handle is None:
            return
        ok = _kernel32.TerminateJobObject(wintypes.HANDLE(self.handle), exit_code)
        if not ok:
            raise ctypes.WinError(ctypes.get_last_error())

    def close(self) -> None:
        if self.handle is not None:
            _kernel32.CloseHandle(wintypes.HANDLE(self.handle))
            self.handle = None

    def __enter__(self) -> Win32JobObject:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()


def is_pid_alive(pid: int) -> bool:
    """Return True if a process with `pid` is currently running."""
    if pid <= 0:
        return False
    if IS_WINDOWS:
        handle = _kernel32.OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, False, pid
        )
        if not handle:
            return False
        try:
            wait_res = _kernel32.WaitForSingleObject(handle, 0)
            if wait_res != WAIT_TIMEOUT:
                return False
            code = wintypes.DWORD(0)
            if _kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                return int(code.value) == STILL_ACTIVE
            return True
        finally:
            _kernel32.CloseHandle(handle)
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def wait_for_exit(pid: int, timeout: float = 5.0, poll_interval: float = 0.05) -> bool:
    """Wait up to `timeout` seconds for `pid` to exit. Returns True when dead."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not is_pid_alive(pid):
            return True
        time.sleep(poll_interval)
    return not is_pid_alive(pid)


def kill_pid_tree(pid: int) -> None:
    """Best-effort termination of `pid` and any descendants."""
    if not is_pid_alive(pid):
        return
    if IS_WINDOWS:
        subprocess.run(
            ["taskkill", "/F", "/T", "/PID", str(pid)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        return
    import signal

    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


class ProcessTracker:
    """Tracks spawned subprocesses and guarantees clean tree/job teardown."""

    def __init__(self, *, use_job_object: bool = True) -> None:
        self._use_job = use_job_object and IS_WINDOWS
        self._job: Win32JobObject | None = (
            Win32JobObject(kill_on_close=True) if self._use_job else None
        )
        self._procs: list[subprocess.Popen[Any]] = []
        self._pids: set[int] = set()

    @property
    def job(self) -> Win32JobObject | None:
        return self._job

    def track_pid(self, pid: int) -> None:
        if pid > 0:
            self._pids.add(pid)

    def spawn(
        self,
        cmd: Sequence[str | Path],
        *,
        cwd: str | Path | None = None,
        env: dict[str, str] | None = None,
        stdin: Any = None,
        stdout: Any = None,
        stderr: Any = None,
        bufsize: int = -1,
        text: bool = False,
        encoding: str | None = None,
        errors: str | None = None,
        creationflags: int = 0,
    ) -> subprocess.Popen[Any]:
        args = [str(c) for c in cmd]
        popen_kwargs: dict[str, Any] = {
            "cwd": str(cwd) if cwd is not None else None,
            "env": env,
            "stdin": stdin,
            "stdout": stdout,
            "stderr": stderr,
            "bufsize": bufsize,
            "text": text,
        }
        if text:
            popen_kwargs["encoding"] = encoding or "utf-8"
            popen_kwargs["errors"] = errors or "replace"
        if IS_WINDOWS and creationflags:
            popen_kwargs["creationflags"] = creationflags

        proc = subprocess.Popen(args, **popen_kwargs)
        self._procs.append(proc)
        self._pids.add(proc.pid)
        if self._job is not None:
            try:
                self._job.assign_process(proc)
            except OSError:
                # Process may have already exited before assignment.
                pass
        return proc

    def active_pids(self) -> list[int]:
        pids = set(self._pids)
        if self._job is not None:
            try:
                pids.update(self._job.query_pids())
            except OSError:
                pass
        return sorted(pid for pid in pids if is_pid_alive(pid))

    def terminate(self, proc: subprocess.Popen[Any], timeout: float = 5.0) -> None:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=timeout)

    def terminate_all(self, timeout: float = 5.0) -> None:
        # Snapshot job PIDs before closing the job object.
        if self._job is not None:
            try:
                self._pids.update(self._job.query_pids())
            except OSError:
                pass

        for proc in self._procs:
            if proc.poll() is None:
                try:
                    proc.terminate()
                except OSError:
                    pass

        deadline = time.monotonic() + min(timeout, 2.0)
        for proc in self._procs:
            remaining = max(0.05, deadline - time.monotonic())
            if proc.poll() is None:
                try:
                    proc.wait(timeout=remaining)
                except subprocess.TimeoutExpired:
                    pass

        if self._job is not None:
            try:
                self._job.terminate(1)
            except OSError:
                pass
            self._job.close()
            self._job = None

        for pid in list(self._pids):
            if is_pid_alive(pid):
                kill_pid_tree(pid)

        for proc in self._procs:
            if proc.poll() is None:
                try:
                    proc.kill()
                    proc.wait(timeout=1.0)
                except OSError:
                    pass
            for pipe in (proc.stdin, proc.stdout, proc.stderr):
                if pipe is not None:
                    try:
                        pipe.close()
                    except OSError:
                        pass

    def assert_no_zombies(
        self, extra_pids: Iterable[int] = (), timeout: float = 3.0
    ) -> None:
        check_pids = set(self._pids)
        check_pids.update(p for p in extra_pids if p > 0)
        if self._job is not None:
            try:
                check_pids.update(self._job.query_pids())
            except OSError:
                pass
        deadline = time.monotonic() + timeout
        alive: list[int] = []
        while True:
            alive = sorted(pid for pid in check_pids if is_pid_alive(pid))
            if not alive or time.monotonic() >= deadline:
                break
            time.sleep(0.05)
        if alive:
            raise ZombieProcessError(
                f"Tracked subprocess PIDs still alive after cleanup: {alive}"
            )
