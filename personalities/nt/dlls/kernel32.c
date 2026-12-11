/* kernel32.dll for Sunbeam's NT personality: the Win32 base API a console
 * program needs, on Sunbeam's ntdll. A bootstrap until Wine's PE DLLs run
 * above our ntdll (spec 7.3). */
#include "sbnt.h"

#define K32 __declspec(dllexport) WINAPI
#define INFINITE 0xFFFFFFFFu
#define WAIT_TIMEOUT 0x102u
#define WAIT_FAILED 0xFFFFFFFFu
#define INVALID_HANDLE_VALUE ((HANDLE)(LONG_PTR)-1)

static void set_error_from(NTSTATUS s) { teb_write32(TEB_LAST_ERROR, RtlNtStatusToDosError(s)); }

DWORD K32 GetLastError(void) { return (DWORD)teb_read(TEB_LAST_ERROR); }
void K32 SetLastError(DWORD e) { teb_write32(TEB_LAST_ERROR, e); }

/* --- process --- */

HANDLE K32 GetStdHandle(DWORD n) {
    char *params = *(char **)(peb() + PEB_PARAMS);
    switch ((int)n) {
    case -10: return *(HANDLE *)(params + PARAMS_STDIN);
    case -11: return *(HANDLE *)(params + PARAMS_STDOUT);
    case -12: return *(HANDLE *)(params + PARAMS_STDERR);
    default: return INVALID_HANDLE_VALUE;
    }
}

void K32 ExitProcess(UINT code) { NtTerminateProcess((HANDLE)-1, (NTSTATUS)code); for (;;); }
HANDLE K32 GetCurrentProcess(void) { return (HANDLE)-1; }
HANDLE K32 GetCurrentThread(void) { return (HANDLE)-2; }
DWORD K32 GetCurrentProcessId(void) { return (DWORD)teb_read(TEB_PID); }
DWORD K32 GetCurrentThreadId(void) { return (DWORD)teb_read(TEB_TID); }
HMODULE K32 GetModuleHandleA(LPCSTR name) { return name ? NULL : *(HMODULE *)(peb() + PEB_IMAGE_BASE); }

static char cmdline_a[1024];
LPSTR K32 GetCommandLineA(void) {
    if (!cmdline_a[0]) {
        UNICODE_STRING *u = (UNICODE_STRING *)(*(char **)(peb() + PEB_PARAMS) + PARAMS_CMDLINE);
        int n = u->Length / 2;
        if (n > (int)sizeof(cmdline_a) - 1)
            n = sizeof(cmdline_a) - 1;
        for (int i = 0; i < n; i++)
            cmdline_a[i] = u->Buffer[i] < 128 ? (char)u->Buffer[i] : '?';
        cmdline_a[n] = 0;
    }
    return cmdline_a;
}
WCHAR *K32 GetCommandLineW(void) {
    return ((UNICODE_STRING *)(*(char **)(peb() + PEB_PARAMS) + PARAMS_CMDLINE))->Buffer;
}

/* --- files and the console --- */

BOOL K32 WriteFile(HANDLE h, LPCVOID buf, DWORD n, DWORD *written, PVOID overlapped) {
    (void)overlapped;
    IO_STATUS_BLOCK io = { 0 };
    NTSTATUS s = NtWriteFile(h, NULL, NULL, NULL, &io, buf, n, NULL, NULL);
    if (written)
        *written = NT_SUCCESS(s) ? (DWORD)io.Information : 0;
    if (!NT_SUCCESS(s))
        set_error_from(s);
    return NT_SUCCESS(s);
}

BOOL K32 ReadFile(HANDLE h, LPVOID buf, DWORD n, DWORD *got, PVOID overlapped) {
    (void)overlapped;
    IO_STATUS_BLOCK io = { 0 };
    NTSTATUS s = NtReadFile(h, NULL, NULL, NULL, &io, buf, n, NULL, NULL);
    if ((ULONG)s == 0xC0000011) { /* end of file: success, 0 bytes */
        if (got)
            *got = 0;
        return TRUE;
    }
    if (got)
        *got = NT_SUCCESS(s) ? (DWORD)io.Information : 0;
    if (!NT_SUCCESS(s))
        set_error_from(s);
    return NT_SUCCESS(s);
}

BOOL K32 WriteConsoleA(HANDLE h, LPCVOID buf, DWORD n, DWORD *written, PVOID r) {
    (void)r;
    return WriteFile(h, buf, n, written, NULL);
}

void K32 OutputDebugStringA(LPCSTR s) {
    DWORD w;
    WriteFile(GetStdHandle((DWORD)-12), s, (DWORD)strlen(s), &w, NULL);
}

/* "C:\dir\file" -> "\??\C:\dir\file" in UTF-16 */
static NTSTATUS nt_path(LPCSTR name, WCHAR *buf, int cap, UNICODE_STRING *u, OBJECT_ATTRIBUTES *oa) {
    static const char prefix[] = "\\??\\";
    int n = 0;
    for (const char *p = prefix; *p && n < cap - 1; p++)
        buf[n++] = *p;
    for (const char *p = name; *p && n < cap - 1; p++)
        buf[n++] = (unsigned char)*p;
    buf[n] = 0;
    u->Buffer = buf;
    u->Length = (USHORT)(n * 2);
    u->MaximumLength = (USHORT)(n * 2 + 2);
    *oa = (OBJECT_ATTRIBUTES){ .Length = sizeof *oa, .ObjectName = u, .Attributes = 0x40 /* OBJ_CASE_INSENSITIVE */ };
    return 0;
}

HANDLE K32 CreateFileA(LPCSTR name, DWORD access, DWORD share, PVOID sa, DWORD disposition, DWORD flags, HANDLE tmpl) {
    (void)sa; (void)tmpl;
    static const ULONG nt_disposition[] = { 0, 2 /* CREATE_NEW: FILE_CREATE */, 5 /* CREATE_ALWAYS: OVERWRITE_IF */,
                                            1 /* OPEN_EXISTING: FILE_OPEN */, 3 /* OPEN_ALWAYS: OPEN_IF */,
                                            4 /* TRUNCATE_EXISTING: OVERWRITE */ };
    if (disposition < 1 || disposition > 5) {
        SetLastError(87);
        return INVALID_HANDLE_VALUE;
    }
    WCHAR buf[300];
    UNICODE_STRING u;
    OBJECT_ATTRIBUTES oa;
    nt_path(name, buf, 300, &u, &oa);
    HANDLE h;
    IO_STATUS_BLOCK io;
    NTSTATUS s = NtCreateFile(&h, access, &oa, &io, NULL, flags, share, nt_disposition[disposition], 0x20 /* synchronous */, NULL, 0);
    if (!NT_SUCCESS(s)) {
        set_error_from(s);
        return INVALID_HANDLE_VALUE;
    }
    SetLastError(0);
    return h;
}

BOOL K32 DeleteFileA(LPCSTR name) {
    WCHAR buf[300];
    UNICODE_STRING u;
    OBJECT_ATTRIBUTES oa;
    nt_path(name, buf, 300, &u, &oa);
    NTSTATUS s = SbDeleteFile(&oa);
    if (!NT_SUCCESS(s))
        set_error_from(s);
    return NT_SUCCESS(s);
}

DWORD K32 GetFileSize(HANDLE h, DWORD *high) {
    LONGLONG size = 0;
    NTSTATUS s = SbQueryFileSize(h, &size);
    if (!NT_SUCCESS(s)) {
        set_error_from(s);
        return 0xFFFFFFFFu;
    }
    if (high)
        *high = (DWORD)(size >> 32);
    return (DWORD)size;
}

BOOL K32 CloseHandle(HANDLE h) {
    NTSTATUS s = NtClose(h);
    if (!NT_SUCCESS(s))
        set_error_from(s);
    return NT_SUCCESS(s);
}

/* --- memory --- */

