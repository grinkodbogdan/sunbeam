/* Sunbeam x86-64 entry (TRUSTED, arch backend).
 *
 * Multiboot v1 (a.out kludge: the image is a flat binary loaded at 1 MiB).
 * We start in 32-bit protected mode, paging off,
 * EAX = 0x2BADB002, EBX = physical address of the Multiboot info block.
 *
 * Address space built here:
 *   0x0000_0000_0000_0000  identity map of 0-4 GiB   (boot only; removed by init_cpu)
 *   0xFFFF_8000_0000_0000  direct map of 0-4 GiB     (PHYS_OFFSET)
 *   0xFFFF_FFFF_8000_0000  kernel image (-2 GiB)     (KERNEL_VMA, code-model=kernel)
 * The lower half (PML4 0-255) belongs to user processes afterwards.
 */

.section .multiboot, "a"
.balign 4
mb_header:
    .long 0x1BADB002                    /* magic */
    .long 0x00010003                    /* page-align, memory map, address fields */
    .long -(0x1BADB002 + 0x00010003)
    .long mb_header                     /* header_addr (physical) */
    .long __kernel_start                /* load_addr */
    .long __load_end_phys               /* load_end_addr */
    .long __kernel_end                  /* bss_end_addr */
    .long _start                        /* entry_addr */

.section .boot.text, "ax"
.code32
.global _start
_start:
    cli
    cld
    mov ebp, eax                        /* multiboot magic */
    mov ebx, ebx                        /* multiboot info (kept in ebx) */
    rdtsc
    mov esp, eax                        /* park TSC in esp/esi: no stack yet */
    mov esi, edx

    /* zero the low boot tables and the kernel .bss (physical addresses) */
    xor eax, eax
    mov edi, offset __boot_bss_start
    mov ecx, offset __boot_bss_end
    sub ecx, edi
    shr ecx, 2
    rep stosd
    mov edi, offset __bss_phys_start
    mov ecx, offset __bss_phys_end
    sub ecx, edi
    shr ecx, 2
    rep stosd

    mov dword ptr [sbf_boot_tsc], esp
    mov dword ptr [sbf_boot_tsc + 4], esi
    mov esp, offset boot_stack32_top

    /* long mode? NX? (cpuid clobbers ebx: keep info ptr in edi) */
    mov edi, ebx
    mov eax, 0x80000000
    cpuid
    cmp eax, 0x80000001
    jb .Lno_long_mode
    mov eax, 0x80000001
    cpuid
    test edx, 0x20000000
    jz .Lno_long_mode
    mov dword ptr [sbf_boot_nx], 0
    test edx, 0x00100000
    jz 1f
    mov dword ptr [sbf_boot_nx], 1
1:
    mov ebx, edi

    /* 4 page directories mapping 0-4 GiB with 2 MiB pages */
    xor ecx, ecx
.Lmap_pd:
    mov eax, ecx
    shl eax, 21
    or eax, 0x83                        /* present | write | huge */
    mov dword ptr [sbf_boot_pd + ecx * 8], eax
    inc ecx
    cmp ecx, 2048
    jne .Lmap_pd

    /* PDPT for the identity map and the direct map: 4 x 1 GiB */
    xor ecx, ecx
.Lmap_pdpt:
    mov eax, ecx
    shl eax, 12
    add eax, offset sbf_boot_pd
    or eax, 3
    mov dword ptr [boot_pdpt_dm + ecx * 8], eax
    inc ecx
    cmp ecx, 4
    jne .Lmap_pdpt

    /* PDPT for the kernel image: entry 510 (-2 GiB) -> first GiB */
    mov eax, offset sbf_boot_pd
    or eax, 3
    mov dword ptr [boot_pdpt_k + 510 * 8], eax

    mov eax, offset boot_pdpt_dm
    or eax, 3
    mov dword ptr [sbf_boot_pml4], eax              /* identity (boot only) */
    mov dword ptr [sbf_boot_pml4 + 256 * 8], eax    /* direct map */
    mov eax, offset boot_pdpt_k
    or eax, 3
    mov dword ptr [sbf_boot_pml4 + 511 * 8], eax    /* kernel image */

    mov eax, offset sbf_boot_pml4
    mov cr3, eax
    mov eax, cr4
    or eax, 0x20                        /* PAE */
    mov cr4, eax
    mov ecx, 0xC0000080                 /* EFER */
    rdmsr
    or eax, 0x101                       /* LME | SCE (syscall) */
    cmp dword ptr [sbf_boot_nx], 0
    je 2f
    or eax, 0x800                       /* NXE */
2:
    wrmsr
    mov eax, cr0
    or eax, 0x80010001                  /* PG | WP | PE */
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
    /* SSE for user programs (the kernel itself is built soft-float) */
    mov rax, cr0
    and rax, -5                         /* clear EM */
    or rax, 2                           /* set MP */
    mov cr0, rax
    mov rax, cr4
    or rax, 0x600                       /* OSFXSR | OSXMMEXCPT */
    mov cr4, rax

    mov r12d, ebp                       /* magic */
    mov r13d, ebx                       /* multiboot info (phys) */
    mov r14, qword ptr [sbf_boot_tsc]   /* identity-mapped low address */
    movabs rax, offset .Lhigh_entry
    jmp rax

.section .text
.Lhigh_entry:
    lea rsp, [rip + boot_stack_top]
    mov edi, r12d
    mov esi, r13d
    mov rdx, r14
    xor ebp, ebp
    call sbf_entry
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

/* Low (identity) boot data: page tables, a tiny 32-bit stack, flags. */
.section .boot.bss, "aw", @nobits
.balign 4096
.global sbf_boot_pml4
sbf_boot_pml4:  .skip 4096
boot_pdpt_dm:   .skip 4096
boot_pdpt_k:    .skip 4096
.global sbf_boot_pd
sbf_boot_pd:    .skip 4096 * 4
boot_stack32:   .skip 256
boot_stack32_top:
.balign 8
.global sbf_boot_tsc
sbf_boot_tsc:   .skip 8
.global sbf_boot_nx
sbf_boot_nx:    .skip 4

/* High boot stack: becomes the idle task's stack. */
.section .bss.boot, "aw", @nobits
.balign 16
.global sbf_boot_stack_bottom
sbf_boot_stack_bottom:
    .skip 32768
boot_stack_top:
