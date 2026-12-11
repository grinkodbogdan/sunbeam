/* A Win32 console program for Sunbeam's NT personality: only the
 * Windows API (kernel32), no C runtime. Built with MinGW-w64 as a normal
 * PE32+ executable; started from the Linux shell like any program. */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>

static HANDLE out;
static int fails;

static void put(const char *s) {
    DWORD w;
    WriteFile(out, s, lstrlenA(s), &w, NULL);
}
static void check(int ok, const char *what) {
    put(ok ? "win: ok   " : "win: FAIL ");
    put(what);
    put("\n");
    if (!ok)
        fails++;
}

static volatile LONG counter;
static HANDLE mutex, go;

static DWORD WINAPI worker(LPVOID arg) {
    WaitForSingleObject(go, INFINITE); /* a manual-reset event releases all */
    for (int i = 0; i < 1000; i++) {
        WaitForSingleObject(mutex, INFINITE);
        LONG v = counter;
        if (i % 100 == 0)
            Sleep(0);
        counter = v + 1;
        ReleaseMutex(mutex);
    }
    return (DWORD)(ULONG_PTR)arg * 10;
}

int mainCRTStartup(void) {
    out = GetStdHandle(STD_OUTPUT_HANDLE);
    put("hello from a Windows program on Sunbeam\n");
    put("win: command line: ");
    put(GetCommandLineA());
    put("\n");
    check(GetModuleHandleA(NULL) != NULL && GetCurrentProcessId() != 0, "process, module and ids");

    char *mem = HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, 100000);
    int zero = mem != NULL;
    for (int i = 0; zero && i < 100000; i++)
        zero = mem[i] == 0;
    check(zero, "heap: 100 KB zeroed");
    HeapFree(GetProcessHeap(), 0, mem);
    char *v = VirtualAlloc(NULL, 1 << 20, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    v[0] = 1;
    v[(1 << 20) - 1] = 2;
    check(v && v[0] + v[(1 << 20) - 1] == 3 && VirtualFree(v, 0, MEM_RELEASE), "VirtualAlloc 1 MB and free");

    mutex = CreateMutexA(NULL, FALSE, NULL);
    go = CreateEventA(NULL, TRUE, FALSE, NULL);
    HANDLE t[4];
    DWORD ids[4];
    for (int i = 0; i < 4; i++)
        t[i] = CreateThread(NULL, 0, worker, (LPVOID)(ULONG_PTR)(i + 1), 0, &ids[i]);
    check(t[0] && t[3] && ids[0] != ids[3] && WaitForSingleObject(t[0], 50) == WAIT_TIMEOUT, "4 threads waiting on an event (wait times out)");
    SetEvent(go);
    check(WaitForMultipleObjects(4, t, TRUE, 10000) == WAIT_OBJECT_0, "WaitForMultipleObjects: all threads done");
    check(counter == 4000, "mutex: 4 threads x 1000 increments");
    DWORD code = 0;
    (void)code;
    for (int i = 0; i < 4; i++)
        CloseHandle(t[i]);

    ULONGLONG t0 = GetTickCount64();
    Sleep(100);
    ULONGLONG dt = GetTickCount64() - t0;
    check(dt >= 100 && dt < 1000, "Sleep(100) and GetTickCount64");

    HANDLE f = CreateFileA("C:\\tmp\\win.txt", GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    DWORD w = 0;
    BOOL wrote = f != INVALID_HANDLE_VALUE && WriteFile(f, "written by win32\n", 17, &w, NULL) && w == 17;
    CloseHandle(f);
    f = CreateFileA("C:\\tmp\\win.txt", GENERIC_READ, 0, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    char buf[64] = { 0 };
    DWORD r = 0;
    BOOL read = f != INVALID_HANDLE_VALUE && GetFileSize(f, NULL) == 17 && ReadFile(f, buf, sizeof buf, &r, NULL) && r == 17;
    CloseHandle(f);
    check(wrote && read && buf[0] == 'w' && buf[16] == '\n', "CreateFile, WriteFile, ReadFile on C:\\tmp");
    HANDLE missing = CreateFileA("C:\\nope\\x.txt", GENERIC_READ, 0, NULL, OPEN_EXISTING, 0, NULL);
    check(missing == INVALID_HANDLE_VALUE && GetLastError() == ERROR_PATH_NOT_FOUND, "missing path: ERROR_PATH_NOT_FOUND");

    put(fails ? "win: FAILED\n" : "win: all checks passed\n");
    ExitProcess(fails ? 1 : 7);
    return 0;
}
