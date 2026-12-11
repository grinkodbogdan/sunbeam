/* ntdll.dll for Sunbeam's NT personality: the stable boundary between
 * Windows programs and the kernel (spec 7.3). System services are
 * `syscall`s with Sunbeam's numbers; the kernel starts every process and
 * thread here (SbProcessStartup, SbThreadStartup). */
#include "sbnt.h"

#define SERVICE(name)                                                    \
    __asm__(".globl " #name "\n" #name ":\n"                             \
            "    mov %rcx, %r10\n"                                       \
            "    mov $" SB_STR(SB_##name) ", %eax\n"                     \
            "    syscall\n"                                              \
            "    ret\n");
#define SB_STR(x) SB_STR2(x)
#define SB_STR2(x) #x

SERVICE(NtClose)
SERVICE(NtWriteFile)
SERVICE(NtReadFile)
SERVICE(NtAllocateVirtualMemory)
SERVICE(NtFreeVirtualMemory)
SERVICE(NtTerminateProcess)
SERVICE(SbCreateThread)
SERVICE(NtCreateEvent)
SERVICE(NtSetEvent)
SERVICE(NtResetEvent)
SERVICE(NtWaitForSingleObject)
SERVICE(NtDelayExecution)
SERVICE(NtQueryPerformanceCounter)
SERVICE(NtQuerySystemTime)
SERVICE(NtCreateFile)
SERVICE(SbQueryFileSize)
SERVICE(NtTerminateThread)
SERVICE(NtProtectVirtualMemory)
SERVICE(NtWaitForMultipleObjects)
SERVICE(NtCreateMutant)
SERVICE(NtReleaseMutant)
SERVICE(SbDeleteFile)
SERVICE(NtYieldExecution)

/* What the kernel passes to SbProcessStartup. */
struct sb_startup {
    ULONG64 exe_entry;
    ULONG64 ndlls;
    struct { ULONG64 base, entry; } dll[];
};

typedef BOOL (WINAPI *dllmain_t)(HMODULE, DWORD, LPVOID);

void WINAPI SbProcessStartup(struct sb_startup *s) {
    for (ULONG64 i = 0; i < s->ndlls; i++)
        if (s->dll[i].entry)
            ((dllmain_t)s->dll[i].entry)((HMODULE)s->dll[i].base, 1 /* DLL_PROCESS_ATTACH */, NULL);
    int code = ((int (WINAPI *)(void))s->exe_entry)();
    NtTerminateProcess((HANDLE)-1, code);
}

void WINAPI SbThreadStartup(DWORD (WINAPI *start)(LPVOID), LPVOID param) {
    NtTerminateThread((HANDLE)-2, start(param));
}

/* The C runtime pieces ntdll exports on Windows too. */
void *memcpy(void *d, const void *s, SIZE_T n) {
    char *dd = d;
    const char *ss = s;
    while (n--)
        *dd++ = *ss++;
    return d;
}
void *memmove(void *d, const void *s, SIZE_T n) {
    char *dd = d;
    const char *ss = s;
    if (dd < ss)
        while (n--)
            *dd++ = *ss++;
    else
        while (n--)
            dd[n] = ss[n];
    return d;
}
void *memset(void *d, int c, SIZE_T n) {
    char *dd = d;
    while (n--)
        *dd++ = (char)c;
    return d;
}
int memcmp(const void *a, const void *b, SIZE_T n) {
    const UCHAR *x = a, *y = b;
    for (; n; n--, x++, y++)
        if (*x != *y)
            return *x - *y;
    return 0;
}
SIZE_T strlen(const char *s) {
    SIZE_T n = 0;
    while (s[n])
        n++;
    return n;
}

void WINAPI RtlInitUnicodeString(UNICODE_STRING *u, const WCHAR *s) {
    SIZE_T n = 0;
    while (s && s[n])
        n++;
    u->Buffer = (WCHAR *)s;
    u->Length = (USHORT)(n * 2);
    u->MaximumLength = (USHORT)(n * 2 + 2);
}

ULONG WINAPI RtlNtStatusToDosError(NTSTATUS s) {
    switch ((ULONG)s) {
    case 0: return 0;
    case 0xC0000034: return 2;  /* ERROR_FILE_NOT_FOUND */
    case 0xC000003A: return 3;  /* ERROR_PATH_NOT_FOUND */
    case 0xC0000022: return 5;  /* ERROR_ACCESS_DENIED */
    case 0xC0000008: return 6;  /* ERROR_INVALID_HANDLE */
    case 0xC0000017: return 8;  /* ERROR_NOT_ENOUGH_MEMORY */
    case 0xC000000D: return 87; /* ERROR_INVALID_PARAMETER */
    case 0xC0000035: return 80; /* ERROR_FILE_EXISTS */
    case 0xC0000011: return 38; /* ERROR_HANDLE_EOF */
    default: return 317;        /* ERROR_MR_MID_NOT_FOUND */
    }
}

BOOL WINAPI DllMainCRTStartup(HMODULE h, DWORD reason, LPVOID r) {
    (void)h; (void)reason; (void)r;
    return TRUE;
}
