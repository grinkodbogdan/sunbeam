# Android on Sunbeam

Android support comes from flare (github.com/grinkodbogdan, the
`wec7-c2` repository's Android work): its Binder driver and `droid`,
moved onto Sunbeam's Linux personality. Android needs no personality of
its own (spec 7.2): it is the Linux personality plus Android's kernel
features.

## Binder

`personalities/linux/src/binder.rs` is Android's IPC as the Linux binder
driver presents it: `/dev/binder`, `/dev/hwbinder` and `/dev/vndbinder`,
protocol version 8, 64-bit structures, so libbinder and servicemanager
can run unmodified. It is a native safe-Rust service, ported from
flare's to Sunbeam's threaded processes (one lock over all Binder state;
readers block on a wait queue and wake for signals and group exit).

* Each open is a process's binder state; `mmap` gives it a receive area
  it can only read and the kernel fills (`VmSpace::write_kernel`).
* Transactions and replies are copied into the receiver's area; binder
  objects are translated (local object -> handle in the receiver, a
  handle to the receiver's own object -> the object again); file
  descriptors are duplicated into the receiver.
* Context manager (handle 0, servicemanager's role), nested
  transactions with reply routing, one-way calls, death notifications
  and dead replies when a process goes away.

`userspace/binder-test.c` (flare's test) runs a context manager and a
client through the real UAPI (`<linux/android/binder.h>`): registration
carrying a binder object and a file descriptor, a call back into the
client's object through its handle, and a death notification. It passes
on x86-64, AArch64 and RISC-V.

Not yet (as in flare): scatter-gather (`BC_TRANSACTION_SG`, HIDL),
reference counting towards node owners (`BR_INCREFS`/`BR_ACQUIRE`),
thread-pool spawning hints, priority inheritance.

## Apps without Android's userspace: droid

`compat/android/droid` runs Android apps straight from their APKs, with
no `init`, servicemanager, zygote, ART or system_server: it reads the
APK (zip, binary XML manifest), interprets the DEX bytecode, and
implements the Java core library and the Android API it needs in Rust
(see flare's `docs/android.md` for the full description). On Sunbeam it
is an ordinary static Linux program (about 700 KiB).

```
sunbeam:~# droid /data/app/hello.apk
droid: org.flare.hello: launching org.flare.hello.MainActivity (5 classes, 1 dex)
I/FlareHello: onCreate on Sunbeam virt-phone, API 35
I/FlareHello: sum 1..100 = 5050, fib(20) = 6765, 7/2.0 = 3.5
...
droid: org.flare.hello.MainActivity finished cleanly (0 missing APIs)
```

`tools/build-android.sh ARCH` builds droid for the architecture and the
test apps from source with Android's own toolchain (javac/kotlinc, d8 or
R8, aapt2 against API 35; downloaded once, SHA-256 pinned). `make
ARCH=... test-android` runs `tools/android_test.py`: Binder, a Java app,
an R8-shrunk Kotlin app and a 51-check self-test app, in the same 8 MB
machine as the Linux test, on all three architectures.

## Next

* memfd and dma-buf heaps (shared graphics buffers), eBPF, SELinux
  hooks, ueventd and property/init expectations (spec 7.2).
* ART and Android Translation Layer, as flare runs them (45 MB: a
  larger machine), then AOSP's own userspace.