LPVOID K32 VirtualAlloc(LPVOID addr, SIZE_T size, DWORD type, DWORD protect) {
    PVOID base = addr;
    SIZE_T sz = size;
    NTSTATUS s = NtAllocateVirtualMemory((HANDLE)-1, &base, 0, &sz, type, protect);
    if (!NT_SUCCESS(s)) {
        set_error_from(s);
        return NULL;
    }
    return base;
}

BOOL K32 VirtualFree(LPVOID addr, SIZE_T size, DWORD type) {
    PVOID base = addr;
    SIZE_T sz = size;
    NTSTATUS s = NtFreeVirtualMemory((HANDLE)-1, &base, &sz, type);
    return NT_SUCCESS(s);
}

BOOL K32 VirtualProtect(LPVOID addr, SIZE_T size, DWORD protect, DWORD *old) {
    PVOID base = addr;
    SIZE_T sz = size;
    ULONG o = 0;
    NTSTATUS s = NtProtectVirtualMemory((HANDLE)-1, &base, &sz, protect, &o);
    if (old)
        *old = o;
    return NT_SUCCESS(s);
}

/* The process heap: first-fit over 1 MiB arenas, 16-byte aligned blocks
 * with a size header; a lock-free compare-and-swap spinlock. */
typedef struct block { SIZE_T size; struct block *next; } block;
static block *free_list;
static volatile long heap_lock;
static void lock(void) { while (__atomic_exchange_n(&heap_lock, 1, __ATOMIC_ACQUIRE)) NtYieldExecution(); }
static void unlock(void) { __atomic_store_n(&heap_lock, 0, __ATOMIC_RELEASE); }

HANDLE K32 GetProcessHeap(void) { return (HANDLE)0x1000; }

LPVOID K32 HeapAlloc(HANDLE heap, DWORD flags, SIZE_T n) {
    (void)heap;
    SIZE_T need = ((n + 15) & ~(SIZE_T)15) + 16;
    lock();
    block **pp = &free_list;
    while (*pp && (*pp)->size < need)
        pp = &(*pp)->next;
    if (!*pp) {
        SIZE_T arena = need > (1 << 20) ? need : (1 << 20);
        block *b = VirtualAlloc(NULL, arena, 0x3000 /* MEM_COMMIT | MEM_RESERVE */, 4 /* PAGE_READWRITE */);
        if (!b) {
            unlock();
            return NULL;
        }
        b->size = arena;
        b->next = free_list;
        free_list = b;
        pp = &free_list;
    }
    block *b = *pp;
    if (b->size >= need + 64) {
        block *rest = (block *)((char *)b + need);
        rest->size = b->size - need;
        rest->next = b->next;
        *pp = rest;
        b->size = need;
    } else {
        *pp = b->next;
    }
    unlock();
    char *p = (char *)b + 16;
    if (flags & 8 /* HEAP_ZERO_MEMORY */)
        memset(p, 0, b->size - 16);
    return p;
}

BOOL K32 HeapFree(HANDLE heap, DWORD flags, LPVOID p) {
    (void)heap; (void)flags;
    if (!p)
        return TRUE;
    block *b = (block *)((char *)p - 16);
    lock();
    b->next = free_list;
    free_list = b;
    unlock();
    return TRUE;
}

LPVOID K32 HeapReAlloc(HANDLE heap, DWORD flags, LPVOID p, SIZE_T n) {
    LPVOID q = HeapAlloc(heap, flags, n);
    if (q && p) {
        SIZE_T old = ((block *)((char *)p - 16))->size - 16;
        memcpy(q, p, old < n ? old : n);
        HeapFree(heap, 0, p);
    }
    return q;
}

/* --- threads and synchronization --- */

HANDLE K32 CreateThread(PVOID sa, SIZE_T stack, DWORD (WINAPI *start)(LPVOID), LPVOID param, DWORD flags, DWORD *tid) {
    (void)sa; (void)stack; (void)flags;
    ULONG id = 0;
    NTSTATUS h = SbCreateThread((PVOID)start, param, &id);
    if (!NT_SUCCESS(h)) {
        set_error_from(h);
        return NULL;
    }
    if (tid)
        *tid = id;
    return (HANDLE)(ULONG_PTR)(ULONG)h;
}

void K32 ExitThread(DWORD code) { NtTerminateThread((HANDLE)-2, (NTSTATUS)code); for (;;); }

static LARGE_INTEGER *timeout_of(DWORD ms, LARGE_INTEGER *t) {
    if (ms == INFINITE)
        return NULL;
    t->QuadPart = -(LONGLONG)ms * 10000;
    return t;
}

DWORD K32 WaitForSingleObject(HANDLE h, DWORD ms) {
    LARGE_INTEGER t;
    NTSTATUS s = NtWaitForSingleObject(h, FALSE, timeout_of(ms, &t));
    if (!NT_SUCCESS(s)) {
        set_error_from(s);
        return WAIT_FAILED;
    }
    return (DWORD)s; /* WAIT_OBJECT_0, WAIT_ABANDONED or WAIT_TIMEOUT */
}

DWORD K32 WaitForMultipleObjects(DWORD n, HANDLE *hs, BOOL all, DWORD ms) {
    LARGE_INTEGER t;
    NTSTATUS s = NtWaitForMultipleObjects(n, hs, all ? 0 /* WaitAll */ : 1 /* WaitAny */, FALSE, timeout_of(ms, &t));
    if (!NT_SUCCESS(s)) {
        set_error_from(s);
        return WAIT_FAILED;
    }
    return (DWORD)s;
}

HANDLE K32 CreateEventA(PVOID sa, BOOL manual, BOOL initial, LPCSTR name) {
    (void)sa; (void)name;
    HANDLE h;
    NTSTATUS s = NtCreateEvent(&h, 0x1F0003, NULL, manual ? 0 /* NotificationEvent */ : 1 /* SynchronizationEvent */, (BOOLEAN)initial);
    if (!NT_SUCCESS(s)) {
        set_error_from(s);
        return NULL;
    }
    return h;
}
BOOL K32 SetEvent(HANDLE h) { return NT_SUCCESS(NtSetEvent(h, NULL)); }
BOOL K32 ResetEvent(HANDLE h) { return NT_SUCCESS(NtResetEvent(h, NULL)); }

HANDLE K32 CreateMutexA(PVOID sa, BOOL owner, LPCSTR name) {
    (void)sa; (void)name;
    HANDLE h;
    NTSTATUS s = NtCreateMutant(&h, 0x1F0001, NULL, (BOOLEAN)owner);
    if (!NT_SUCCESS(s)) {
        set_error_from(s);
        return NULL;
    }
    return h;
}
BOOL K32 ReleaseMutex(HANDLE h) { return NT_SUCCESS(NtReleaseMutant(h, NULL)); }

void K32 Sleep(DWORD ms) {
    LARGE_INTEGER t = { .QuadPart = -(LONGLONG)ms * 10000 };
    if (ms == 0)
        NtYieldExecution();
    else
        NtDelayExecution(FALSE, &t);
}

/* --- time --- */

BOOL K32 QueryPerformanceCounter(LARGE_INTEGER *c) { return NT_SUCCESS(NtQueryPerformanceCounter(c, NULL)); }
BOOL K32 QueryPerformanceFrequency(LARGE_INTEGER *f) {
    LARGE_INTEGER c;
    return NT_SUCCESS(NtQueryPerformanceCounter(&c, f));
}
ULONG64 K32 GetTickCount64(void) {
    LARGE_INTEGER c, f;
    NtQueryPerformanceCounter(&c, &f);
    return (ULONG64)c.QuadPart * 1000 / (ULONG64)f.QuadPart;
}
DWORD K32 GetTickCount(void) { return (DWORD)GetTickCount64(); }
void K32 GetSystemTimeAsFileTime(LARGE_INTEGER *ft) { NtQuerySystemTime(ft); }

/* --- strings --- */

int K32 lstrlenA(LPCSTR s) { return s ? (int)strlen(s) : 0; }

BOOL WINAPI DllMainCRTStartup(HMODULE h, DWORD reason, LPVOID r) {
    (void)h; (void)r;
    if (reason == 1)
        SetLastError(0);
    return TRUE;
}
