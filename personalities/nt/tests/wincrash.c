/* Writes through a null pointer: without SEH the NT personality ends the
 * process with STATUS_ACCESS_VIOLATION (exit status 0xC0000005 & 0xFF). */
#include <windows.h>

int mainCRTStartup(void) {
    DWORD w;
    WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), "crashing\n", 9, &w, NULL);
    *(volatile int *)(ULONG_PTR)GetTickCount() /* 0 + small */ = 1;
    ExitProcess(0);
    return 0;
}
