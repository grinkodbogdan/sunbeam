/* Oxide x86-64 entry (TRUSTED, arch backend).
 *
 * Multiboot v1 loader hands us: 32-bit protected mode, paging off,
 * EAX = 0x2BADB002, EBX = physical address of the Multiboot info block.
 *
 * We: record the TSC (boot chart t=0), zero .bss, check for long mode,
 * identity-map the first 1 GiB with 2 MiB pages, enter long mode, enable
 * SSE, and call oxf_entry(magic, info, entry_tsc).
 */

.section .multiboot, "a"
.balign 4
    .long 0x1BADB002                    /* magic */
    .long 0x00000003                    /* flags: page-align modules, want memory map */
    .long -(0x1BADB002 + 0x00000003)    /* checksum */

.section .boot.text, "ax"
.code32
.global _start
_start:
    cli
    cld
    mov ebp, eax                        /* multiboot magic */

    rdtsc                               /* t = 0 for the boot chart */
    mov esp, eax                        /* (no stack yet: park TSC in esp/esi) */
    mov esi, edx

    /* zero .bss (page tables, stacks, statics) */
    mov edi, offset __bss_start
    mov ecx, offset __bss_end
    sub ecx, edi
    shr ecx, 2
    xor eax, eax
    rep stosd

    mov dword ptr [oxf_boot_tsc], esp
    mov dword ptr [oxf_boot_tsc + 4], esi
    mov esp, offset boot_stack_top

    /* long mode supported? (cpuid clobbers ebx: keep info ptr in edi) */
    mov edi, ebx
    mov eax, 0x80000000
    cpuid
    cmp eax, 0x80000001
    jb .Lno_long_mode
    mov eax, 0x80000001
    cpuid
    test edx, 0x20000000
    jz .Lno_long_mode
    mov ebx, edi

    /* PML4[0] -> PDPT, PDPT[0] -> PD, PD[i] = i * 2 MiB (present|write|huge) */
    mov eax, offset boot_pdpt
    or eax, 3
    mov dword ptr [boot_pml4], eax
    mov eax, offset boot_pd
    or eax, 3
    mov dword ptr [boot_pdpt], eax
    xor ecx, ecx
.Lmap_pd:
    mov eax, ecx
    shl eax, 21
    or eax, 0x83
    mov dword ptr [boot_pd + ecx * 8], eax
    inc ecx
    cmp ecx, 512
    jne .Lmap_pd

    mov eax, offset boot_pml4
    mov cr3, eax
    mov eax, cr4
    or eax, 0x20                        /* PAE */
    mov cr4, eax
    mov ecx, 0xC0000080                 /* EFER */
    rdmsr
    or eax, 0x100                       /* LME */
    wrmsr
    mov eax, cr0
    or eax, 0x80000001                  /* PG | PE */
    mov cr0, eax

    lgdt [boot_gdt_ptr]
    mov eax, 0x08
    push eax
    mov eax, offset .Llong_entry
    push eax
    retf

.Lno_long_mode:
    mov dx, 0x3F8
    mov al, 0x21                        /* '!' on COM1: CPU has no long mode */
    out dx, al
.Lhalt32:
    hlt
    jmp .Lhalt32

.code64
.Llong_entry:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    xor eax, eax
    mov fs, ax
    mov gs, ax
    lea rsp, [rip + boot_stack_top]

    /* SSE: the Rust core library is compiled with SSE2 */
    mov rax, cr0
    and rax, -5                         /* clear EM */
    or rax, 2                           /* set MP */
    mov cr0, rax
    mov rax, cr4
    or rax, 0x600                       /* OSFXSR | OSXMMEXCPT */
    mov cr4, rax

    mov edi, ebp                        /* arg0: magic */
    mov esi, ebx                        /* arg1: multiboot info (phys) */
    mov rdx, qword ptr [rip + oxf_boot_tsc]  /* arg2: entry TSC */
    xor ebp, ebp
    call oxf_entry
.Lhalt64:
    cli
    hlt
    jmp .Lhalt64

.section .boot.rodata, "a"
.balign 8
boot_gdt:
    .quad 0
    .quad 0x00AF9A000000FFFF            /* 0x08: 64-bit code */
    .quad 0x00CF92000000FFFF            /* 0x10: data */
boot_gdt_end:
boot_gdt_ptr:
    .word boot_gdt_end - boot_gdt - 1
    .long boot_gdt

.section .bss.boot, "aw", @nobits
.balign 4096
boot_pml4:  .skip 4096
boot_pdpt:  .skip 4096
boot_pd:    .skip 4096
.balign 16
.global oxf_boot_stack_bottom
oxf_boot_stack_bottom:
    .skip 32768
boot_stack_top:
.balign 8
.global oxf_boot_tsc
oxf_boot_tsc:
    .skip 8
