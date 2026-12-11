/* Types and services shared by Sunbeam's ntdll and kernel32. Sunbeam's own
 * definitions: no Windows SDK headers, no CRT. */
#ifndef SBNT_H
#define SBNT_H
typedef unsigned char UCHAR, BYTE, BOOLEAN;
typedef unsigned short USHORT, WORD, WCHAR;
typedef unsigned int UINT, ULONG, DWORD;
typedef int INT, LONG, BOOL, NTSTATUS;
typedef unsigned long long ULONG64, ULONG_PTR, SIZE_T, DWORD64;
typedef long long LONGLONG, LONG_PTR;
typedef void *HANDLE, *PVOID, *LPVOID, *HMODULE;
typedef const void *LPCVOID;
typedef char CHAR, *LPSTR;
typedef const char *LPCSTR;
#define NULL ((void *)0)
#define TRUE 1
#define FALSE 0
#define WINAPI __attribute__((ms_abi))
#define NT_SUCCESS(s) ((NTSTATUS)(s) >= 0)

typedef struct { USHORT Length, MaximumLength; WCHAR *Buffer; } UNICODE_STRING;
typedef struct { ULONG Length; HANDLE RootDirectory; UNICODE_STRING *ObjectName; ULONG Attributes; PVOID SecurityDescriptor, SecurityQualityOfService; } OBJECT_ATTRIBUTES;
typedef struct { union { NTSTATUS Status; PVOID Pointer; }; ULONG_PTR Information; } IO_STATUS_BLOCK;
typedef union { struct { DWORD LowPart; LONG HighPart; }; LONGLONG QuadPart; } LARGE_INTEGER;

/* Sunbeam's service numbers (personalities/nt/src/service.rs). */
#define SB_NtClose 0
#define SB_NtWriteFile 1
#define SB_NtReadFile 2
#define SB_NtAllocateVirtualMemory 3
#define SB_NtFreeVirtualMemory 4
#define SB_NtTerminateProcess 5
#define SB_SbCreateThread 6
#define SB_NtCreateEvent 7
#define SB_NtSetEvent 8
#define SB_NtResetEvent 9
#define SB_NtWaitForSingleObject 10
#define SB_NtDelayExecution 11
#define SB_NtQueryPerformanceCounter 12
#define SB_NtQuerySystemTime 13
#define SB_NtCreateFile 14
#define SB_SbQueryFileSize 15
#define SB_NtTerminateThread 16
#define SB_NtProtectVirtualMemory 17
#define SB_NtWaitForMultipleObjects 18
#define SB_NtCreateMutant 19
#define SB_NtReleaseMutant 20
#define SB_SbDeleteFile 21
#define SB_NtYieldExecution 22

/* The TEB and PEB fields Sunbeam fills (x64 layout offsets). */
#define TEB_SELF 0x30
#define TEB_PID 0x40
#define TEB_TID 0x48
#define TEB_PEB 0x60
#define TEB_LAST_ERROR 0x68
#define PEB_IMAGE_BASE 0x10
#define PEB_PARAMS 0x20
#define PARAMS_STDIN 0x20
#define PARAMS_STDOUT 0x28
#define PARAMS_STDERR 0x30
#define PARAMS_CMDLINE 0x70

static inline ULONG_PTR teb_read(ULONG off) {
    ULONG_PTR v;
    __asm__ volatile("movq %%gs:(%1), %0" : "=r"(v) : "r"((ULONG_PTR)off));
    return v;
}
static inline void teb_write32(ULONG off, DWORD v) {
    __asm__ volatile("movl %0, %%gs:(%1)" : : "r"(v), "r"((ULONG_PTR)off) : "memory");
}
static inline char *peb(void) { return (char *)teb_read(TEB_PEB); }

NTSTATUS WINAPI NtClose(HANDLE);
NTSTATUS WINAPI NtWriteFile(HANDLE, HANDLE, PVOID, PVOID, IO_STATUS_BLOCK *, const void *, ULONG, LARGE_INTEGER *, ULONG *);
NTSTATUS WINAPI NtReadFile(HANDLE, HANDLE, PVOID, PVOID, IO_STATUS_BLOCK *, void *, ULONG, LARGE_INTEGER *, ULONG *);
NTSTATUS WINAPI NtAllocateVirtualMemory(HANDLE, PVOID *, ULONG_PTR, SIZE_T *, ULONG, ULONG);
NTSTATUS WINAPI NtFreeVirtualMemory(HANDLE, PVOID *, SIZE_T *, ULONG);
NTSTATUS WINAPI NtProtectVirtualMemory(HANDLE, PVOID *, SIZE_T *, ULONG, ULONG *);
NTSTATUS WINAPI NtTerminateProcess(HANDLE, NTSTATUS);
NTSTATUS WINAPI NtTerminateThread(HANDLE, NTSTATUS);
NTSTATUS WINAPI SbCreateThread(PVOID start, PVOID param, ULONG *tid);
NTSTATUS WINAPI NtCreateEvent(HANDLE *, ULONG, OBJECT_ATTRIBUTES *, ULONG, BOOLEAN);
NTSTATUS WINAPI NtSetEvent(HANDLE, LONG *);
NTSTATUS WINAPI NtResetEvent(HANDLE, LONG *);
NTSTATUS WINAPI NtCreateMutant(HANDLE *, ULONG, OBJECT_ATTRIBUTES *, BOOLEAN);
NTSTATUS WINAPI NtReleaseMutant(HANDLE, LONG *);
NTSTATUS WINAPI NtWaitForSingleObject(HANDLE, BOOLEAN, LARGE_INTEGER *);
NTSTATUS WINAPI NtWaitForMultipleObjects(ULONG, HANDLE *, ULONG, BOOLEAN, LARGE_INTEGER *);
NTSTATUS WINAPI NtDelayExecution(BOOLEAN, LARGE_INTEGER *);
NTSTATUS WINAPI NtYieldExecution(void);
NTSTATUS WINAPI NtQueryPerformanceCounter(LARGE_INTEGER *, LARGE_INTEGER *);
NTSTATUS WINAPI NtQuerySystemTime(LARGE_INTEGER *);
NTSTATUS WINAPI NtCreateFile(HANDLE *, ULONG, OBJECT_ATTRIBUTES *, IO_STATUS_BLOCK *, LARGE_INTEGER *, ULONG, ULONG, ULONG, ULONG, PVOID, ULONG);
NTSTATUS WINAPI SbQueryFileSize(HANDLE, LONGLONG *);
NTSTATUS WINAPI SbDeleteFile(OBJECT_ATTRIBUTES *);
ULONG WINAPI RtlNtStatusToDosError(NTSTATUS);
void *memcpy(void *, const void *, SIZE_T);
void *memset(void *, int, SIZE_T);
SIZE_T strlen(const char *);
#endif
