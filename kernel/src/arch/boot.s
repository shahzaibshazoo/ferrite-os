// Kernel entry. The firmware jumps to _start with the MMU and the data cache
// off, x0 = physical address of the device tree, normally at EL2. Everything
// up to the jump to kmain runs at physical addresses, so only PC relative
// addressing is allowed.

.equ KERNEL_PHYS, 0x200000

.section .text.boot, "ax"
.global _start
_start:
    b       entry
    .long   0
    .quad   KERNEL_PHYS             // text offset
    .quad   __image_size
    .quad   2                       // little endian, 4 KiB pages
    .quad   0
    .quad   0
    .quad   0
    .ascii  "ARM\x64"
    .long   0

entry:
    msr     daifset, #0xf
    mov     x20, x0
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbz     x1, boot_core
park:
    wfe
    b       park

boot_core:
    // Old firmware loads the image at 512 KiB. Move it up to where it is linked,
    // last bytes first because the two places overlap. This loop is below the target.
    adr     x1, _start
    mov     x2, #KERNEL_PHYS
    cmp     x1, x2
    b.eq    in_place
    b.hi    park
    ldr     x3, =__file_size
    add     x7, x1, x3
    add     x8, x2, x3
1:  ldp     x5, x6, [x7, #-16]!
    stp     x5, x6, [x8, #-16]!
    cmp     x7, x1
    b.hi    1b
    dsb     sy
    ic      iallu
    dsb     sy
    isb
    mov     x0, x20
    br      x2

in_place:
    bl      to_el1

    adrp    x1, __bss_start
    add     x1, x1, :lo12:__bss_start
    adrp    x2, __bss_end
    add     x2, x2, :lo12:__bss_end
    mov     x4, x1
1:  stp     xzr, xzr, [x1], #16
    cmp     x1, x2
    b.lo    1b

    // Upper half for now: first GiB via L2 blocks (0x00000000..0x3F000000 normal memory,
    // 0x3F000000..0x40000000 device memory for BCM2837 early UART), plus fourth GiB as
    // device memory for BCM2711 early UART. Programs can never run or read any of it.
    adrp    x5, boot_l1
    add     x5, x5, :lo12:boot_l1
    adrp    x6, boot_l2
    add     x6, x6, :lo12:boot_l2
    orr     x7, x6, #3              // table descriptor
    str     x7, [x5]
    ldr     x7, =0x0040000000000701 // 2 MiB normal block, attribute 0, inner shareable, accessed
    mov     x8, xzr
    mov     x9, #0x3F000000
3:  orr     x10, x8, x7
    str     x10, [x6], #8
    add     x8, x8, #0x200000
    cmp     x8, x9
    b.lo    3b
    ldr     x7, =0x0060000000000405 // 2 MiB device block, attribute 1, never executable
    mov     x9, #0x40000000
4:  orr     x10, x8, x7
    str     x10, [x6], #8
    add     x8, x8, #0x200000
    cmp     x8, x9
    b.lo    4b
    ldr     x6, =0x00600000C0000405 // fourth GiB: attribute 1, never executable
    str     x6, [x5, #24]

    // Lower half: only the code of the kernel at its physical address, for the moments
    // in which a core changes its tables. Anything more could be read ahead into the
    // caches, also memory that devices use.
    adrp    x7, identity_l1
    add     x7, x7, :lo12:identity_l1
    adrp    x8, identity_l2
    add     x8, x8, :lo12:identity_l2
    orr     x9, x8, #3
    str     x9, [x7]
    ldr     x6, =0x0040000000000781 // as above, read only
    mov     x9, #KERNEL_PHYS
    adrp    x10, __text_end
2:  lsr     x11, x9, #21
    orr     x12, x9, x6
    str     x12, [x8, x11, lsl #3]
    add     x9, x9, #0x200000
    cmp     x9, x10
    b.lo    2b

    // Drop stale cache lines over the memory just written behind the cache.
1:  dc      ivac, x4
    add     x4, x4, #64
    cmp     x4, x2
    b.lo    1b
    dsb     sy

    mov     x0, x7
    mov     x1, x5
    bl      mmu_on

    ldr     x1, =boot_stack_top
    mov     sp, x1
    mov     x0, x20
    mov     x29, xzr
    mov     x30, xzr
    ldr     x2, =kmain
    br      x2

// The other cores arrive here from the firmware's spin table.
.global secondary_start
secondary_start:
    msr     daifset, #0xf
    bl      to_el1
    adrp    x0, identity_l1
    add     x0, x0, :lo12:identity_l1
    adrp    x1, KERNEL_L1
    add     x1, x1, :lo12:KERNEL_L1
    bl      mmu_on
    mrs     x0, mpidr_el1
    and     x0, x0, #3
    ldr     x1, =SECONDARY_STACKS
    ldr     x2, [x1, x0, lsl #3]
    mov     sp, x2
    mov     x29, xzr
    mov     x30, xzr
    ldr     x3, =secondary_main
    br      x3

// Go from EL3 or EL2 to EL1 and continue at the return address.
to_el1:
    mrs     x9, CurrentEL
    lsr     x9, x9, #2
    cmp     x9, #1
    b.eq    9f
    cmp     x9, #2
    b.eq    2f
    mov     x9, #0x5b1              // lower levels are 64 bit and non-secure, HVC on
    msr     scr_el3, x9
    mov     x9, #0x3c9              // EL2h, everything masked
    msr     spsr_el3, x9
    adr     x9, 2f
    msr     elr_el3, x9
    eret
2:  mov     x9, #(1 << 31)          // EL1 is 64 bit
    msr     hcr_el2, x9
    mov     x9, #3                  // EL1 may use the physical counter and timer
    msr     cnthctl_el2, x9
    msr     cntvoff_el2, xzr
    mov     x9, #0x33ff             // no traps for floating point
    msr     cptr_el2, x9
    msr     hstr_el2, xzr
    mrs     x9, pmcr_el0            // EL1 owns the event counters and all debug exceptions
    ubfx    x9, x9, #11, #5
    msr     mdcr_el2, x9
    msr     vttbr_el2, xzr
    mrs     x9, midr_el1
    msr     vpidr_el2, x9
    mrs     x9, mpidr_el1
    msr     vmpidr_el2, x9
    ldr     x9, =0x30d00800         // reserved bits set, MMU and caches off
    msr     sctlr_el1, x9
    mov     x9, #0x3c5              // EL1h, everything masked
    msr     spsr_el2, x9
    msr     elr_el2, x30
    eret
9:  ret

// x0 = table for the lower half, x1 = table for the upper half, both physical.
mmu_on:
    mov     x9, #(3 << 20)          // floating point usable, the kernel itself never does
    msr     cpacr_el1, x9
    // Undefined after a reset: programs get no access to timers and event counters.
    msr     cntkctl_el1, xzr
    msr     pmuserenr_el0, xzr
    msr     mdscr_el1, xzr
    ldr     x9, =0x4404ff           // 0 write back, 1 device nGnRE, 2 uncached
    msr     mair_el1, x9
    ldr     x9, =TCR_VALUE
    msr     tcr_el1, x9
    msr     ttbr0_el1, x0
    msr     ttbr1_el1, x1
    isb
    tlbi    vmalle1
    ic      iallu
    dsb     nsh
    isb
    ldr     x9, =SCTLR_VALUE
    msr     sctlr_el1, x9
    isb
    ret

// 39 bit halves, 4 KiB pages, cacheable shareable walks, 36 bit physical
// addresses, 16 bit address space ids taken from TTBR0.
.equ TCR_VALUE, (25 << 0) | (1 << 8) | (1 << 10) | (3 << 12) | (0 << 14) | (25 << 16) | (1 << 24) | (1 << 26) | (3 << 28) | (2 << 30) | (1 << 32) | (1 << 36)
// MMU, caches, stack alignment checks. Programs may use DC ZVA, cache
// maintenance by address, CTR_EL0, WFI and WFE.
.equ SCTLR_VALUE, 0x30d00800 | (1 << 0) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 12) | (1 << 14) | (1 << 15) | (1 << 16) | (1 << 18) | (1 << 26)

.ltorg

// fn install_kernel_table(l1_phys: u64)
// Replaces the table of the upper half. The old and the new table map the same
// addresses with different sizes and attributes, so there must be a moment
// without any mapping. The code runs from the lower half for that moment.
.global install_kernel_table
install_kernel_table:
    adr     x1, 1f
    and     x1, x1, #0x7fffffffff
    br      x1
1:  adrp    x2, EMPTY_L1
    add     x2, x2, :lo12:EMPTY_L1
    msr     ttbr1_el1, x2
    isb
    tlbi    vmalle1
    dsb     nsh
    isb
    msr     ttbr1_el1, x0
    isb
    ret

.section .bss.pages, "aw", @nobits
.balign 4096
boot_l1:
    .space  4096
boot_l2:
    .space  4096
identity_l1:
    .space  4096
identity_l2:
    .space  4096
.space 32768
.global boot_stack_top
boot_stack_top:
