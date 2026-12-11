# Windows programs on Sunbeam (NT personality)

Sunbeam runs 64-bit Windows console programs unmodified on x86-64. A PE
program is started like any other program: from the shell, by `execve`,
or as a child of a Linux process. It runs in the same 8 MB machine as
everything else.

```
make test-windows            # build the DLLs and test programs, boot, run them
make windows                 # build/windows/*.dll, *.exe, initramfs-windows.cpio
```

Building needs MinGW-w64 (`x86_64-w64-mingw32-gcc`).

## How it works

* **One process layer.** The NT personality is a second front end to the
  Linux personality's processes. It shares their address spaces,
  threads, files, wait status and signals. When `execve` sees a PE image
  (`MZ` + `PE\0\0`), the process becomes an NT process. Its `syscall`s
  then go to the NT dispatcher instead of the Linux one. To its parent
  it is still an ordinary process: `$?` is the Windows exit code, low
  8 bits.
* **Kernel loader.** The kernel maps the program and every DLL it
  imports from `C:\Windows\System32` (`/windows/system32`), section by
  section. It maps each image at its preferred base, or relocates it,
  then fills the import tables (following forwarders) and applies the
  section permissions. It also builds the PEB, the process parameters
  (standard handles, UTF-16 command line) and a TEB per thread, which it
  points to through the GS base.
* **Sunbeam's ntdll.** Execution starts in `ntdll!SbProcessStartup`. It
  calls the DLLs' entry points in dependency order and then the
  program's entry. The NT services are `syscall` with Sunbeam's own
  numbers (`personalities/nt/src/service.rs`) and the Windows x64
  calling convention. Arguments go in r10, rdx, r8 and r9, then on the
  stack after the home area.
* **kernel32.** Sunbeam's `kernel32.dll` is a small Win32 base layer on
  top of ntdll. It covers handles and errors, console and file I/O,
  `CreateFile`, the process heap and `VirtualAlloc`, threads, events,
  mutexes, waits, `Sleep` and clocks.

| NT object | Backed by |
|---|---|
| File, console | an open file of the process (handles 0-2 are its descriptors 0-2, so redirection works) |
| Event, mutant | NT semantics: manual and auto reset, recursive ownership |
| Thread | a Linux-personality thread with its own TEB; signaled when it exits |

Paths: `C:\` is the root of the file system, and `\` becomes `/`. So
`C:\tmp\x.txt` is `/tmp/x.txt`.

A fault ends the process with `STATUS_ACCESS_VIOLATION`. There is no
structured exception handling yet.

## Not yet

* SEH and vectored exception handlers. APCs and alertable waits.
  I/O completion ports. Sections and memory-mapped files. The registry.
  Named objects. GUI (user32, gdi32).
* The C runtime DLLs (msvcrt/ucrt). Test programs are built with
  `-nostdlib` against kernel32 alone.
* The plan for breadth is Wine's PE-side DLLs running on top of
  Sunbeam's ntdll. Wine's ntdll is replaced by Sunbeam's, so the NT
  services stay in the personality instead of in a Unix library.
* 32-bit programs (WoW64) and ARM64 PE.
